use super::*;

#[test]
fn git_view_never_renders_secrets_and_shows_vault_forms_when_available() {
    let view = GitView {
        vault_available: true,
        standing: Standing::PerUse,
        repository: "fennecs-system/control".into(),
        base: "main".into(),
        token_secret: DEFAULT_TOKEN_SECRET.into(),
        token_file_legacy: None,
        token_stored: Some(Tier::Standard),
        ssh_secret: Some(DEFAULT_SSH_SECRET.into()),
        ssh_stored: None,
        allow_merge: true,
        notice: None,
    };
    let html = view.render();
    assert!(html.contains("fennecs-system/control"));
    assert!(html.contains("action='/secrets'"));
    assert!(html.contains("name='return' value='github'"));
    assert!(html.contains("Store GitHub API token in vault"));
    assert!(html.contains("Store Git SSH private key in vault"));
    assert!(html.contains("action='/github/merge'"));
    assert!(html.contains("<option value='squash' selected>"));
    assert!(
        !html.contains("value='guarded'"),
        "unusable Guarded tier must not be offered"
    );
}

#[test]
fn ssh_key_materialization_validates_normalizes_crlf_and_scrubs_on_drop() {
    assert!(super::super::validate_ssh_private_key(b"not-a-key").is_err());
    let sample = b"-----BEGIN OPENSSH PRIVATE KEY-----\r\ntest-material\r\n-----END OPENSSH PRIVATE KEY-----";
    let path = {
        let key = super::super::EphemeralSshKey::materialize(sample).expect("materialize");
        let p = key.path().to_path_buf();
        assert!(p.exists());
        let written = std::fs::read(&p).unwrap();
        assert!(!written.contains(&b'\r'), "CRLF must be normalized for OpenSSH");
        assert!(written.ends_with(b"\n"));
        p
    };
    assert!(!path.exists(), "ephemeral SSH key must be scrubbed and deleted on drop");
}
