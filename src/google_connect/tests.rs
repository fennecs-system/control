use super::*;
use crate::server::routes::{Admission, Request, admit};
use std::cell::RefCell;

const SESSION: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const CLIENT: &str = "123456789012-abcdefghijklmnop.apps.googleusercontent.com";
const REDIRECT: &str = "http://127.0.0.1:8080/google/callback";
const REFRESH: &str = "1//CANARY-refresh-token-6b11";
const NOW: UnixSeconds = UnixSeconds(1_800_000_000);

/// The `state` in an authorization URL (base64url, so never percent-encoded).
fn state_of(url: &str) -> String {
    url.split(['?', '&'])
        .find_map(|pair| pair.strip_prefix("state="))
        .unwrap()
        .to_owned()
}

fn head(method: &str, target: &str, extra: &str) -> String {
    format!("{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:8080\r\n{extra}Content-Length: 0\r\n\r\n")
}
/// Whether the request head gets past admission (operator gate included).
fn admitted(method: &str, target: &str, extra: &str) -> bool {
    let header = head(method, target, extra);
    matches!(
        admit(&Request::parse(&header), &crate::access::Access::for_tests(SESSION)),
        Admission::Body(_)
    )
}

#[test]
fn only_a_get_to_the_exact_callback_skips_the_operator_cookie() {
    let cookie = format!("Cookie: control_operator={SESSION}\r\n");
    assert!(admitted("GET", "/google/callback?state=x&code=y", ""));
    for (method, target) in [
        ("POST", "/google/callback"),
        ("PUT", "/google/callback?state=x"),
        ("GET", "/google/callback/extra"),
        ("GET", "/google/callbacks?state=x"),
        ("GET", "/google"),
        ("POST", "/google/connect"),
        ("POST", "/google/client"),
        ("POST", "/google/unlock"),
        ("POST", "/google/disconnect"),
        ("POST", "/google/document"),
        ("GET", "/secrets"),
        ("POST", "/secrets/value?name=google-client-secret"),
        ("GET", "/"),
    ] {
        assert!(!admitted(method, target, ""), "{method} {target} needs the cookie");
        assert!(admitted(method, target, &cookie), "{method} {target} with the cookie");
    }
    // Another site cannot start a sign-in, even riding the operator's cookie.
    let foreign = format!("{cookie}Origin: http://evil.example\r\n");
    assert!(!admitted("POST", "/google/connect", &foreign));
    assert!(!admitted("POST", "/secrets/value?name=google-client-secret", &foreign));
    // Nor reach the callback from anywhere but loopback.
    let remote = "GET /google/callback?state=x HTTP/1.1\r\nHost: 100.64.0.1:8080\r\nContent-Length: 0\r\n\r\n";
    assert!(matches!(
        admit(&Request::parse(remote), &crate::access::Access::for_tests(SESSION)),
        Admission::Answer(_)
    ));
}

/// The callback route itself: what an unstarted, forged or replayed sign-in gets.
fn callback(integrations: &crate::integrations::Integrations, target: &str) -> String {
    match http(
        integrations,
        "GET",
        target,
        b"",
        crate::Sidebar::Open,
        crate::navigation::SidebarDms::empty,
    ) {
        Some(Response::Built(bytes)) => String::from_utf8(bytes).unwrap(),
        _ => panic!("the callback route answers with a built page"),
    }
}

