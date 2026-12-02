//! The vault's guarantees, each shown by an attack that must fail.
use std::cell::Cell;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use control_secrets::fs::FsDir;
use control_secrets::xwing::{self, Identity, XWing};
use control_secrets::{
    Backend, Error, Expect, Generation, HardwareFactor, KeyFile, Keys, Metadata, Paths, Role, RootKey, Sealed, Secret,
    SecretName, Store, Tier, UnixSeconds, Unlock, system_rng,
};
use zeroize::Zeroizing;

const CANARY: &[u8] = b"CANARY-4111-1111-1111-1111-cvv-737";
const NOW: UnixSeconds = UnixSeconds(1_800_000_000);
const LEASE: Duration = Duration::from_secs(900);

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "control-secrets-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn paths(&self) -> Paths {
        Paths {
            vault: self.0.join("config/secrets"),
            key: self.0.join("state/secrets.key"),
            anchor: self.0.join("state/secrets.anchor"),
        }
    }

    fn recovery(&self) -> PathBuf {
        self.0.join("recovery.key")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn name(text: &str) -> SecretName {
    SecretName::try_from(text).unwrap()
}

fn value(bytes: &[u8]) -> Secret {
    Secret::read_from(bytes).unwrap()
}

fn init(scratch: &Scratch) -> Store {
    Store::init(scratch.paths(), &scratch.recovery(), None, &mut system_rng()).unwrap()
}

fn init_with(scratch: &Scratch, device: &dyn HardwareFactor) -> Store {
    Store::init(scratch.paths(), &scratch.recovery(), Some(device), &mut system_rng()).unwrap()
}

fn put_at(store: &Store, secret: &str, tier: Tier, bytes: &[u8], expect: Expect) -> Result<Generation, Error> {
    store
        .put(name(secret), tier, &value(bytes), expect, NOW, &mut system_rng())
        .map(|entry| entry.generation)
}

fn put(store: &Store, secret: &str, bytes: &[u8], expect: Expect) -> Result<Generation, Error> {
    put_at(store, secret, Tier::Everyday, bytes, expect)
}

fn read_with(store: &Store, secret: &str, unlock: Unlock<'_>, now: UnixSeconds) -> Result<Vec<u8>, Error> {
    store
        .with_secret(&name(secret), unlock, now, |value| value.expose().to_vec())
        .map(|(bytes, _)| bytes)
}

fn read(store: &Store, secret: &str) -> Result<Vec<u8>, Error> {
    read_with(store, secret, Unlock::Everyday, NOW)
}

fn file(scratch: &Scratch, secret: &str, generation: u64) -> PathBuf {
    scratch.paths().vault.join(format!("{secret}.{generation}.sec"))
}

fn sealed(scratch: &Scratch, secret: &str, generation: u64) -> Sealed {
    Sealed(std::fs::read(file(scratch, secret, generation)).unwrap())
}

fn every_file(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file())
        .map(|path| (path.clone(), std::fs::read(path).unwrap()))
        .collect()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

/// The node's everyday key, as an attacker with the key file derives it.
fn root_of(scratch: &Scratch) -> RootKey {
    KeyFile::new(scratch.paths().key, None).read().unwrap().everyday()
}

fn standard_of(scratch: &Scratch, device: Option<&dyn HardwareFactor>) -> RootKey {
    KeyFile::new(scratch.paths().key, None)
        .read()
        .unwrap()
        .standard(device)
        .unwrap()
}

fn recovery_of(scratch: &Scratch) -> RootKey {
    KeyFile::new(scratch.recovery(), None)
        .read()
        .unwrap()
        .into_recovery()
        .unwrap()
}

/// A backend for opening by hand; sealing is not used.
fn any_backend(root: &RootKey) -> XWing {
    XWing::new(vec![(Role::Recovery, Identity::derive(root).recipient().clone())]).unwrap()
}

fn owner_only_copy(from: &[u8], to: &Path) {
    std::fs::write(to, from).unwrap();
    std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o400)).unwrap();
}

fn meta(secret: &str, generation: u64, tier: Tier) -> Metadata {
    Metadata {
        name: name(secret),
        generation: Generation(generation),
        created: NOW,
        tier,
    }
}

/// Where the tier byte sits in a sealed file: MAGIC (16) | len (1) | name | generation (8) | created (8).
fn tier_byte(secret: &str) -> usize {
    16 + 1 + secret.len() + 16
}

/// A factor that always fails, e.g. a device that is gone.
struct Failing;

impl HardwareFactor for Failing {
    fn name(&self) -> &'static str {
        "secure-enclave"
    }
    fn enroll(&self) -> Result<(Vec<u8>, Zeroizing<[u8; 32]>), Error> {
        Err(Error::Enclave("scripted failure"))
    }
    fn derive(&self, _: &[u8]) -> Result<Zeroizing<[u8; 32]>, Error> {
        Err(Error::Enclave("scripted failure"))
    }
}

/// A scripted presence device: derives bytes from a secret only it holds and
/// the record, and counts every confirmation it is asked for.
struct Scripted {
    secret: [u8; 32],
    prompts: Cell<usize>,
    enrolled: Cell<u8>,
}

impl Scripted {
    fn new(secret: u8) -> Self {
        Self {
            secret: [secret; 32],
            prompts: Cell::new(0),
            enrolled: Cell::new(0),
        }
    }
}

