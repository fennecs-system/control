use super::*;

#[test]
fn git_view_never_renders_secrets_and_separates_sections_by_tab() {
    let make = |tab| GitView {
        tab,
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
        allow_dispatch: false,
        repositories: vec![
            view::RepoEntry {
                repository: "fennecs-system/control".into(),
                base: "main".into(),
                token_secret: None,
                ssh_secret: None,
                allow_merge: true,
                allow_dispatch: false,
                primary: true,
            },
            view::RepoEntry {
                repository: "fennecs-system/infra".into(),
                base: "prod".into(),
                token_secret: None,
                ssh_secret: None,
                allow_merge: true,
                allow_dispatch: true,
                primary: false,
            },
        ],
        notice: None,
    };

    let overview = make(view::Tab::Overview).render();
    assert!(overview.contains("fennecs-system/control"));
    assert!(overview.contains("/github?tab=token"));
    assert!(overview.contains("/github?tab=ssh"));
    assert!(overview.contains("optional · not stored"));
    assert!(!overview.contains("name='value'"), "overview must stay uncluttered");

    let repo = make(view::Tab::Repository).render();
    assert!(repo.contains("action='/github/configure'"));
    assert!(repo.contains("action='/github/repos/add'"));
    assert!(repo.contains("action='/github/repos/remove'"));
    assert!(repo.contains("fennecs-system/infra"));
    assert!(repo.contains("required for PRs"));
    assert!(repo.contains("optional · git SSH only"));
    assert!(repo.contains("name='allow_dispatch'"));

    let token = make(view::Tab::Token).render();
    assert!(token.contains("action='/secrets'"));
    assert!(token.contains("name='return' value='github'"));
    assert!(token.contains("Store GitHub API token in vault"));
    assert!(!token.contains("Store Git SSH private key in vault"));
    assert!(
        !token.contains("value='guarded'"),
        "unusable Guarded tier must not be offered"
    );

    let ssh = make(view::Tab::Ssh).render();
    assert!(ssh.contains("action='/secrets'"));
    assert!(ssh.contains("Store Git SSH private key in vault"));
    assert!(ssh.contains("<span class='tag'>optional</span>"));
    assert!(!ssh.contains("Store GitHub API token in vault"));
    assert!(!ssh.contains("value='guarded'"));

    let merge = make(view::Tab::Merge).render();
    assert!(merge.contains("action='/github/merge'"));
    assert!(merge.contains("<select name='repository'>"));
    assert!(merge.contains("fennecs-system/infra"));
    assert!(merge.contains("<option value='squash' selected>"));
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