#[test]
fn the_callback_route_completes_nothing_it_did_not_start() {
    let integrations = crate::integrations::Integrations::new();
    let connection = integrations.google();
    // Nothing started.
    let page = callback(&integrations, "/google/callback?state=anything&code=c");
    assert!(page.starts_with("HTTP/1.1 400"), "{page}");
    assert!(page.contains("not started here or was already used"));
    // Started, but the callback is forged or has no state.
    let url = connection.begin(
        ClientId::try_from(CLIENT).unwrap(),
        RedirectUri::try_from(REDIRECT).unwrap(),
        &Entropy([7; 64]),
        UnixSeconds(crate::config::unix_seconds()),
    );
    for target in ["/google/callback?state=forged&code=c", "/google/callback?code=c"] {
        let page = callback(&integrations, target);
        assert!(page.starts_with("HTTP/1.1 400"), "{target}: {page}");
        assert!(page.contains("not started here or was already used"), "{target}");
    }
    // The real state completes the sign-in once; here the code exchange
    // cannot store a token (no vault), and a replay finds nothing.
    let state = state_of(&url);
    let replay = format!("/google/callback?state={state}&error=access_denied");
    assert!(callback(&integrations, &replay).contains("Google access was not granted"));
    assert!(callback(&integrations, &replay).contains("not started here or was already used"));
}

/// Answers the token endpoint from a script, recording what it was sent.
struct Google {
    answer: Result<HttpResponse, TransportError>,
    sent: RefCell<usize>,
}
impl Transport for Google {
    fn send(&self, request: &HttpRequest, bearer: Option<&AccessToken>) -> Result<HttpResponse, TransportError> {
        assert!(bearer.is_none());
        assert_eq!(request.url, "https://oauth2.googleapis.com/token");
        *self.sent.borrow_mut() += 1;
        self.answer.clone()
    }
}
/// The vault as the sign-in sees it.
#[derive(Default)]
struct Scripted {
    stored: RefCell<Option<String>>,
    fail_read: bool,
    fail_write: bool,
}
impl Credentials for Scripted {
    fn refresh_token(&self) -> Result<RefreshToken, TokenError> {
        Err(TokenError::NotConnected)
    }
    fn client_secret(&self) -> Result<Option<ClientSecret>, TokenError> {
        if self.fail_read {
            Err(TokenError::Unavailable)
        } else {
            Ok(None)
        }
    }
    fn replace_refresh_token(&self, token: &RefreshToken) -> Result<(), TokenError> {
        if self.fail_write {
            return Err(TokenError::Unavailable);
        }
        *self.stored.borrow_mut() = Some(token.expose().to_owned());
        Ok(())
    }
}

#[test]
fn token_exchange_and_vault_failures_name_the_stage_without_echoing_tokens() {
    for (response, fail_read, fail_write, expected) in [
        (
            HttpResponse {
                status: 400,
                body: br#"{"error":"invalid_client","error_description":"CANARY-private-detail"}"#.to_vec(),
            },
            false,
            false,
            Failure::Token(TokenError::Unavailable),
        ),
        (ok_token(), true, false, Failure::VaultRead),
        (ok_token(), false, true, Failure::VaultWrite),
    ] {
        let connection = Connection::default();
        let state = started(&connection);
        let google = Google {
            answer: Ok(response),
            sent: RefCell::new(0),
        };
        let vault = Scripted {
            fail_read,
            fail_write,
            ..Default::default()
        };
        let failure = connection
            .complete(&format!("{CALLBACK}?state={state}&code=c"), NOW, &google, &vault)
            .unwrap_err();
        assert_eq!(failure, expected);
        let shown = failure.to_string();
        assert!(!shown.contains(REFRESH) && !shown.contains("CANARY-private-detail"));
        assert_eq!(
            shown.contains("could not save"),
            matches!(expected, Failure::VaultWrite)
        );
        assert_eq!(*google.sent.borrow(), usize::from(!fail_read));
        assert!(!connection.connected());
    }
}

#[test]
fn the_page_requires_both_client_fields_and_shows_the_exact_callback() {
    let mut view = crate::pages::GoogleView {
        client_id: Some(CLIENT.into()),
        connected: Some(false),
        client_secret: false,
        callback: REDIRECT.into(),
        standing: crate::node_secrets::Standing::PerUse,
        note: "",
    };
    let missing = crate::pages::google(&view);
    assert!(missing.contains("Client secret needed") && missing.contains(REDIRECT));
    assert!(!missing.contains("action='/google/connect'"));
    view.client_secret = true;
    assert!(crate::pages::google(&view).contains("action='/google/connect'"));
}
fn started(connection: &Connection) -> String {
    let url = connection.begin(
        ClientId::try_from(CLIENT).unwrap(),
        RedirectUri::try_from(REDIRECT).unwrap(),
        &Entropy([3; 64]),
        NOW,
    );
    state_of(&url)
}