impl HardwareFactor for Scripted {
    fn name(&self) -> &'static str {
        "secure-enclave"
    }
    fn enroll(&self) -> Result<(Vec<u8>, Zeroizing<[u8; 32]>), Error> {
        // A distinct device key per enrolment, as the enclave makes.
        self.enrolled.set(self.enrolled.get() + 1);
        let record = vec![b'k', self.enrolled.get()];
        let output = self.derive(&record)?;
        Ok((record, output))
    }
    fn derive(&self, record: &[u8]) -> Result<Zeroizing<[u8; 32]>, Error> {
        self.prompts.set(self.prompts.get() + 1);
        let mut out = Zeroizing::new(self.secret);
        out.iter_mut()
            .zip(record.iter().cycle())
            .for_each(|(byte, salt)| *byte ^= salt);
        Ok(out)
    }
}

#[test]
fn round_trip_and_list_shows_metadata_only() {
    let scratch = Scratch::new();
    let store = init(&scratch);
    assert_eq!(put(&store, "visa", CANARY, Expect::Absent), Ok(Generation(1)));
    let store = Store::unlock(scratch.paths()).unwrap();
    assert_eq!(read(&store, "visa").unwrap(), CANARY);
    let listed: Vec<_> = store
        .list()
        .unwrap()
        .into_iter()
        .map(|(name, entry)| (name, entry.tier, entry.generation))
        .collect();
    assert_eq!(listed, [(name("visa"), Tier::Everyday, Generation(1))]);
}

#[test]
fn the_canary_never_appears_at_rest_in_debug_or_in_errors_at_any_tier() {
    let scratch = Scratch::new();
    let device = Scripted::new(7);
    let store = init_with(&scratch, &device);
    Tier::ALL.into_iter().for_each(|tier| {
        put_at(&store, &format!("card-{tier}"), tier, CANARY, Expect::Absent).unwrap();
    });
    let state = scratch.0.join("state");
    for (path, bytes) in every_file(&scratch.paths().vault).into_iter().chain(every_file(&state)) {
        assert!(!contains(&bytes, CANARY), "{} holds the value", path.display());
    }
    let listed = store.list().unwrap();
    let shown = format!("{store:?} {listed:?} {}", serde_json::to_string(&listed).unwrap());
    assert!(!contains(shown.as_bytes(), CANARY), "{shown}");
    let session = store.unlock_standard(Some(&device), NOW, LEASE).unwrap();
    let mut failures = vec![
        read(&store, "card-standard").err().unwrap(),
        read(&store, "card-guarded").err().unwrap(),
        read_with(&store, "card-guarded", Unlock::Standard(&session), NOW)
            .err()
            .unwrap(),
        read_with(&store, "card-standard", Unlock::Standard(&session), at(900))
            .err()
            .unwrap(),
        put_at(&store, "card-guarded", Tier::Everyday, CANARY, Expect::Any)
            .err()
            .unwrap(),
    ];
    Tier::ALL.into_iter().for_each(|tier| {
        std::fs::write(file(&scratch, &format!("card-{tier}"), 1), b"garbage").unwrap();
    });
    failures.extend([
        read(&store, "card-everyday").err().unwrap(),
        read_with(&store, "card-standard", Unlock::Standard(&session), NOW)
            .err()
            .unwrap(),
        read_with(
            &store,
            "card-guarded",
            Unlock::Guarded(store.presence(&device).unwrap()),
            NOW,
        )
        .err()
        .unwrap(),
        put(&store, "card-everyday", CANARY, Expect::Absent).err().unwrap(),
        put(&store, "card-everyday", CANARY, Expect::Current(Generation(7)))
            .err()
            .unwrap(),
        Secret::read_from(&[b'x'; control_secrets::VALUE_LIMIT + 1][..])
            .err()
            .unwrap(),
    ]);
    for error in failures {
        assert!(!contains(format!("{error} {error:?}").as_bytes(), CANARY));
    }
}

/// `n` seconds after `NOW`.
fn at(seconds: u64) -> UnixSeconds {
    UnixSeconds(NOW.0 + seconds)
}

#[test]
fn take_zeroes_its_source_and_with_secret_reports_the_generation() {
    let scratch = Scratch::new();
    let store = init(&scratch);
    let mut incoming = CANARY.to_vec();
    let secret = Secret::take(&mut incoming).unwrap();
    assert!(
        incoming.iter().all(|byte| *byte == 0),
        "the source buffer still holds the value"
    );
    store
        .put(
            name("token"),
            Tier::Everyday,
            &secret,
            Expect::Absent,
            NOW,
            &mut system_rng(),
        )
        .unwrap();
    let (length, generation) = store
        .with_secret(&name("token"), Unlock::Everyday, NOW, |value| value.expose().len())
        .unwrap();
    assert_eq!((length, generation), (CANARY.len(), Generation(1)));
}

/// A rotating credential: two holders read generation 1 and both refresh;
/// the second write is refused instead of silently undoing the first.
#[test]
fn concurrent_rotation_is_refused_not_lost() {
    let scratch = Scratch::new();
    let store = init(&scratch);
    put_at(&store, "google-refresh", Tier::Standard, b"token-1", Expect::Absent).unwrap();
    let session = store.unlock_standard(None, NOW, LEASE).unwrap();
    let (_, seen) = store
        .with_secret(&name("google-refresh"), Unlock::Standard(&session), NOW, |_| ())
        .unwrap();
    assert_eq!(
        put_at(
            &store,
            "google-refresh",
            Tier::Standard,
            b"token-2",
            Expect::Current(seen)
        ),
        Ok(Generation(2))
    );
    assert_eq!(
        put_at(
            &store,
            "google-refresh",
            Tier::Standard,
            b"token-2b",
            Expect::Current(seen)
        ),
        Err(Error::Conflict {
            name: name("google-refresh"),
            expected: Generation(1),
            found: Some(Generation(2))
        })
    );
    assert_eq!(
        read_with(&store, "google-refresh", Unlock::Standard(&session), NOW).unwrap(),
        b"token-2"
    );
}

