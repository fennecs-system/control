//! The vault's guarantees, each shown by an attack that must fail.
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use control_secrets::fs::FsDir;
use control_secrets::xwing::{self, Identity, XWing};
use control_secrets::{
    Backend, Error, Expect, Generation, HardwareFactor, KeyFile, KeySource, Metadata, Paths, RootKey, Sealed, Secret,
    SecretName, Store, UnixSeconds, system_rng,
};
use zeroize::Zeroizing;

const CANARY: &[u8] = b"CANARY-4111-1111-1111-1111-cvv-737";
const NOW: UnixSeconds = UnixSeconds(1_800_000_000);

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

fn put(store: &Store, secret: &str, bytes: &[u8], expect: Expect) -> Result<Generation, Error> {
    store
        .put(name(secret), &value(bytes), expect, NOW, &mut system_rng())
        .map(|entry| entry.generation)
}

fn read(store: &Store, secret: &str) -> Result<Vec<u8>, Error> {
    store
        .with_secret(&name(secret), |value| value.expose().to_vec())
        .map(|(bytes, _)| bytes)
}

fn file(scratch: &Scratch, secret: &str, generation: u64) -> PathBuf {
    scratch.paths().vault.join(format!("{secret}.{generation}.sec"))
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

fn root_of(scratch: &Scratch) -> RootKey {
    KeyFile::new(scratch.paths().key, None).unlock().unwrap()
}

fn recovery_of(scratch: &Scratch) -> RootKey {
    KeyFile::new(scratch.recovery(), None).unlock().unwrap()
}

fn sole_backend(root: &RootKey) -> XWing {
    XWing::new(Identity::derive(root), vec![Identity::derive(root).recipient().clone()]).unwrap()
}

fn owner_only_copy(from: &[u8], to: &Path) {
    std::fs::write(to, from).unwrap();
    std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o400)).unwrap();
}

#[test]
fn round_trip_and_list_shows_metadata_only() {
    let scratch = Scratch::new();
    let store = init(&scratch);
    assert_eq!(put(&store, "visa", CANARY, Expect::Absent), Ok(Generation(1)));
    let store = Store::unlock(scratch.paths(), None).unwrap();
    assert_eq!(read(&store, "visa").unwrap(), CANARY);
    let listed: Vec<_> = store
        .list()
        .unwrap()
        .into_iter()
        .map(|(name, entry)| (name, entry.generation))
        .collect();
    assert_eq!(listed, [(name("visa"), Generation(1))]);
}

#[test]
fn the_canary_never_appears_at_rest_in_debug_or_in_errors() {
    let scratch = Scratch::new();
    let store = init(&scratch);
    put(&store, "visa", CANARY, Expect::Absent).unwrap();
    let state = scratch.0.join("state");
    for (path, bytes) in every_file(&scratch.paths().vault).into_iter().chain(every_file(&state)) {
        assert!(!contains(&bytes, CANARY), "{} holds the value", path.display());
    }
    let listed = store.list().unwrap();
    let shown = format!("{store:?} {listed:?} {}", serde_json::to_string(&listed[0].1).unwrap());
    assert!(!contains(shown.as_bytes(), CANARY), "{shown}");
    std::fs::write(file(&scratch, "visa", 1), b"garbage").unwrap();
    let failures = [
        read(&store, "visa").err().unwrap(),
        put(&store, "visa", CANARY, Expect::Absent).err().unwrap(),
        put(&store, "visa", CANARY, Expect::Current(Generation(7)))
            .err()
            .unwrap(),
        Secret::read_from(&[b'x'; control_secrets::VALUE_LIMIT + 1][..])
            .err()
            .unwrap(),
    ];
    for error in failures {
        assert!(!contains(format!("{error} {error:?}").as_bytes(), CANARY));
    }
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
        .put(name("token"), &secret, Expect::Absent, NOW, &mut system_rng())
        .unwrap();
    let (length, generation) = store.with_secret(&name("token"), |value| value.expose().len()).unwrap();
    assert_eq!((length, generation), (CANARY.len(), Generation(1)));
}

