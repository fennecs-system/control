//! The vault's guarantees, each shown by an attack that must fail.
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use control_secrets::xwing::{self, Identity, XWing};
use control_secrets::{
    Backend, Error, FsDir, Generation, KeyFile, KeySource, Metadata, RootKey, Sealed, Secret, SecretName, UnixSeconds,
    Vault, system_rng,
};

const CANARY: &[u8] = b"CANARY-4111-1111-1111-1111-cvv-737";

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

    fn vault(&self) -> PathBuf {
        self.0.join("secrets")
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

const NOW: UnixSeconds = UnixSeconds(1_800_000_000);

struct Setup {
    scratch: Scratch,
    root: RootKey,
    recovery: RootKey,
}

fn setup() -> Setup {
    let scratch = Scratch::new();
    let mut rng = system_rng();
    let (root, recovery) = (RootKey::generate(&mut rng), RootKey::generate(&mut rng));
    let dir = FsDir::private(&scratch.vault()).unwrap();
    xwing::create_vault(dir, &root, Identity::derive(&recovery).recipient()).unwrap();
    Setup {
        scratch,
        root,
        recovery,
    }
}

impl Setup {
    fn open(&self) -> Vault<XWing, FsDir> {
        xwing::open_vault(FsDir::existing(&self.scratch.vault()).unwrap(), &self.root).unwrap()
    }

    fn file(&self, secret: &str, generation: u64) -> PathBuf {
        self.scratch.vault().join(format!("{secret}.{generation}.sec"))
    }
}

fn every_file(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .map(|path| (path.clone(), std::fs::read(path).unwrap()))
        .collect()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

#[test]
fn round_trip_and_list_shows_metadata_only() {
    let setup = setup();
    let mut vault = setup.open();
    let entry = vault
        .add(name("visa"), &value(CANARY), false, NOW, &mut system_rng())
        .unwrap();
    assert_eq!(entry.generation, Generation(1));
    let reopened = setup.open();
    assert_eq!(reopened.open_secret(&name("visa")).unwrap().expose(), CANARY);
    let listed: Vec<_> = reopened
        .list()
        .map(|(name, entry)| (name.as_str().to_owned(), entry.generation))
        .collect();
    assert_eq!(listed, [("visa".to_owned(), Generation(1))]);
}

#[test]
fn the_canary_never_appears_at_rest_in_debug_or_in_errors() {
    let setup = setup();
    let mut vault = setup.open();
    vault
        .add(name("visa"), &value(CANARY), false, NOW, &mut system_rng())
        .unwrap();
    for (path, bytes) in every_file(&setup.scratch.vault()) {
        assert!(!contains(&bytes, CANARY), "{} holds the value", path.display());
    }
    let listing = format!("{:?}", vault.list().collect::<Vec<_>>());
    assert!(!contains(listing.as_bytes(), CANARY));
    let sealed = Sealed(std::fs::read(setup.file("visa", 1)).unwrap());
    assert!(!contains(format!("{sealed:?}").as_bytes(), CANARY));
    // Every failure an operator can see, in both forms.
    std::fs::write(setup.file("visa", 1), b"garbage").unwrap();
    let failures = [
        vault.open_secret(&name("visa")).err().unwrap(),
        vault
            .add(name("visa"), &value(CANARY), false, NOW, &mut system_rng())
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
fn any_altered_byte_of_a_sealed_file_fails_authentication() {
    let setup = setup();
    let mut vault = setup.open();
    vault
        .add(name("visa"), &value(CANARY), false, NOW, &mut system_rng())
        .unwrap();
    let original = std::fs::read(setup.file("visa", 1)).unwrap();
    let identity = Identity::derive(&setup.root);
    let expected = Metadata {
        name: name("visa"),
        generation: Generation(1),
        created: NOW,
    };
    // Bypasses the index digest, so this proves the AEAD alone catches it.
    let backend = XWing::new(Identity::derive(&setup.root), vec![identity.recipient().clone()]).unwrap();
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
    // Through the vault, the index digest refuses it before decryption.
    std::fs::write(setup.file("visa", 1), &altered).unwrap();
    assert_eq!(
        vault.open_secret(&name("visa")).err(),
        Some(Error::NotIndexed(name("visa")))
    );
    let mut truncated = original;
    truncated.truncate(truncated.len() - 1);
    assert!(backend.open(&expected, &Sealed(truncated)).is_err());
}

#[test]
fn altered_metadata_fails_even_when_the_expectation_matches() {
    let setup = setup();
    let mut vault = setup.open();
    vault
        .add(name("visa"), &value(CANARY), false, NOW, &mut system_rng())
        .unwrap();
    let mut bytes = std::fs::read(setup.file("visa", 1)).unwrap();
    // MAGIC (16) | len (1) | "visa" (4) | generation (8): bump the generation.
    bytes[16 + 1 + 4 + 7] = 2;
    let claimed = Metadata {
        name: name("visa"),
        generation: Generation(2),
        created: NOW,
    };
    let backend = XWing::new(
        Identity::derive(&setup.root),
        vec![Identity::derive(&setup.root).recipient().clone()],
    )
    .unwrap();
    assert_eq!(backend.inspect(&Sealed(bytes.clone())).unwrap(), claimed);
    assert_eq!(backend.open(&claimed, &Sealed(bytes)).err(), Some(Error::Tampered));
}

#[test]
fn an_altered_index_is_refused() {
    let setup = setup();
    let mut vault = setup.open();
    vault
        .add(name("visa"), &value(CANARY), false, NOW, &mut system_rng())
        .unwrap();
    let path = setup.scratch.vault().join("index.json");
    let index = std::fs::read_to_string(&path).unwrap();
    let altered = index.replacen("\\\"generation\\\":1", "\\\"generation\\\":2", 1);
    assert_ne!(altered, index);
    std::fs::write(&path, altered).unwrap();
    assert_eq!(
        xwing::open_vault(FsDir::existing(&setup.scratch.vault()).unwrap(), &setup.root).err(),
        Some(Error::Tampered)
    );
}

#[test]
fn files_swapped_between_names_are_refused() {
    let setup = setup();
    let mut vault = setup.open();
    vault
        .add(name("visa"), &value(CANARY), false, NOW, &mut system_rng())
        .unwrap();
    vault
        .add(name("amex"), &value(b"other"), false, NOW, &mut system_rng())
        .unwrap();
    std::fs::copy(setup.file("visa", 1), setup.file("amex", 1)).unwrap();
    assert_eq!(
        vault.open_secret(&name("amex")).err(),
        Some(Error::Swapped {
            expected: name("amex"),
            found: name("visa")
        })
    );
}

#[test]
fn a_restored_older_generation_is_refused() {
    let setup = setup();
    let mut vault = setup.open();
    vault
        .add(name("visa"), &value(b"old card"), false, NOW, &mut system_rng())
        .unwrap();
    let old = std::fs::read(setup.file("visa", 1)).unwrap();
    assert_eq!(
        vault
            .add(name("visa"), &value(b"x"), false, NOW, &mut system_rng())
            .err(),
        Some(Error::Exists(name("visa")))
    );
    vault
        .add(name("visa"), &value(CANARY), true, NOW, &mut system_rng())
        .unwrap();
    assert!(!setup.file("visa", 1).exists(), "the replaced generation is removed");
    std::fs::write(setup.file("visa", 2), old).unwrap();
    assert_eq!(
        vault.open_secret(&name("visa")).err(),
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
    let setup = setup();
    let mut vault = setup.open();
    vault
        .add(name("visa"), &value(CANARY), false, NOW, &mut system_rng())
        .unwrap();
    let recipients = [
        Identity::derive(&setup.root).recipient().clone(),
        Identity::derive(&setup.recovery).recipient().clone(),
    ];
    let meta = Metadata {
        name: name("visa"),
        generation: Generation(1),
        created: NOW,
    };
    let forged = xwing::seal(&meta, &value(b"attacker's card"), &recipients, &mut system_rng()).unwrap();
    std::fs::write(setup.file("visa", 1), forged.0).unwrap();
    assert_eq!(
        vault.open_secret(&name("visa")).err(),
        Some(Error::NotIndexed(name("visa")))
    );
}

/// Stated limit: restoring the whole directory (index and files together) to
/// an earlier consistent copy is not detectable without a monotonic counter
/// outside the directory (TPM NV index, Secure Enclave), which is not built.
#[test]
fn whole_directory_rollback_is_not_detected() {
    let setup = setup();
    let mut vault = setup.open();
    vault
        .add(name("visa"), &value(b"old card"), false, NOW, &mut system_rng())
        .unwrap();
    let snapshot = every_file(&setup.scratch.vault());
    vault
        .add(name("visa"), &value(CANARY), true, NOW, &mut system_rng())
        .unwrap();
    every_file(&setup.scratch.vault())
        .iter()
        .for_each(|(path, _)| std::fs::remove_file(path).unwrap());
    snapshot
        .iter()
        .for_each(|(path, bytes)| std::fs::write(path, bytes).unwrap());
    assert_eq!(setup.open().open_secret(&name("visa")).unwrap().expose(), b"old card");
}

#[test]
fn a_wrong_key_opens_nothing() {
    let setup = setup();
    let mut vault = setup.open();
    vault
        .add(name("visa"), &value(CANARY), false, NOW, &mut system_rng())
        .unwrap();
    let stranger = RootKey::generate(&mut system_rng());
    assert_eq!(
        xwing::open_vault(FsDir::existing(&setup.scratch.vault()).unwrap(), &stranger).err(),
        Some(Error::Tampered)
    );
    let sealed = Sealed(std::fs::read(setup.file("visa", 1)).unwrap());
    assert_eq!(
        xwing::open(&sealed, &Identity::derive(&stranger)).err(),
        Some(Error::NotARecipient)
    );
}

#[test]
fn the_recovery_key_opens_every_file() {
    let setup = setup();
    let mut vault = setup.open();
    vault
        .add(name("visa"), &value(CANARY), false, NOW, &mut system_rng())
        .unwrap();
    let sealed = Sealed(std::fs::read(setup.file("visa", 1)).unwrap());
    let (meta, secret) = xwing::open(&sealed, &Identity::derive(&setup.recovery)).unwrap();
    assert_eq!((meta.name, secret.expose()), (name("visa"), CANARY));
}

#[test]
fn rekey_reseals_everything_and_the_old_key_opens_nothing() {
    let setup = setup();
    let mut vault = setup.open();
    vault
        .add(name("visa"), &value(CANARY), false, NOW, &mut system_rng())
        .unwrap();
    vault
        .add(name("amex"), &value(b"other"), false, NOW, &mut system_rng())
        .unwrap();
    let old_files = every_file(&setup.scratch.vault());
    let next = RootKey::generate(&mut system_rng());
    let mut committed = false;
    let vault = xwing::rekey_vault(vault, &next, NOW, &mut system_rng(), || {
        committed = true;
        Ok(())
    })
    .unwrap();
    assert!(committed);
    assert_eq!(vault.open_secret(&name("visa")).unwrap().expose(), CANARY);
    assert_eq!(
        xwing::open_vault(FsDir::existing(&setup.scratch.vault()).unwrap(), &setup.root).err(),
        Some(Error::Tampered)
    );
    for secret in ["visa", "amex"] {
        assert!(!setup.file(secret, 1).exists(), "old generation of {secret} kept");
        let sealed = Sealed(std::fs::read(setup.file(secret, 2)).unwrap());
        assert_eq!(
            xwing::open(&sealed, &Identity::derive(&setup.root)).err(),
            Some(Error::NotARecipient)
        );
        assert!(
            xwing::open(&sealed, &Identity::derive(&setup.recovery)).is_ok(),
            "recovery kept for {secret}"
        );
    }
    let reopened = xwing::open_vault(FsDir::existing(&setup.scratch.vault()).unwrap(), &next).unwrap();
    assert_eq!(reopened.open_secret(&name("amex")).unwrap().expose(), b"other");
    assert!(
        old_files
            .iter()
            .all(|(path, _)| !path.ends_with("visa.1.sec") || !path.exists())
    );
}

#[test]
fn remove_drops_the_file_and_the_entry() {
    let setup = setup();
    let mut vault = setup.open();
    vault
        .add(name("visa"), &value(CANARY), false, NOW, &mut system_rng())
        .unwrap();
    vault.remove(&name("visa")).unwrap();
    assert!(!setup.file("visa", 1).exists());
    assert_eq!(setup.open().list().count(), 0);
    assert_eq!(vault.remove(&name("visa")).err(), Some(Error::Missing(name("visa"))));
}

#[test]
fn init_refuses_an_existing_vault() {
    let setup = setup();
    let dir = FsDir::existing(&setup.scratch.vault()).unwrap();
    let recovery = Identity::derive(&setup.recovery);
    assert_eq!(
        xwing::create_vault(dir, &setup.root, recovery.recipient()).err(),
        Some(Error::AlreadyInitialized)
    );
}

#[test]
fn key_files_must_be_owner_only_regular_files() {
    let scratch = Scratch::new();
    let path = scratch.0.join("root.key");
    let source = KeyFile::new(path.clone());
    let key = RootKey::generate(&mut system_rng());
    source.create(&key).unwrap();
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o400);
    assert_eq!(source.create(&key).err(), Some(Error::AlreadyInitialized));
    let unlocked = source.unlock().unwrap();
    assert_eq!(
        Identity::derive(&unlocked).recipient(),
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
    assert!(matches!(KeyFile::new(link).unlock(), Err(Error::UnsafeKeyFile(_))));
    let other = scratch.0.join("not-a-key");
    std::fs::write(&other, b"hello").unwrap();
    std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o400)).unwrap();
    assert!(matches!(KeyFile::new(other).unlock(), Err(Error::UnsafeKeyFile(_))));
}

#[test]
fn a_staged_key_replaces_the_old_only_on_commit() {
    let scratch = Scratch::new();
    let source = KeyFile::new(scratch.0.join("root.key"));
    let (old, new) = (
        RootKey::generate(&mut system_rng()),
        RootKey::generate(&mut system_rng()),
    );
    source.create(&old).unwrap();
    let staged = source.stage(&new).unwrap();
    assert_eq!(source.stage(&new).err(), Some(Error::AlreadyInitialized));
    assert_eq!(
        Identity::derive(&source.unlock().unwrap()).recipient(),
        Identity::derive(&old).recipient()
    );
    staged.commit().unwrap();
    assert_eq!(
        Identity::derive(&source.unlock().unwrap()).recipient(),
        Identity::derive(&new).recipient()
    );
}
