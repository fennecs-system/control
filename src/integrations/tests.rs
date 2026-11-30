use super::*;
use control_google::{Credentials, RefreshToken};
use std::cell::Cell;

/// A hardware factor that counts its prompts (every `derive` is one touch)
/// and can refuse them, as a headless server with no one to touch does.
struct Touch {
    prompts: Cell<usize>,
    refuse: Cell<bool>,
}
impl Touch {
    fn new() -> Self {
        Self {
            prompts: Cell::new(0),
            refuse: Cell::new(false),
        }
    }
}
impl control_secrets::HardwareFactor for Touch {
    fn name(&self) -> &'static str {
        "scripted-touch"
    }
    fn enroll(&self) -> Result<(Vec<u8>, zeroize::Zeroizing<[u8; 32]>), control_secrets::Error> {
        Ok((b"scripted".to_vec(), zeroize::Zeroizing::new([7; 32])))
    }
    fn derive(&self, _: &[u8]) -> Result<zeroize::Zeroizing<[u8; 32]>, control_secrets::Error> {
        self.prompts.set(self.prompts.get() + 1);
        if self.refuse.get() {
            return Err(control_secrets::Error::Enclave("refused"));
        }
        Ok(zeroize::Zeroizing::new([7; 32]))
    }
}

struct Scratch(std::path::PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn vault(name: &str, touch: &Touch) -> (Scratch, control_secrets::Paths) {
    let root = std::env::temp_dir().join(format!("control-unlock-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let paths = control_secrets::Paths {
        vault: root.join("vault"),
        key: root.join("vault.key"),
        anchor: root.join("vault.anchor"),
    };
    let store = control_secrets::Store::init(
        paths.clone(),
        &root.join("recovery.key"),
        Some(touch),
        &mut control_secrets::system_rng(),
    )
    .unwrap();
    let name = control_secrets::SecretName::try_from(crate::google_connect::REFRESH_TOKEN).unwrap();
    let token = control_secrets::Secret::read_from(&b"1//stored"[..]).unwrap();
    store
        .put(
            name,
            &token,
            control_secrets::Expect::Absent,
            control_secrets::UnixSeconds(1),
            &mut control_secrets::system_rng(),
        )
        .unwrap();
    (Scratch(root), paths)
}
fn open<'a>(
    paths: &'a control_secrets::Paths,
    touch: &'a Touch,
) -> impl FnOnce() -> io::Result<control_secrets::Store> + 'a {
    move || control_secrets::Store::unlock(paths.clone(), Some(touch)).map_err(|e| io::Error::other(e.to_string()))
}

#[test]
fn one_unlock_serves_every_refresh_and_rotation() {
    let touch = Touch::new();
    let (_scratch, paths) = vault("once", &touch);
    let integrations = Integrations::new();
    touch.prompts.set(0);
    assert!(integrations.unlock(open(&paths, &touch)));
    assert_eq!(touch.prompts.get(), 1);
    assert!(
        integrations.connected().google,
        "a stored sign-in is detected at unlock"
    );
    // Many reads and generation-checked writes, as hourly refreshes make.
    for n in 0..20 {
        let vault = crate::google_connect::Vault::over(integrations.secrets());
        assert!(vault.refresh_token().is_ok());
        vault
            .replace_refresh_token(&RefreshToken::new(format!("1//rotated-{n}")))
            .unwrap();
    }
    // Asking again does not unlock again.
    assert!(integrations.unlock(open(&paths, &touch)));
    assert_eq!(touch.prompts.get(), 1, "one prompt per process");
}

#[test]
fn a_refused_unlock_leaves_secrets_unavailable_until_the_operator_retries() {
    let touch = Touch::new();
    let (_scratch, paths) = vault("refused", &touch);
    let integrations = Integrations::new();
    touch.prompts.set(0);
    touch.refuse.set(true);
    assert!(!integrations.unlock(open(&paths, &touch)), "refused, not a crash");
    assert!(integrations.secrets().is_none());
    assert!(!integrations.connected().google);
    // Everything that needs the vault reports it unavailable and prompts nothing.
    for _ in 0..10 {
        let vault = crate::google_connect::Vault::over(integrations.secrets());
        assert_eq!(
            vault.refresh_token().err(),
            Some(control_google::TokenError::Unavailable)
        );
        assert_eq!(vault.connected(), None);
    }
    assert_eq!(touch.prompts.get(), 1);
    // The operator's action retries once.
    touch.refuse.set(false);
    assert!(integrations.unlock(open(&paths, &touch)));
    assert_eq!(touch.prompts.get(), 2);
    assert!(integrations.connected().google);
}

#[test]
fn a_new_server_value_holds_no_unlocked_vault() {
    // `Store::new` (every test, the stdio bridge) never unlocks on its own.
    let integrations = Integrations::new();
    assert!(integrations.secrets().is_none());
    assert!(!integrations.connected().google);
}