#[test]
fn a_second_writer_waits_for_the_lock_then_refuses() {
    let scratch = Scratch::new();
    let _store = init(&scratch);
    let held = FsDir::exclusive(&scratch.paths().vault, Duration::ZERO).unwrap();
    assert!(matches!(
        FsDir::exclusive(&scratch.paths().vault, Duration::from_millis(120)),
        Err(Error::Busy)
    ));
    drop(held);
    assert!(FsDir::exclusive(&scratch.paths().vault, Duration::ZERO).is_ok());
}

#[test]
fn any_altered_byte_of_a_sealed_file_fails_authentication() {
    let scratch = Scratch::new();
    let store = init(&scratch);
    put(&store, "visa", CANARY, Expect::Absent).unwrap();
    let original = sealed(&scratch, "visa", 1).0;
    let expected = meta("visa", 1, Tier::Everyday);
    // Bypasses the index digest, so this proves the AEAD alone catches it.
    let root = root_of(&scratch);
    let backend = any_backend(&root);
    for position in (0..original.len()).filter(|position| *position < 64 || position % 5 == 0) {
        let mut altered = original.clone();
        altered[position] ^= 0x01;
        assert!(
            backend.open(&root, &expected, &Sealed(altered)).is_err(),
            "byte {position} was not authenticated"
        );
    }
    let mut altered = original.clone();
    *altered.last_mut().unwrap() ^= 0x80;
    assert_eq!(
        backend.open(&root, &expected, &Sealed(altered.clone())).err(),
        Some(Error::Tampered)
    );
    // Through the store, the index digest refuses it before decryption.
    std::fs::write(file(&scratch, "visa", 1), &altered).unwrap();
    assert_eq!(read(&store, "visa").err(), Some(Error::NotIndexed(name("visa"))));
    let mut truncated = original;
    truncated.truncate(truncated.len() - 1);
    assert!(backend.open(&root, &expected, &Sealed(truncated)).is_err());
}

#[test]
fn altered_metadata_fails_even_when_the_expectation_matches() {
    let scratch = Scratch::new();
    let store = init(&scratch);
    put(&store, "visa", CANARY, Expect::Absent).unwrap();
    let mut bytes = sealed(&scratch, "visa", 1).0;
    // MAGIC (16) | len (1) | "visa" (4) | generation (8): bump the generation.
    bytes[16 + 1 + 4 + 7] = 2;
    let claimed = meta("visa", 2, Tier::Everyday);
    let root = root_of(&scratch);
    let backend = any_backend(&root);
    assert_eq!(backend.inspect(&Sealed(bytes.clone())).unwrap(), claimed);
    assert_eq!(
        backend.open(&root, &claimed, &Sealed(bytes)).err(),
        Some(Error::Tampered)
    );
}

/// The tier is in the authenticated header: a guarded file relabelled as
/// everyday fails authentication, and even a forged index that calls it
/// everyday cannot make the everyday key a recipient of it.
#[test]
fn a_tier_cannot_be_downgraded_by_editing_the_file_or_the_index() {
    let scratch = Scratch::new();
    let device = Scripted::new(7);
    let store = init_with(&scratch, &device);
    put_at(&store, "visa", Tier::Guarded, CANARY, Expect::Absent).unwrap();
    let guarded = sealed(&scratch, "visa", 1).0;
    let at = tier_byte("visa");
    assert_eq!(guarded[at], 3, "guarded is byte 3");
    let mut relabelled = guarded.clone();
    relabelled[at] = 1;
    let backend = any_backend(&root_of(&scratch));
    assert_eq!(
        backend.inspect(&Sealed(relabelled.clone())).unwrap().tier,
        Tier::Everyday
    );
    // The relabelled file, opened as the downgrade wants: everyday key, everyday tier.
    assert_eq!(
        backend
            .open(
                &root_of(&scratch),
                &meta("visa", 1, Tier::Everyday),
                &Sealed(relabelled.clone())
            )
            .err(),
        Some(Error::NotARecipient)
    );
    // With the right key, the relabelling itself fails authentication.
    let guarded_key = KeyFile::new(scratch.paths().key, None)
        .read()
        .unwrap()
        .guarded(&device)
        .unwrap();
    assert_eq!(
        backend
            .open(
                &guarded_key,
                &meta("visa", 1, Tier::Everyday),
                &Sealed(relabelled.clone())
            )
            .err(),
        Some(Error::Tampered)
    );
    assert_eq!(
        backend
            .open(&guarded_key, &meta("visa", 1, Tier::Guarded), &Sealed(guarded.clone()))
            .map(|secret| secret.expose().to_vec())
            .unwrap(),
        CANARY
    );
    // Through the store: the relabelled file is not the indexed one.
    std::fs::write(file(&scratch, "visa", 1), &relabelled).unwrap();
    assert_eq!(
        read(&store, "visa").err(),
        Some(Error::WrongTier {
            name: name("visa"),
            tier: Tier::Guarded
        })
    );
    let presence = store.presence(&device).unwrap();
    assert_eq!(
        read_with(&store, "visa", Unlock::Guarded(presence), NOW).err(),
        Some(Error::Tampered)
    );
    // An edited index entry fails the index MAC.
    std::fs::write(file(&scratch, "visa", 1), &guarded).unwrap();
    let path = scratch.paths().vault.join("index.json");
    let index = std::fs::read_to_string(&path).unwrap();
    let altered = index.replacen("\\\"tier\\\":\\\"guarded\\\"", "\\\"tier\\\":\\\"everyday\\\"", 1);
    assert_ne!(altered, index);
    std::fs::write(&path, altered).unwrap();
    assert_eq!(Store::unlock(scratch.paths()).err(), Some(Error::Tampered));
}

