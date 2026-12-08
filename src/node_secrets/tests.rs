use super::*;
use crate::google_connect::{REFRESH_TOKEN, Vault};
use control_google::{Credentials, RefreshToken, TokenError};
use control_secrets::{Expect, Secret, SecretName, Tier};
use std::cell::Cell;

const START: u64 = 1_800_000_000;

/// A presence device that counts its prompts (every `derive` is one touch).
struct Touch {
    prompts: Cell<usize>,
    enrolled: Cell<u8>,
}
impl Touch {
    fn new() -> Self {
        Self {
            prompts: Cell::new(0),
            enrolled: Cell::new(0),
        }
    }
}
impl HardwareFactor for Touch {
    fn name(&self) -> &'static str {
        "secure-enclave"
    }
    fn enroll(&self) -> Result<(Vec<u8>, zeroize::Zeroizing<[u8; 32]>), Error> {
        self.enrolled.set(self.enrolled.get() + 1);
        let record = vec![self.enrolled.get()];
        let output = self.derive(&record)?;
        Ok((record, output))
    }
    fn derive(&self, record: &[u8]) -> Result<zeroize::Zeroizing<[u8; 32]>, Error> {
        self.prompts.set(self.prompts.get() + 1);
        Ok(zeroize::Zeroizing::new([record[0]; 32]))
    }
}

struct Scratch(std::path::PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A vault holding a Google sign-in, with `factor` enrolled if given.
fn vault(factor: Option<&dyn HardwareFactor>) -> (Scratch, Paths) {
    let root = crate::test_support::scratch("node-secrets");
    std::fs::create_dir_all(&root).unwrap();
    let paths = Paths {
        vault: root.join("vault"),
        key: root.join("vault.key"),
        anchor: root.join("vault.anchor"),
    };
    let store = Store::init(
        paths.clone(),
        &root.join("recovery.key"),
        factor,
        &mut control_secrets::system_rng(),
    )
    .unwrap();
    store
        .put(
            SecretName::try_from(REFRESH_TOKEN).unwrap(),
            Tier::Standard,
            &Secret::read_from(&b"1//stored"[..]).unwrap(),
            Expect::Absent,
            UnixSeconds(1),
            &mut control_secrets::system_rng(),
        )
        .unwrap();
    (Scratch(root), paths)
}

fn at(seconds: u64) -> UnixSeconds {
    UnixSeconds(START + seconds)
}

fn google(seconds: u64) -> control_google::UnixSeconds {
    control_google::UnixSeconds(START + seconds)
}

/// While locked, a hundred background refreshes are refused and prompt nothing.
#[test]
fn background_refreshes_while_locked_never_prompt() {
    let touch = Touch::new();
    let (_scratch, paths) = vault(Some(&touch));
    touch.prompts.set(0);
    let secrets = NodeSecrets::at(Some(paths), AUTO_LOCK);
    assert_eq!(secrets.standing(at(0)), Standing::Locked);
    for second in 0..100 {
        let vault = Vault::new(&secrets, google(second));
        assert_eq!(vault.connected(), Some(true), "the index needs no unlock");
        assert_eq!(vault.refresh_token().err(), Some(TokenError::Locked));
        assert_eq!(vault.client_secret().err(), Some(TokenError::Locked));
    }
    assert_eq!(touch.prompts.get(), 0);
}

/// One operator unlock serves every refresh and rotation until the
/// auto-lock; then it is locked again, still without prompting on its own.
#[test]
fn one_unlock_lasts_until_the_auto_lock() {
    let touch = Touch::new();
    let (_scratch, paths) = vault(Some(&touch));
    touch.prompts.set(0);
    let secrets = NodeSecrets::at(Some(paths), AUTO_LOCK);
    secrets.unlock(Some(&touch), || at(0)).unwrap();
    assert_eq!(touch.prompts.get(), 1);
    assert_eq!(secrets.standing(at(0)), Standing::Unlocked { seconds_left: 3600 });
    for n in 0..20 {
        let vault = Vault::new(&secrets, google(n * 170));
        assert!(vault.refresh_token().unwrap().expose().starts_with("1//"));
        vault
            .replace_refresh_token(&RefreshToken::new(format!("1//rotated-{n}")))
            .unwrap();
    }
    assert_eq!(secrets.standing(at(3599)), Standing::Unlocked { seconds_left: 1 });
    assert_eq!(secrets.standing(at(3600)), Standing::Locked);
    assert_eq!(
        Vault::new(&secrets, google(3600)).refresh_token().err(),
        Some(TokenError::Locked)
    );
    assert_eq!(touch.prompts.get(), 1, "one prompt, made by the operator");
}

/// An auto-lock of 0 unlocks for the action's own second only.
#[test]
fn an_auto_lock_of_zero_serves_only_the_unlocking_action() {
    let touch = Touch::new();
    let (_scratch, paths) = vault(Some(&touch));
    let secrets = NodeSecrets::at(Some(paths), Duration::ZERO);
    secrets.unlock(Some(&touch), || at(0)).unwrap();
    assert!(Vault::new(&secrets, google(0)).refresh_token().is_ok());
    assert_eq!(
        Vault::new(&secrets, google(1)).refresh_token().err(),
        Some(TokenError::Locked)
    );
}

/// Without a hardware factor nothing is held: each use reads the key file.
#[test]
fn without_a_factor_standard_opens_per_use() {
    let (_scratch, paths) = vault(None);
    let secrets = NodeSecrets::at(Some(paths), AUTO_LOCK);
    assert_eq!(secrets.standing(at(0)), Standing::PerUse);
    assert_eq!(
        Vault::new(&secrets, google(0)).refresh_token().unwrap().expose(),
        "1//stored"
    );
    assert_eq!(secrets.standing(at(0)), Standing::PerUse, "no session was kept");
}

#[test]
fn no_vault_is_unavailable_not_locked() {
    let secrets = NodeSecrets::at(None, AUTO_LOCK);
    assert_eq!(secrets.standing(at(0)), Standing::Unavailable);
    assert_eq!(
        Vault::new(&secrets, google(0)).refresh_token().err(),
        Some(TokenError::Unavailable)
    );
}

#[test]
fn replacing_the_key_drops_the_old_session_without_another_prompt() {
    let touch = Touch::new();
    let (_scratch, paths) = vault(Some(&touch));
    let secrets = NodeSecrets::at(Some(paths.clone()), AUTO_LOCK);
    secrets.unlock(Some(&touch), || at(0)).unwrap();

    let old = Store::unlock(paths).unwrap();
    let session = old.unlock_standard(Some(&touch), at(1), AUTO_LOCK).unwrap();
    old.rekey(
        Some(&touch),
        control_secrets::Keys {
            standard: Some(&session),
            guarded: None,
        },
        at(1),
        &mut control_secrets::system_rng(),
    )
    .unwrap();
    let touches = touch.prompts.get();
    assert_eq!(secrets.standing(at(2)), Standing::Locked);
    assert_eq!(
        Vault::new(&secrets, google(2)).refresh_token().err(),
        Some(TokenError::Locked)
    );
    assert_eq!(touch.prompts.get(), touches);
    secrets.unlock(Some(&touch), || at(3)).unwrap();
    assert!(Vault::new(&secrets, google(3)).refresh_token().is_ok());
}
