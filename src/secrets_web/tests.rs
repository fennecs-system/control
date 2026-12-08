use super::*;
use std::time::Duration;

#[test]
fn form_preserves_paths_with_spaces_and_never_puts_values_in_args() {
    let fields = crate::fields("action=init&recovery=%2Ftmp%2Fmy+offline+key&enclave=yes&value=CANARY");
    assert_eq!(
        form_args(&fields).unwrap(),
        ["init", "--recovery-out", "/tmp/my offline key", "--secure-enclave"]
    );
    let fields = crate::fields("action=add&name=google-client-secret&tier=standard&replace=yes&value=CANARY");
    assert_eq!(
        form_args(&fields).unwrap(),
        ["add", "google-client-secret", "--tier", "standard", "--replace"]
    );
}

#[test]
fn vault_view_renders_locked_state_with_topbar_unlock_and_dimmed_body() {
    let view = VaultView {
        standing: Standing::Locked,
        entries: Some(vec![
            SecretRow {
                name: "discord-bot-token".into(),
                tier: Tier::Everyday,
                generation: 2,
                updated: 1_763_380_800,
            },
            SecretRow {
                name: "github-token".into(),
                tier: Tier::Standard,
                generation: 1,
                updated: 1_763_380_800,
            },
        ]),
        notice: None,
        just_unlocked: false,
    };
    let html = view.render();
    assert!(html.contains("href='/secrets' aria-current='page'>Vault</a>"));
    assert!(html.contains(
        "<a href='/?view=manage'>Manage</a><span class='slash' aria-hidden='true'>/</span><span>Vault</span>"
    ));
    assert!(html.contains("<div class='vault-topbar'>"));
    assert!(html.contains("action='/secrets/unlock'"));
    assert!(html.contains("class='vault-body vault-locked'"));
    // Unlock button sits in the top bar, before the dimmed locked body.
    assert!(
        html.find("action='/secrets/unlock'").unwrap() < html.find("class='vault-body vault-locked'").unwrap(),
        "top-bar unlock button must remain outside the dimmed locked container"
    );
    assert!(html.contains("<code>discord-bot-token</code>"));
    assert!(html.contains("<code>github-token</code>"));
    assert!(html.contains("2025-11-17 12:00 UTC"));
    assert!(html.contains("#2"));
    // Add secret sits on the Secrets card header; per-row Edit menu pre-fills the secret name.
    assert!(html.contains(
        "<div class='record-head'><h3>Secrets</h3><details class='vault-add'><summary class='primary'>＋ Add secret</summary>"
    ));
    assert!(html.contains("<th class='vault-table-action'>Actions</th>"));
    assert!(html.contains("<details class='vault-row-menu'><summary aria-label='Edit secret'>Edit</summary>"));
    assert!(html.contains("<input type='hidden' name='name' value='discord-bot-token'>"));
    assert!(html.contains("<input type='hidden' name='name' value='github-token'>"));
    assert!(html.contains("<option value='everyday' selected>"));
    assert!(html.contains("<option value='standard' selected>"));
    // No separate top-level Add, Change tier, or Remove boxes.
    assert!(!html.contains("<h3>Add or replace secret</h3>"));
    assert!(!html.contains("<summary>Change tier</summary>"));
    assert!(!html.contains("<summary>Remove secret</summary>"));
    assert!(html.contains("<details class='record vault-details'><summary>Setup &amp; recovery</summary>"));
}

#[test]
fn vault_view_renders_unlocked_purple_banner_and_undimmed_body() {
    let view = VaultView {
        standing: Standing::Unlocked { seconds_left: 845 },
        entries: Some(Vec::new()),
        notice: None,
        just_unlocked: true,
    };
    let html = view.render();
    assert!(html.contains("vault-unlocked-banner fresh"));
    assert!(html.contains("14 min 5 s remaining"));
    assert!(html.contains("class='vault-body'"));
    assert!(!html.contains("vault-locked"));
    assert!(!html.contains("action='/secrets/unlock'"));
    assert!(html.contains("No secrets stored."));
    assert!(html.contains("<summary class='primary'>＋ Add secret</summary>"));
}

#[test]
fn vault_view_opens_setup_when_uninitialized_and_omits_add_button() {
    let view = VaultView {
        standing: Standing::Unavailable,
        entries: None,
        notice: None,
        just_unlocked: false,
    };
    let html = view.render();
    assert!(html.contains("Vault unavailable."));
    assert!(html.contains("<details class='record vault-details' open><summary>Setup &amp; recovery</summary>"));
    assert!(!html.contains("vault-add"));
}