/// A rotating credential: two holders read generation 1 and both refresh;
/// the second write is refused instead of silently undoing the first.
#[test]
fn concurrent_rotation_is_refused_not_lost() {
    let scratch = Scratch::new();
    let store = init(&scratch);
    put(&store, "google-refresh", b"token-1", Expect::Absent).unwrap();
    let (_, seen) = store.with_secret(&name("google-refresh"), |_| ()).unwrap();
    assert_eq!(
        put(&store, "google-refresh", b"token-2", Expect::Current(seen)),
        Ok(Generation(2))
    );
    assert_eq!(
        put(&store, "google-refresh", b"token-2b", Expect::Current(seen)),
        Err(Error::Conflict {
            name: name("google-refresh"),
            expected: Generation(1),
            found: Some(Generation(2))
        })
    );
    assert_eq!(read(&store, "google-refresh").unwrap(), b"token-2");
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
    let original = std::fs::read(file(&scratch, "visa", 1)).unwrap();
    let expected = Metadata {
        name: name("visa"),
        generation: Generation(1),
        created: NOW,
    };
    // Bypasses the index digest, so this proves the AEAD alone catches it.
    let backend = sole_backend(&root_of(&scratch));
    for position in (0..original.len()).filter(|position| *position < 64 || position % 5 == 0) {
        let mut altered = original.clone();
        altered[position] ^= 0x01;
        assert!(
            backend.open(&expected, &Sealed(altered)).is_err(),
            "byte {position} was not authenticated"
        );
    }
    let mut altered = original.clone();
    *altered.last_mut().unwrap() ^= 0x80;
    assert_eq!(
        backend.open(&expected, &Sealed(altered.clone())).err(),
        Some(Error::Tampered)
    );
    // Through the store, the index digest refuses it before decryption.
    std::fs::write(file(&scratch, "visa", 1), &altered).unwrap();
    assert_eq!(read(&store, "visa").err(), Some(Error::NotIndexed(name("visa"))));
    let mut truncated = original;
    truncated.truncate(truncated.len() - 1);
    assert!(backend.open(&expected, &Sealed(truncated)).is_err());
}

#[test]
fn altered_metadata_fails_even_when_the_expectation_matches() {
    let scratch = Scratch::new();
    let store = init(&scratch);
    put(&store, "visa", CANARY, Expect::Absent).unwrap();
    let mut bytes = std::fs::read(file(&scratch, "visa", 1)).unwrap();
    // MAGIC (16) | len (1) | "visa" (4) | generation (8): bump the generation.
    bytes[16 + 1 + 4 + 7] = 2;
    let claimed = Metadata {
        name: name("visa"),
        generation: Generation(2),
        created: NOW,
    };
    let backend = sole_backend(&root_of(&scratch));
    assert_eq!(backend.inspect(&Sealed(bytes.clone())).unwrap(), claimed);
    assert_eq!(backend.open(&claimed, &Sealed(bytes)).err(), Some(Error::Tampered));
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
    assert_eq!(Store::unlock(scratch.paths(), None).err(), Some(Error::Tampered));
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
    let meta = Metadata {
        name: name("visa"),
        generation: Generation(1),
        created: NOW,
    };
    let forged = xwing::seal(&meta, &value(b"attacker's card"), &recipients, &mut system_rng()).unwrap();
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
        Store::unlock(scratch.paths(), None).err(),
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
        read(&Store::unlock(scratch.paths(), None).unwrap(), "visa").unwrap(),
        b"old card"
    );
    std::fs::remove_file(&scratch.paths().anchor).unwrap();
    assert_eq!(Store::unlock(scratch.paths(), None).err(), Some(Error::AnchorMissing));
    let mut forged = anchor.clone();
    forged[0] = b'9';
    std::fs::write(&scratch.paths().anchor, forged).unwrap();
    assert_eq!(Store::unlock(scratch.paths(), None).err(), Some(Error::Tampered));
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
        Store::unlock(
            Paths {
                key: stranger,
                ..scratch.paths()
            },
            None
        )
        .err(),
        Some(Error::Tampered)
    );
    let sealed = Sealed(std::fs::read(file(&scratch, "visa", 1)).unwrap());
    assert_eq!(
        xwing::open(&sealed, &Identity::derive(&root_of(&other))).err(),
        Some(Error::NotARecipient)
    );
}

#[test]
fn rekey_reseals_everything_and_the_old_key_opens_nothing() {
    let scratch = Scratch::new();
    let store = init(&scratch);
    put(&store, "visa", CANARY, Expect::Absent).unwrap();
    put(&store, "amex", b"other", Expect::Absent).unwrap();
    let old_root = root_of(&scratch);
    let old_key = std::fs::read(&scratch.paths().key).unwrap();
    let store = store.rekey(None, NOW, &mut system_rng()).unwrap();
    assert_eq!(read(&store, "visa").unwrap(), CANARY);
    assert_ne!(std::fs::read(&scratch.paths().key).unwrap(), old_key);
    let old = scratch.0.join("old.key");
    owner_only_copy(&old_key, &old);
    assert_eq!(
        Store::unlock(
            Paths {
                key: old,
                ..scratch.paths()
            },
            None
        )
        .err(),
        Some(Error::Tampered)
    );
    for secret in ["visa", "amex"] {
        assert!(!file(&scratch, secret, 1).exists(), "old generation of {secret} kept");
        let sealed = Sealed(std::fs::read(file(&scratch, secret, 2)).unwrap());
        assert_eq!(
            xwing::open(&sealed, &Identity::derive(&old_root)).err(),
            Some(Error::NotARecipient)
        );
        assert!(
            xwing::open(&sealed, &Identity::derive(&recovery_of(&scratch))).is_ok(),
            "recovery kept for {secret}"
        );
    }
    assert_eq!(
        read(&Store::unlock(scratch.paths(), None).unwrap(), "amex").unwrap(),
        b"other"
    );
}