#[test]
fn disconnect_during_code_exchange_cannot_restore_the_sign_in() {
    struct DisconnectDuringExchange<'a>(&'a Connection);
    impl Transport for DisconnectDuringExchange<'_> {
        fn send(&self, _: &HttpRequest, _: Option<&AccessToken>) -> Result<HttpResponse, TransportError> {
            self.0.disconnect_from(|| Ok(())).unwrap();
            Ok(ok_token())
        }
    }
    let connection = Connection::default();
    let state = started(&connection);
    let vault = Scripted::default();
    assert_eq!(
        connection.complete(
            &format!("{CALLBACK}?state={state}&code=c"),
            NOW,
            &DisconnectDuringExchange(&connection),
            &vault
        ),
        Err(Failure::Callback(CallbackError::NoSignIn))
    );
    assert!(vault.stored.borrow().is_none());
    assert!(!connection.connected());
}
fn ok_token() -> HttpResponse {
    HttpResponse {
        status: 200,
        body: serde_json::json!({
            "access_token": "ya29.CANARY", "expires_in": 3599, "refresh_token": REFRESH,
            "scope": "https://www.googleapis.com/auth/documents https://www.googleapis.com/auth/spreadsheets"
        })
        .to_string()
        .into_bytes(),
    }
}

#[test]
fn a_started_sign_in_stores_the_refresh_token_in_the_vault_once() {
    let connection = Connection::default();
    let state = started(&connection);
    let (google, vault) = (
        Google {
            answer: Ok(ok_token()),
            sent: RefCell::new(0),
        },
        Scripted::default(),
    );
    let target = format!("{CALLBACK}?state={state}&code=4/abc");
    assert_eq!(
        connection.complete(&target, NOW, &google, &vault),
        Ok(vec![Scope::Documents, Scope::Spreadsheets])
    );
    assert_eq!(vault.stored.borrow().as_deref(), Some(REFRESH));
    // A replay reaches neither Google nor the vault.
    *vault.stored.borrow_mut() = None;
    assert_eq!(
        connection.complete(&target, NOW, &google, &vault),
        Err(Failure::Callback(CallbackError::NoSignIn))
    );
    assert_eq!((*google.sent.borrow(), vault.stored.borrow().is_none()), (1, true));
}

#[test]
fn refused_callbacks_never_reach_google_or_the_vault() {
    let connection = Connection::default();
    let state = started(&connection);
    let (google, vault) = (
        Google {
            answer: Ok(ok_token()),
            sent: RefCell::new(0),
        },
        Scripted::default(),
    );
    for (target, expected) in [
        (format!("{CALLBACK}?code=c"), CallbackError::MissingState),
        (format!("{CALLBACK}?state=forged&code=c"), CallbackError::NoSignIn),
    ] {
        assert_eq!(
            connection.complete(&target, NOW, &google, &vault),
            Err(Failure::Callback(expected))
        );
    }
    // Late: the sign-in is used up even so.
    let late = format!("{CALLBACK}?state={state}&code=c");
    assert_eq!(
        connection.complete(&late, UnixSeconds(NOW.0 + 601), &google, &vault),
        Err(Failure::Callback(CallbackError::Expired))
    );
    assert_eq!((*google.sent.borrow(), vault.stored.borrow().is_none()), (0, true));
    // Failures name nothing from the request.
    let shown = [
        Failure::Callback(CallbackError::NoSignIn),
        Failure::Token(TokenError::Unavailable),
        Failure::Unreachable,
    ]
    .map(|f| f.to_string())
    .join(" ");
    assert!(!shown.contains("forged") && !shown.contains(REFRESH));
}