#[test]
fn an_altered_index_is_refused_by_both_keys() {
    let scratch = Scratch::new();
    let store = init(&scratch);
    put(&store, "visa", CANARY, Expect::Absent).unwrap();
    let path = scratch.paths().vault.join("index.json");
    let index = std::fs::read_to_string(&path).unwrap();
    let altered = index.replacen("\\\"generation\\\":1", "\\\"generation\\\":2", 1);
    assert_ne!(altered, index);
    std::fs::write(&path, altered).unwrap();
    assert_eq!(Store::unlock(scratch.paths()).err(), Some(Error::Tampered));
    assert_eq!(
        Store::recover(scratch.paths(), &scratch.recovery(), None, NOW, &mut system_rng()).err(),
        Some(Error::Tampered)
    );
}

#[test]
fn files_swapped_between_names_are_refused() {
    let scratch = Scratch::new();
    let store = init(&scratch);
    put(&store, "visa", CANARY, Expect::Absent).unwrap();
    put(&store, "amex", b"other", Expect::Absent).unwrap();
    std::fs::copy(file(&scratch, "visa", 1), file(&scratch, "amex", 1)).unwrap();
    assert_eq!(
        read(&store, "amex").err(),
        Some(Error::Swapped {
            expected: name("amex"),
            found: name("visa")
        })
    );
}

#[test]
fn a_restored_older_generation_is_refused() {
    let scratch = Scratch::new();
    let store = init(&scratch);
    put(&store, "visa", b"old card", Expect::Absent).unwrap();
    let old = std::fs::read(file(&scratch, "visa", 1)).unwrap();
    assert_eq!(
        put(&store, "visa", b"x", Expect::Absent),
        Err(Error::Exists(name("visa")))
    );
    put(&store, "visa", CANARY, Expect::Any).unwrap();
    assert!(
        !file(&scratch, "visa", 1).exists(),
        "the replaced generation is removed"
    );
    std::fs::write(file(&scratch, "visa", 2), old).unwrap();
    assert_eq!(
        read(&store, "visa").err(),
        Some(Error::Stale {
            name: name("visa"),
            expected: Generation(2),
            found: Generation(1)
        })
    );
}

/// Sealing needs only public keys, so anyone who can write the directory can
/// seal a well-formed file; the authenticated index is what refuses it.
#[test]
fn a_file_forged_with_the_public_recipients_is_refused() {
    let scratch = Scratch::new();
    let store = init(&scratch);
    put(&store, "visa", CANARY, Expect::Absent).unwrap();
    let recipients = [
        Identity::derive(&root_of(&scratch)).recipient().clone(),
        Identity::derive(&recovery_of(&scratch)).recipient().clone(),
    ];
    let forged = xwing::seal(
        &meta("visa", 1, Tier::Everyday),
        &value(b"attacker's card"),
        &recipients,
        &mut system_rng(),
    )
    .unwrap();
    std::fs::write(file(&scratch, "visa", 1), forged.0).unwrap();
    assert_eq!(read(&store, "visa").err(), Some(Error::NotIndexed(name("visa"))));
}

/// Restoring the vault directory (index and files together) from an older
/// copy is caught by the anchor kept with the key file.
#[test]
fn a_restored_vault_directory_is_caught_by_the_anchor() {
    let scratch = Scratch::new();
    let store = init(&scratch);
    put(&store, "visa", b"old card", Expect::Absent).unwrap();
    let snapshot = every_file(&scratch.paths().vault);
    put(&store, "visa", CANARY, Expect::Any).unwrap();
    every_file(&scratch.paths().vault)
        .iter()
        .for_each(|(path, _)| std::fs::remove_file(path).unwrap());
    snapshot
        .iter()
        .for_each(|(path, bytes)| std::fs::write(path, bytes).unwrap());
    assert_eq!(
        Store::unlock(scratch.paths()).err(),
        Some(Error::RolledBack { index: 2, anchor: 3 })
    );
    assert_eq!(
        read(&store, "visa").err(),
        Some(Error::RolledBack { index: 2, anchor: 3 })
    );
}

