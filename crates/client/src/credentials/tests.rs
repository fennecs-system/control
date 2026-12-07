use super::*;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

fn temp_root(tag: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("control-creds-{tag}-{}-{stamp}", std::process::id()));
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).unwrap();
    dir
}

#[test]
fn per_origin_storage_keeps_remote_and_local_credentials_separate() {
    let root = temp_root("separate");
    let config_dir = root.join("config");
    let state_dir = root.join("state");
    fs::DirBuilder::new().mode(0o700).create(&config_dir).unwrap();
    fs::DirBuilder::new().mode(0o700).create(&state_dir).unwrap();

    let local_session_path = state_dir.join("operator-session");
    let local_token = "1".repeat(64);
    fs::write(&local_session_path, &local_token).unwrap();
    fs::set_permissions(&local_session_path, fs::Permissions::from_mode(0o600)).unwrap();

    let lan_a = ServerAddress::parse_with_lan("http://192.168.1.50:8080", true).unwrap();
    let tls_b: ServerAddress = "https://control.example.com".parse().unwrap();
    let loopback = ServerAddress::Loopback("127.0.0.1:8080".parse().unwrap());
    let token_a = "a".repeat(64);
    let token_b = "b".repeat(64);

    // Before connecting, remote origins refuse to fall back to local state/operator-session.
    assert!(load_for_in(None, &config_dir, Some(&local_session_path), &lan_a).is_err());
    assert!(load_for_in(None, &config_dir, Some(&local_session_path), &tls_b).is_err());
    // Loopback uses local state/operator-session.
    assert_eq!(
        load_for_in(None, &config_dir, Some(&local_session_path), &loopback).unwrap(),
        local_token
    );

    // Saving credentials for two remote origins preserves both and never touches local operator-session.
    save_in(&config_dir, &lan_a, &token_a).unwrap();
    save_in(&config_dir, &tls_b, &token_b).unwrap();

    assert_eq!(
        fs::read_to_string(&local_session_path).unwrap(),
        local_token,
        "remote connect must never overwrite local state/operator-session"
    );
    assert_eq!(
        load_for_in(None, &config_dir, Some(&local_session_path), &lan_a).unwrap(),
        token_a
    );
    assert_eq!(
        load_for_in(None, &config_dir, Some(&local_session_path), &tls_b).unwrap(),
        token_b
    );
    assert_eq!(
        load_for_in(None, &config_dir, Some(&local_session_path), &loopback).unwrap(),
        local_token
    );

    // Saved file must have strict 0600 permissions.
    let mode = fs::symlink_metadata(config_dir.join(FILE))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o077, 0);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn rejects_world_readable_credential_store() {
    let root = temp_root("perms");
    let config_dir = root.join("config");
    fs::DirBuilder::new().mode(0o700).create(&config_dir).unwrap();
    let lan = ServerAddress::parse_with_lan("http://10.0.0.5:8080", true).unwrap();
    save_in(&config_dir, &lan, &"c".repeat(64)).unwrap();
    fs::set_permissions(config_dir.join(FILE), fs::Permissions::from_mode(0o644)).unwrap();
    assert!(load_for_in(None, &config_dir, None, &lan).is_err());
    let _ = fs::remove_dir_all(&root);
}