/// The key file is lost; the offline recovery key authenticates the index
/// with its own MAC and moves everything to a new key file.
#[test]
fn recover_moves_the_vault_to_a_new_key_with_the_recovery_key() {
    let scratch = Scratch::new();
    let store = init(&scratch);
    put(&store, "visa", CANARY, Expect::Absent).unwrap();
    let lost_root = root_of(&scratch);
    drop(store);
    std::fs::remove_file(scratch.paths().key).unwrap();
    std::fs::remove_file(scratch.paths().anchor).unwrap();
    let store = Store::recover(scratch.paths(), &scratch.recovery(), None, NOW, &mut system_rng()).unwrap();
    assert_eq!(read(&store, "visa").unwrap(), CANARY);
    assert_eq!(
        read(&Store::unlock(scratch.paths(), None).unwrap(), "visa").unwrap(),
        CANARY
    );
    let sealed = Sealed(std::fs::read(file(&scratch, "visa", 2)).unwrap());
    assert_eq!(
        xwing::open(&sealed, &Identity::derive(&lost_root)).err(),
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

/// A scripted device: derives bytes from a secret only it holds and the record.
struct Scripted([u8; 32]);

impl HardwareFactor for Scripted {
    fn name(&self) -> &'static str {
        "secure-enclave"
    }
    fn enroll(&self) -> Result<(Vec<u8>, Zeroizing<[u8; 32]>), Error> {
        let record = b"record".to_vec();
        let output = self.derive(&record)?;
        Ok((record, output))
    }
    fn derive(&self, record: &[u8]) -> Result<Zeroizing<[u8; 32]>, Error> {
        let mut out = Zeroizing::new(self.0);
        out.iter_mut()
            .zip(record.iter().cycle())
            .for_each(|(byte, salt)| *byte ^= salt);
        Ok(out)
    }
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
        Store::unlock(scratch.paths(), None).is_ok(),
        "a refused second init must not touch the first"
    );
}

#[test]
fn a_hardware_factor_is_required_in_addition_to_the_key_file() {
    let scratch = Scratch::new();
    let device = Scripted([7; 32]);
    let store = Store::init(scratch.paths(), &scratch.recovery(), Some(&device), &mut system_rng()).unwrap();
    assert_eq!(store.factor(), Some("secure-enclave"));
    put(&store, "visa", CANARY, Expect::Absent).unwrap();
    assert_eq!(
        Store::unlock(scratch.paths(), None).err(),
        Some(Error::FactorRequired("secure-enclave"))
    );
    assert_eq!(
        Store::unlock(scratch.paths(), Some(&Scripted([8; 32]))).err(),
        Some(Error::Tampered)
    );
    assert_eq!(
        Store::unlock(scratch.paths(), Some(&Failing)).err(),
        Some(Error::Enclave("scripted failure"))
    );
    assert_eq!(
        read(&Store::unlock(scratch.paths(), Some(&device)).unwrap(), "visa").unwrap(),
        CANARY
    );
    // The file secret alone is not the root key.
    let text = std::fs::read_to_string(scratch.paths().key).unwrap();
    let alone = scratch.0.join("file-only.key");
    owner_only_copy(&text.as_bytes()[..=text.find('\n').unwrap()], &alone);
    assert_eq!(
        Store::unlock(
            Paths {
                key: alone,
                ..scratch.paths()
            },
            None
        )
        .err(),
        Some(Error::Tampered)
    );
    // A lost device: the recovery key still opens everything.
    let store = Store::recover(scratch.paths(), &scratch.recovery(), None, NOW, &mut system_rng()).unwrap();
    assert_eq!(store.factor(), None);
    assert_eq!(read(&store, "visa").unwrap(), CANARY);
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
        Identity::derive(&source.unlock().unwrap()).recipient(),
        Identity::derive(&key).recipient()
    );
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(source.unlock().is_ok());
    for loose in [0o640, 0o604, 0o644, 0o440] {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(loose)).unwrap();
        assert!(
            matches!(source.unlock(), Err(Error::UnsafeKeyFile(_))),
            "mode {loose:o} accepted"
        );
    }
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
    let link = scratch.0.join("link.key");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    assert!(matches!(
        KeyFile::new(link, None).unlock(),
        Err(Error::UnsafeKeyFile(_))
    ));
    let other = scratch.0.join("not-a-key");
    owner_only_copy(b"hello", &other);
    assert!(matches!(
        KeyFile::new(other, None).unlock(),
        Err(Error::UnsafeKeyFile(_))
    ));
}

#[test]
fn an_interrupted_rekey_is_reported_not_overwritten() {
    let scratch = Scratch::new();
    let store = init(&scratch);
    let mut next = scratch.paths().key.into_os_string();
    next.push(".next");
    std::fs::write(PathBuf::from(&next), b"left over").unwrap();
    assert_eq!(
        store.rekey(None, NOW, &mut system_rng()).err(),
        Some(Error::InterruptedRekey)
    );
    assert_eq!(std::fs::read(PathBuf::from(&next)).unwrap(), b"left over");
}