/// Stated limit: restoring the anchor too (the whole node state with the
/// vault) is not detectable without a counter outside both, such as a TPM
/// NV index. A missing or forged anchor is refused, not trusted.
#[test]
fn restoring_vault_and_anchor_together_is_not_detected() {
    let scratch = Scratch::new();
    let store = init(&scratch);
    put(&store, "visa", b"old card", Expect::Absent).unwrap();
    let snapshot = every_file(&scratch.paths().vault);
    let anchor = std::fs::read(&scratch.paths().anchor).unwrap();
    put(&store, "visa", CANARY, Expect::Any).unwrap();
    every_file(&scratch.paths().vault)
        .iter()
        .for_each(|(path, _)| std::fs::remove_file(path).unwrap());
    snapshot
        .iter()
        .for_each(|(path, bytes)| std::fs::write(path, bytes).unwrap());
    std::fs::write(&scratch.paths().anchor, &anchor).unwrap();
    assert_eq!(
        read(&Store::unlock(scratch.paths()).unwrap(), "visa").unwrap(),
        b"old card"
    );
    std::fs::remove_file(&scratch.paths().anchor).unwrap();
    assert_eq!(Store::unlock(scratch.paths()).err(), Some(Error::AnchorMissing));
    let mut forged = anchor.clone();
    forged[0] = b'9';
    std::fs::write(&scratch.paths().anchor, forged).unwrap();
    assert_eq!(Store::unlock(scratch.paths()).err(), Some(Error::Tampered));
}

#[test]
fn a_wrong_key_opens_nothing() {
    let scratch = Scratch::new();
    let store = init(&scratch);
    put(&store, "visa", CANARY, Expect::Absent).unwrap();
    let other = Scratch::new();
    init(&other);
    let stranger = scratch.0.join("stranger.key");
    owner_only_copy(&std::fs::read(other.paths().key).unwrap(), &stranger);
    assert_eq!(
        Store::unlock(Paths {
            key: stranger,
            ..scratch.paths()
        })
        .err(),
        Some(Error::Tampered)
    );
    assert_eq!(
        xwing::open(&sealed(&scratch, "visa", 1), &Identity::derive(&root_of(&other))).err(),
        Some(Error::NotARecipient)
    );
}

/// Holding a lower tier's key gives nothing above it: the everyday store
/// cannot open standard or guarded secrets, and a standard session cannot
/// open guarded ones, neither through the store nor by decrypting directly.
#[test]
fn a_lower_tier_key_opens_nothing_above_it() {
    let scratch = Scratch::new();
    let device = Scripted::new(7);
    let store = init_with(&scratch, &device);
    Tier::ALL.into_iter().for_each(|tier| {
        put_at(&store, tier.as_str(), tier, CANARY, Expect::Absent).unwrap();
    });
    let wrong = |tier| Error::WrongTier {
        name: name(Tier::as_str(tier)),
        tier,
    };
    assert_eq!(read(&store, "everyday").unwrap(), CANARY);
    assert_eq!(read(&store, "standard").err(), Some(wrong(Tier::Standard)));
    assert_eq!(read(&store, "guarded").err(), Some(wrong(Tier::Guarded)));
    let session = store.unlock_standard(Some(&device), NOW, LEASE).unwrap();
    assert_eq!(
        read_with(&store, "standard", Unlock::Standard(&session), NOW).unwrap(),
        CANARY
    );
    assert_eq!(
        read_with(&store, "guarded", Unlock::Standard(&session), NOW).err(),
        Some(wrong(Tier::Guarded))
    );
    // Directly: each lower key is simply not a recipient of the higher files.
    let everyday = Identity::derive(&root_of(&scratch));
    let standard = Identity::derive(&standard_of(&scratch, Some(&device)));
    for (file_name, key) in [("standard", &everyday), ("guarded", &everyday), ("guarded", &standard)] {
        assert_eq!(
            xwing::open(&sealed(&scratch, file_name, 1), key).err(),
            Some(Error::NotARecipient),
            "{file_name}"
        );
    }
    // Every tier's file has its own node recipient and the recovery recipient.
    let recovery = Identity::derive(&recovery_of(&scratch));
    Tier::ALL.into_iter().for_each(|tier| {
        assert!(xwing::open(&sealed(&scratch, tier.as_str(), 1), &recovery).is_ok());
    });
}

/// Each guarded use costs one confirmation, and the proof is spent by it.
#[test]
fn every_guarded_use_needs_its_own_confirmation() {
    let scratch = Scratch::new();
    let device = Scripted::new(7);
    let store = init_with(&scratch, &device);
    put_at(&store, "visa", Tier::Guarded, CANARY, Expect::Absent).unwrap();
    device.prompts.set(0);
    for use_number in 1..=2 {
        let presence = store.presence(&device).unwrap();
        assert_eq!(
            read_with(&store, "visa", Unlock::Guarded(presence), NOW).unwrap(),
            CANARY
        );
        assert_eq!(device.prompts.get(), use_number, "one confirmation per use");
    }
    // Another device cannot mint a working proof.
    let impostor = Scripted::new(8);
    let forged = store.presence(&impostor).unwrap();
    assert_eq!(
        read_with(&store, "visa", Unlock::Guarded(forged), NOW).err(),
        Some(Error::NotARecipient)
    );
    assert_eq!(store.presence(&Failing).err(), Some(Error::Enclave("scripted failure")));
}