#[test]
fn post_secrets_unlock_redirects_and_handles_unavailable_vault() {
    let missing = NodeSecrets::at(None, Duration::from_secs(900));
    let Response::Built(err_bytes) = http(
        &missing,
        "POST",
        "/secrets/unlock",
        b"",
        crate::Sidebar::Open,
        crate::navigation::SidebarDms::empty,
    )
    .unwrap() else {
        panic!("expected built response");
    };
    let err_text = String::from_utf8(err_bytes).unwrap();
    assert!(err_text.starts_with("HTTP/1.1 400 Bad Request"), "{err_text}");
    assert!(err_text.contains("save-error"));

    let root = crate::test_support::scratch("secrets-web-unlock");
    let paths = control_secrets::Paths {
        vault: root.join("secrets"),
        key: root.join("secrets.key"),
        anchor: root.join("secrets.anchor"),
    };
    let mut rng = control_secrets::system_rng();
    control_secrets::Store::init(paths.clone(), &root.join("recovery.key"), None, &mut rng).unwrap();
    let secrets = NodeSecrets::at(Some(paths), Duration::from_secs(900));
    let Response::Built(ok_bytes) = http(
        &secrets,
        "POST",
        "/secrets/unlock",
        b"",
        crate::Sidebar::Open,
        crate::navigation::SidebarDms::empty,
    )
    .unwrap() else {
        panic!("expected built response");
    };
    let ok_text = String::from_utf8(ok_bytes).unwrap();
    assert!(ok_text.starts_with("HTTP/1.1 303 See Other"), "{ok_text}");
    assert!(
        ok_text
            .to_ascii_lowercase()
            .contains("location: /secrets?ok=unlocked\r\n"),
        "{ok_text}"
    );

    // Loading real vault metadata via GET /secrets lists names/tiers and never values.
    let store = secrets.store().unwrap();
    let secret = control_secrets::Secret::read_from(&b"CANARY-secret-value"[..]).unwrap();
    store
        .put(
            control_secrets::SecretName::try_from("discord-bot-token").unwrap(),
            Tier::Everyday,
            &secret,
            control_secrets::Expect::Absent,
            UnixSeconds(1_763_380_800),
            &mut rng,
        )
        .unwrap();
    let Response::Built(page_bytes) = http(
        &secrets,
        "GET",
        "/secrets",
        b"",
        crate::Sidebar::Open,
        crate::navigation::SidebarDms::empty,
    )
    .unwrap() else {
        panic!("expected built response");
    };
    let page_text = String::from_utf8(page_bytes).unwrap();
    assert!(page_text.contains("<code>discord-bot-token</code>"));
    assert!(!page_text.contains("CANARY-secret-value"));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn return_location_maps_known_integration_pages_only() {
    assert_eq!(return_location(&crate::fields("return=google")), Some("/google"));
    assert_eq!(
        return_location(&crate::fields("return=github")),
        Some("/github?ok=secret_saved")
    );
    assert_eq!(
        return_location(&crate::fields("return=discord")),
        Some("/discord?ok=token_saved")
    );
    assert_eq!(
        return_location(&crate::fields("return=discord-access")),
        Some("/discord?ok=token_saved")
    );
    assert_eq!(return_location(&crate::fields("return=https://evil.example")), None);
}

#[test]
fn vault_page_route_preserves_recent_dms_in_sidebar() {
    let mut state = crate::State::default();
    let ebony = crate::chat::create(&mut state);
    state.chats.last_mut().unwrap().name = Some("Ebony".into());
    let store = crate::store::Store::new(state);
    let access = crate::access::Access::for_tests("vault-dms-session");
    let spawner = crate::test_support::threads();
    let header = "GET /secrets HTTP/1.1\r\nHost: 127.0.0.1:8080\r\nCookie: control_operator=vault-dms-session\r\n";
    let req = crate::server::routes::Request::parse(header);
    let mut effects = Vec::new();
    let response = String::from_utf8(
        crate::server::routes::respond(&req, b"", &store, &access, &spawner, &mut effects).into_bytes(),
    )
    .unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(
        response.contains(&format!("<a class='sidebar-dm-link' href='/dm/{ebony}' title='Ebony'>")),
        "GET /secrets must keep recent DMs visible in the workspace sidebar"
    );
}