#[test]
fn no_agent_tool_can_start_or_finish_a_sign_in() {
    let names = crate::tool_registry::worker_definitions(true)
        .into_iter()
        .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
        .collect::<Vec<_>>();
    assert!(
        names
            .iter()
            .all(|name| !name.contains("sign_in") && !name.contains("connect")),
        "{names:?}"
    );
    // The only Google tools read and edit documents.
    let google = names.iter().filter(|name| name.contains("google")).collect::<Vec<_>>();
    assert_eq!(google, ["control_google_doc", "control_google_sheet"]);
}

#[test]
fn the_refresh_token_is_written_only_by_the_sign_in() {
    let root = scratch("cli");
    let args = ["add".to_owned(), REFRESH_TOKEN.to_owned()];
    let refused = crate::secrets_cli::run(
        &args,
        paths(&root),
        None,
        &mut REFRESH.as_bytes(),
        false,
        &mut Vec::new(),
    )
    .unwrap_err()
    .to_string();
    assert!(refused.contains("cannot be added by hand"), "{refused}");
    assert!(!refused.contains(REFRESH));
    let _ = std::fs::remove_dir_all(root);
}

fn scratch(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("control-google-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}
fn paths(root: &std::path::Path) -> control_secrets::Paths {
    control_secrets::Paths {
        vault: root.join("vault"),
        key: root.join("vault.key"),
        anchor: root.join("vault.anchor"),
    }
}
fn secret(value: &str) -> control_secrets::Secret {
    control_secrets::Secret::read_from(value.as_bytes()).unwrap()
}

/// A rotation that loses a race keeps the other writer's newer token.
#[test]
fn a_rotation_never_overwrites_a_newer_refresh_token() {
    let root = scratch("rotate");
    let mut rng = control_secrets::system_rng();
    let store = control_secrets::Store::init(paths(&root), &root.join("recovery.key"), None, &mut rng).unwrap();
    let name = control_secrets::SecretName::try_from(REFRESH_TOKEN).unwrap();
    let now = control_secrets::UnixSeconds(1);
    let put = |value: &str, expect| {
        store
            .put(
                name.clone(),
                Tier::Standard,
                &secret(value),
                expect,
                now,
                &mut control_secrets::system_rng(),
            )
            .unwrap()
    };
    put("1//first", control_secrets::Expect::Absent);
    let secrets = NodeSecrets::at(Some(paths(&root)), Duration::from_secs(900));
    let vault = Vault::new(&secrets, UnixSeconds(1));
    assert_eq!(vault.connected(), Some(true));
    assert_eq!(vault.refresh_token().unwrap().expose(), "1//first");
    // Another writer rotates first.
    put("1//theirs", control_secrets::Expect::Any);
    let stored = || {
        let session = store.unlock_standard(None, now, Duration::ZERO).unwrap();
        store
            .with_secret(&name, Unlock::Standard(&session), now, |s| {
                String::from_utf8(s.expose().to_vec()).unwrap()
            })
            .unwrap()
            .0
    };
    vault
        .replace_refresh_token(&RefreshToken::new("1//mine".into()))
        .unwrap();
    assert_eq!(stored(), "1//theirs", "the newer token is kept");
    // Having re-read, the next rotation writes over the current token.
    vault
        .replace_refresh_token(&RefreshToken::new("1//next".into()))
        .unwrap();
    assert_eq!(stored(), "1//next");
    // A sign-in (nothing read first) replaces whatever is there.
    Vault::new(&secrets, UnixSeconds(1))
        .replace_refresh_token(&RefreshToken::new("1//signed-in".into()))
        .unwrap();
    assert_eq!(stored(), "1//signed-in");
    let _ = std::fs::remove_dir_all(root);
}