/// Without a presence factor, guarded secrets can be added and listed, are
/// sealed to the recovery key alone, and the node cannot open them.
#[test]
fn without_a_presence_factor_guarded_secrets_are_unusable_not_degraded() {
    let scratch = Scratch::new();
    let store = init(&scratch);
    assert_eq!(store.has_guarded(), Ok(false));
    put_at(&store, "visa", Tier::Guarded, CANARY, Expect::Absent).unwrap();
    assert_eq!(store.list().unwrap()[0].1.tier, Tier::Guarded);
    let device = Scripted::new(7);
    assert_eq!(store.presence(&device).err(), Some(Error::NoPresenceFactor));
    assert_eq!(device.prompts.get(), 0);
    let bytes = sealed(&scratch, "visa", 1);
    assert_eq!(bytes.0[tier_byte("visa") + 1], 1, "one stanza: the recovery key");
    for key in [root_of(&scratch), standard_of(&scratch, None)] {
        assert_eq!(
            xwing::open(&bytes, &Identity::derive(&key)).err(),
            Some(Error::NotARecipient)
        );
    }
    assert!(xwing::open(&bytes, &Identity::derive(&recovery_of(&scratch))).is_ok());
    // A rekey keeps it as it is (nothing in it depended on the node key).
    let store = store.rekey(None, Keys::default(), NOW, &mut system_rng()).unwrap();
    assert_eq!(store.list().unwrap()[0].1.generation, Generation(1));
    assert_eq!(sealed(&scratch, "visa", 1), bytes);
}

/// The standard session lasts exactly its lease, and only the operator's
/// path (which holds the factor) can open one.
#[test]
fn a_standard_session_ends_at_its_boundary() {
    let scratch = Scratch::new();
    let device = Scripted::new(7);
    let store = init_with(&scratch, &device);
    put_at(&store, "token", Tier::Standard, CANARY, Expect::Absent).unwrap();
    device.prompts.set(0);
    let session = store.unlock_standard(Some(&device), NOW, LEASE).unwrap();
    assert_eq!(device.prompts.get(), 1);
    assert_eq!(session.expires(), at(900));
    assert_eq!(
        read_with(&store, "token", Unlock::Standard(&session), at(899)).unwrap(),
        CANARY
    );
    assert_eq!(
        read_with(&store, "token", Unlock::Standard(&session), at(900)).err(),
        Some(Error::Locked)
    );
    assert_eq!(device.prompts.get(), 1, "using a session never prompts");
}

/// Background work never holds the factor, so it cannot cause a prompt: a
/// hundred refresh attempts while locked are refused with no prompt at all.
#[test]
fn nothing_without_the_factor_can_prompt() {
    let scratch = Scratch::new();
    let device = Scripted::new(7);
    init_with(&scratch, &device);
    device.prompts.set(0);
    let store = Store::unlock(scratch.paths()).unwrap();
    put_at(&store, "token", Tier::Standard, CANARY, Expect::Absent).unwrap();
    for second in 0..100 {
        assert_eq!(
            store.unlock_standard(None, at(second), LEASE).err(),
            Some(Error::Locked)
        );
        assert_eq!(
            read(&store, "token").err(),
            Some(Error::WrongTier {
                name: name("token"),
                tier: Tier::Standard
            })
        );
    }
    assert_eq!(device.prompts.get(), 0);
}

/// The everyday key is kept for the store's life; standard is read from the
/// key file at each use, so nothing standard is resident between uses.
#[test]
fn everyday_lasts_for_the_process_and_standard_is_read_per_use() {
    let scratch = Scratch::new();
    let store = init(&scratch);
    put(&store, "dev-key", CANARY, Expect::Absent).unwrap();
    put_at(&store, "token", Tier::Standard, CANARY, Expect::Absent).unwrap();
    let key_file = std::fs::read(scratch.paths().key).unwrap();
    std::fs::remove_file(scratch.paths().key).unwrap();
    assert_eq!(read(&store, "dev-key").unwrap(), CANARY);
    assert!(matches!(store.unlock_standard(None, NOW, LEASE), Err(Error::Io { .. })));
    owner_only_copy(&key_file, &scratch.paths().key);
    let session = store.unlock_standard(None, NOW, Duration::ZERO).unwrap();
    assert_eq!(
        read_with(&store, "token", Unlock::Standard(&session), NOW).unwrap(),
        CANARY
    );
    assert!(session.lapsed(at(1)), "a per-use session ends with its second");
}

/// Changing a tier is explicit and costs the higher of the two unlocks.
#[test]
fn retier_needs_the_higher_unlock_and_put_never_changes_a_tier() {
    let scratch = Scratch::new();
    let device = Scripted::new(7);
    let store = init_with(&scratch, &device);
    put(&store, "card", CANARY, Expect::Absent).unwrap();
    assert_eq!(
        put_at(&store, "card", Tier::Guarded, b"x", Expect::Any),
        Err(Error::TierChange {
            name: name("card"),
            tier: Tier::Everyday
        })
    );
    let retier = |to, keys| store.retier(&name("card"), to, keys, NOW, &mut system_rng());
    assert_eq!(
        retier(Tier::Guarded, Keys::default()).err(),
        Some(Error::PresenceRequired)
    );
    assert_eq!(retier(Tier::Standard, Keys::default()).err(), Some(Error::Locked));
    let raised = retier(
        Tier::Guarded,
        Keys {
            standard: None,
            guarded: Some(store.presence(&device).unwrap()),
        },
    )
    .unwrap();
    assert_eq!((raised.tier, raised.generation), (Tier::Guarded, Generation(2)));
    assert!(matches!(read(&store, "card"), Err(Error::WrongTier { .. })));
    // Down from guarded: the guarded unlock is the higher one.
    let session = store.unlock_standard(Some(&device), NOW, LEASE).unwrap();
    assert_eq!(
        retier(
            Tier::Standard,
            Keys {
                standard: Some(&session),
                guarded: None
            }
        )
        .err(),
        Some(Error::PresenceRequired)
    );
    retier(
        Tier::Everyday,
        Keys {
            standard: None,
            guarded: Some(store.presence(&device).unwrap()),
        },
    )
    .unwrap();
    assert_eq!(read(&store, "card").unwrap(), CANARY);
}

#[test]
fn rekey_reseals_everything_and_the_old_key_opens_nothing() {
    let scratch = Scratch::new();
    let store = init(&scratch);
    put(&store, "visa", CANARY, Expect::Absent).unwrap();
    put_at(&store, "amex", Tier::Standard, b"other", Expect::Absent).unwrap();
    let old_root = root_of(&scratch);
    let old_standard = standard_of(&scratch, None);
    let old_key = std::fs::read(&scratch.paths().key).unwrap();
    assert_eq!(
        Store::unlock(scratch.paths())
            .unwrap()
            .rekey(None, Keys::default(), NOW, &mut system_rng())
            .err(),
        Some(Error::Locked),
        "standard secrets need a session to be resealed"
    );
    let session = store.unlock_standard(None, NOW, LEASE).unwrap();
    let keys = Keys {
        standard: Some(&session),
        guarded: None,
    };
    let store = store.rekey(None, keys, NOW, &mut system_rng()).unwrap();
    assert_eq!(read(&store, "visa").unwrap(), CANARY);
    assert_ne!(std::fs::read(&scratch.paths().key).unwrap(), old_key);
    let old = scratch.0.join("old.key");
    owner_only_copy(&old_key, &old);
    assert_eq!(
        Store::unlock(Paths {
            key: old,
            ..scratch.paths()
        })
        .err(),
        Some(Error::Tampered)
    );
    for (secret, old_key) in [("visa", &old_root), ("amex", &old_standard)] {
        assert!(!file(&scratch, secret, 1).exists(), "old generation of {secret} kept");
        let sealed = sealed(&scratch, secret, 2);
        assert_eq!(
            xwing::open(&sealed, &Identity::derive(old_key)).err(),
            Some(Error::NotARecipient)
        );
        assert!(
            xwing::open(&sealed, &Identity::derive(&recovery_of(&scratch))).is_ok(),
            "recovery kept for {secret}"
        );
    }
    let session = store.unlock_standard(None, NOW, LEASE).unwrap();
    assert_eq!(
        read_with(
            &Store::unlock(scratch.paths()).unwrap(),
            "amex",
            Unlock::Standard(&session),
            NOW
        )
        .unwrap(),
        b"other"
    );
}

/// With guarded secrets on a node that has a guarded key, a rekey needs one
/// confirmation, and without it nothing changes.
#[test]
fn rekey_with_guarded_secrets_needs_a_confirmation() {
    let scratch = Scratch::new();
    let device = Scripted::new(7);
    let store = init_with(&scratch, &device);
    put_at(&store, "visa", Tier::Guarded, CANARY, Expect::Absent).unwrap();
    let before = every_file(&scratch.paths().vault);
    let session = store.unlock_standard(Some(&device), NOW, LEASE).unwrap();
    let refused = Store::unlock(scratch.paths()).unwrap().rekey(
        Some(&device),
        Keys {
            standard: Some(&session),
            guarded: None,
        },
        NOW,
        &mut system_rng(),
    );
    assert_eq!(refused.err(), Some(Error::PresenceRequired));
    assert_eq!(every_file(&scratch.paths().vault), before, "nothing changed");
    let keys = Keys {
        standard: Some(&session),
        guarded: Some(store.presence(&device).unwrap()),
    };
    let store = store.rekey(Some(&device), keys, NOW, &mut system_rng()).unwrap();
    assert_eq!(
        read_with(&store, "visa", Unlock::Guarded(store.presence(&device).unwrap()), NOW).unwrap(),
        CANARY
    );
}

/// The key file is lost; the offline recovery key opens every tier,
/// authenticates the index with its own MAC and moves everything to a new
/// key file.
#[test]
fn recovery_opens_every_tier_and_moves_the_vault_to_a_new_key() {
    let scratch = Scratch::new();
    let device = Scripted::new(7);
    let store = init_with(&scratch, &device);
    Tier::ALL.into_iter().for_each(|tier| {
        put_at(&store, tier.as_str(), tier, CANARY, Expect::Absent).unwrap();
    });
    let lost_root = root_of(&scratch);
    drop(store);
    std::fs::remove_file(scratch.paths().key).unwrap();
    std::fs::remove_file(scratch.paths().anchor).unwrap();
    let replacement = Scripted::new(9);
    let store = Store::recover(
        scratch.paths(),
        &scratch.recovery(),
        Some(&replacement),
        NOW,
        &mut system_rng(),
    )
    .unwrap();
    assert_eq!(read(&store, "everyday").unwrap(), CANARY);
    let session = store.unlock_standard(Some(&replacement), NOW, LEASE).unwrap();
    assert_eq!(
        read_with(&store, "standard", Unlock::Standard(&session), NOW).unwrap(),
        CANARY
    );
    assert_eq!(
        read_with(
            &store,
            "guarded",
            Unlock::Guarded(store.presence(&replacement).unwrap()),
            NOW
        )
        .unwrap(),
        CANARY
    );
    assert_eq!(
        xwing::open(&sealed(&scratch, "everyday", 2), &Identity::derive(&lost_root)).err(),
        Some(Error::NotARecipient)
    );
    let other = Scratch::new();
    init(&other);
    assert_eq!(
        Store::recover(scratch.paths(), &other.recovery(), None, NOW, &mut system_rng()).err(),
        Some(Error::Tampered),
        "a stranger's key in the recovery role"
    );
}

#[test]
fn remove_drops_the_file_and_the_entry() {
    let scratch = Scratch::new();
    let store = init(&scratch);
    put(&store, "visa", CANARY, Expect::Absent).unwrap();
    store.remove(&name("visa")).unwrap();
    assert!(!file(&scratch, "visa", 1).exists());
    assert_eq!(store.list().unwrap().len(), 0);
    assert_eq!(store.remove(&name("visa")).err(), Some(Error::Missing(name("visa"))));
}

#[test]
fn init_is_all_or_nothing() {
    let scratch = Scratch::new();
    assert!(Store::init(scratch.paths(), &scratch.recovery(), Some(&Failing), &mut system_rng()).is_err());
    let paths = scratch.paths();
    for leftover in [&paths.key, &paths.anchor, &paths.vault, &scratch.recovery()] {
        assert!(!leftover.exists(), "{} was left behind", leftover.display());
    }
    init(&scratch);
    assert_eq!(
        Store::init(scratch.paths(), &scratch.recovery(), None, &mut system_rng()).err(),
        Some(Error::AlreadyInitialized)
    );
    assert!(
        Store::unlock(scratch.paths()).is_ok(),
        "a refused second init must not touch the first"
    );
}

#[test]
fn the_hardware_factor_gates_standard_in_addition_to_the_key_file() {
    let scratch = Scratch::new();
    let device = Scripted::new(7);
    let store = init_with(&scratch, &device);
    assert!(store.has_factor());
    put_at(&store, "token", Tier::Standard, CANARY, Expect::Absent).unwrap();
    let standard = |factor: Option<&dyn HardwareFactor>| {
        store
            .unlock_standard(factor, NOW, LEASE)
            .and_then(|session| read_with(&store, "token", Unlock::Standard(&session), NOW))
    };
    assert_eq!(standard(None).err(), Some(Error::Locked));
    assert_eq!(standard(Some(&Scripted::new(8))).err(), Some(Error::NotARecipient));
    assert_eq!(standard(Some(&Failing)).err(), Some(Error::Enclave("scripted failure")));
    assert_eq!(standard(Some(&device)).unwrap(), CANARY);
    // The file secret alone is not the standard key.
    let text = std::fs::read_to_string(scratch.paths().key).unwrap();
    let alone = scratch.0.join("file-only.key");
    owner_only_copy(&text.as_bytes()[..=text.find('\n').unwrap()], &alone);
    let file_only = KeyFile::new(alone, None).read().unwrap().standard(None).unwrap();
    assert_eq!(
        xwing::open(&sealed(&scratch, "token", 1), &Identity::derive(&file_only)).err(),
        Some(Error::NotARecipient)
    );
    // A lost device: the recovery key still opens everything.
    let store = Store::recover(scratch.paths(), &scratch.recovery(), None, NOW, &mut system_rng()).unwrap();
    assert!(!store.has_factor());
    let session = store.unlock_standard(None, NOW, LEASE).unwrap();
    assert_eq!(
        read_with(&store, "token", Unlock::Standard(&session), NOW).unwrap(),
        CANARY
    );
}

#[test]
fn key_files_must_be_owner_only_regular_files() {
    let scratch = Scratch::new();
    let path = scratch.0.join("root.key");
    let source = KeyFile::new(path.clone(), None);
    let key = source.create(&mut system_rng()).unwrap();
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o400);
    assert_eq!(source.create(&mut system_rng()).err(), Some(Error::AlreadyInitialized));
    assert_eq!(
        Identity::derive(&source.read().unwrap().everyday()).recipient(),
        Identity::derive(&key.node.everyday()).recipient()
    );
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(source.read().is_ok());
    for loose in [0o640, 0o604, 0o644, 0o440] {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(loose)).unwrap();
        assert!(
            matches!(source.read(), Err(Error::UnsafeKeyFile(_))),
            "mode {loose:o} accepted"
        );
    }
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
    let link = scratch.0.join("link.key");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    assert!(matches!(KeyFile::new(link, None).read(), Err(Error::UnsafeKeyFile(_))));
    let other = scratch.0.join("not-a-key");
    owner_only_copy(b"hello", &other);
    assert!(matches!(KeyFile::new(other, None).read(), Err(Error::UnsafeKeyFile(_))));
    let old = scratch.0.join("old.key");
    owner_only_copy(b"control-secrets-key-v1:AAAA\n", &old);
    assert_eq!(KeyFile::new(old, None).read().err(), Some(Error::OldFormat));
}

#[test]
fn an_interrupted_rekey_is_reported_not_overwritten() {
    let scratch = Scratch::new();
    let store = init(&scratch);
    let mut next = scratch.paths().key.into_os_string();
    next.push(".next");
    std::fs::write(PathBuf::from(&next), b"left over").unwrap();
    assert_eq!(
        store.rekey(None, Keys::default(), NOW, &mut system_rng()).err(),
        Some(Error::InterruptedRekey)
    );
    assert_eq!(std::fs::read(PathBuf::from(&next)).unwrap(), b"left over");
}
