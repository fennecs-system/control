use super::*;
use crate::TransportError;
use std::cell::RefCell;

const NOW: UnixSeconds = UnixSeconds(1_800_000_000);
const CLIENT: &str = "123456789012-abcdefghijklmnop.apps.googleusercontent.com";
const REDIRECT: &str = "http://127.0.0.1:8080/google/callback";
const REFRESH: &str = "1//CANARY-refresh-token-91c2";
const ROTATED: &str = "1//CANARY-rotated-refresh-5d0a";
const SECRET: &str = "GOCSPX-CANARY-client-secret-77ab";
const ACCESS: &str = "ya29.CANARY-access-token-3e1f";
const CODE: &str = "4/0CANARY-auth-code-b8d2";

fn entropy(seed: u8) -> Entropy {
    let mut bytes = [0u8; 64];
    bytes
        .iter_mut()
        .zip(0u8..)
        .for_each(|(b, i)| *b = i.wrapping_mul(7).wrapping_add(seed));
    Entropy(bytes)
}
fn started(seed: u8) -> SignIn<Started> {
    SignIn::start(
        ClientId::try_from(CLIENT).unwrap(),
        RedirectUri::try_from(REDIRECT).unwrap(),
        &entropy(seed),
        NOW,
    )
}
/// The `state` Google echoes back, read from the authorization URL.
fn state_of(sign_in: &SignIn<Started>) -> String {
    query(&sign_in.authorization_url())["state"].clone()
}
fn query(url: &str) -> std::collections::HashMap<String, String> {
    url::Url::parse(url).unwrap().query_pairs().into_owned().collect()
}
fn callback(path: &str, pairs: &[(&str, &str)]) -> Callback {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    pairs.iter().for_each(|(k, v)| {
        query.append_pair(k, v);
    });
    Callback::parse(&format!("{path}?{}", query.finish()))
}
fn token_response(status: u16, body: serde_json::Value) -> HttpResponse {
    HttpResponse {
        status,
        body: body.to_string().into_bytes(),
    }
}
fn form(request: &HttpRequest) -> &Form {
    match &request.body {
        Some(Body::Form(form)) => form,
        other => panic!("a form body, not {other:?}"),
    }
}
fn fields(request: &HttpRequest) -> std::collections::HashMap<String, String> {
    url::form_urlencoded::parse(form(request).encode().as_bytes())
        .into_owned()
        .collect()
}

#[test]
fn settings_are_checked_once() {
    assert!(ClientId::try_from(CLIENT).is_ok());
    for bad in [
        "",
        "123.apps.googleusercontent.com.evil",
        "abc",
        "a b.apps.googleusercontent.com",
    ] {
        assert!(ClientId::try_from(bad).is_err(), "{bad}");
    }
    for good in [REDIRECT, "http://[::1]:9000/google/callback"] {
        assert!(RedirectUri::try_from(good).is_ok(), "{good}");
    }
    for bad in [
        "https://127.0.0.1:8080/google/callback",
        "http://localhost:8080/google/callback",
        "http://100.101.102.103:8080/google/callback",
        "http://desktop.tailnet.ts.net:8080/google/callback",
        "http://127.0.0.1/google/callback",
        "http://127.0.0.1:8080/",
        "http://127.0.0.1:8080/google/callback?next=/",
        "http://user@127.0.0.1:8080/google/callback",
    ] {
        assert!(RedirectUri::try_from(bad).is_err(), "{bad}");
    }
}

#[test]
fn the_authorization_url_carries_pkce_state_and_only_docs_and_sheets() {
    let sign_in = started(1);
    let url = sign_in.authorization_url();
    assert!(url.starts_with("https://accounts.google.com/o/oauth2/v2/auth?"));
    let q = query(&url);
    let verifier = URL_SAFE_NO_PAD.encode(&entropy(1).0[..32]);
    assert_eq!(verifier.len(), 43);
    let challenge = URL_SAFE_NO_PAD.encode(ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()));
    assert_eq!(q["client_id"], CLIENT);
    assert_eq!(q["redirect_uri"], REDIRECT);
    assert_eq!(q["response_type"], "code");
    assert_eq!(
        q["scope"],
        "https://www.googleapis.com/auth/documents https://www.googleapis.com/auth/spreadsheets"
    );
    assert!(!q["scope"].contains("drive"));
    assert_eq!(q["code_challenge"], challenge);
    assert_eq!(q["code_challenge_method"], "S256");
    assert_eq!(q["state"], URL_SAFE_NO_PAD.encode(&entropy(1).0[32..]));
    assert_eq!(
        (q["access_type"].as_str(), q["prompt"].as_str()),
        ("offline", "consent")
    );
    // The verifier itself never leaves Control before the exchange.
    assert!(!url.contains(&verifier));
    assert_ne!(state_of(&started(2)), q["state"]);
}

#[test]
fn only_the_started_sign_in_completes_and_only_once() {
    let sign_in = started(1);
    let state = state_of(&sign_in);
    let mut pending = Pending::default();

    // No sign-in started: nothing to complete.
    let good = callback("/google/callback", &[("state", &state), ("code", CODE)]);
    assert_eq!(pending.complete(&good, NOW).err(), Some(CallbackError::NoSignIn));

    pending.begin(sign_in, NOW);
    let forged = callback("/google/callback", &[("state", "forged"), ("code", CODE)]);
    assert_eq!(pending.complete(&forged, NOW).err(), Some(CallbackError::NoSignIn));
    let stateless = callback("/google/callback", &[("code", CODE)]);
    assert_eq!(
        pending.complete(&stateless, NOW).err(),
        Some(CallbackError::MissingState)
    );

    let received = pending.complete(&good, NOW).expect("the started sign-in completes");
    assert!(pending.is_empty());
    // A replayed callback finds nothing.
    assert_eq!(pending.complete(&good, NOW).err(), Some(CallbackError::NoSignIn));

    let exchange = received.exchange_request(Some(&ClientSecret::new(SECRET.into())));
    assert_eq!(
        (exchange.method, exchange.url.as_str()),
        (Method::Post, "https://oauth2.googleapis.com/token")
    );
    let sent = fields(&exchange);
    assert_eq!(sent["client_id"], CLIENT);
    assert_eq!(sent["client_secret"], SECRET);
    assert_eq!(sent["code"], CODE);
    assert_eq!(sent["code_verifier"], URL_SAFE_NO_PAD.encode(&entropy(1).0[..32]));
    assert_eq!(sent["grant_type"], "authorization_code");
    assert_eq!(sent["redirect_uri"], REDIRECT);
    // Desktop clients are public: the secret is optional.
    assert!(!fields(&received.exchange_request(None)).contains_key("client_secret"));
}

#[test]
fn a_matching_state_is_still_refused_on_the_wrong_path_late_or_declined() {
    type Case<'a> = (&'a str, &'a [(&'a str, &'a str)], UnixSeconds, CallbackError);
    let cases: [Case<'_>; 4] = [
        ("/elsewhere", &[("code", CODE)], NOW, CallbackError::WrongPath),
        (
            "/google/callback",
            &[("code", CODE)],
            UnixSeconds(NOW.0 + 601),
            CallbackError::Expired,
        ),
        (
            "/google/callback",
            &[("error", "access_denied")],
            NOW,
            CallbackError::Declined,
        ),
        ("/google/callback", &[], NOW, CallbackError::MissingCode),
    ];
    for (path, extra, at, expected) in cases {
        let sign_in = started(3);
        let state = state_of(&sign_in);
        let mut pending = Pending::default();
        pending.begin(sign_in, NOW);
        let pairs = [&[("state", state.as_str())][..], extra].concat();
        assert_eq!(
            pending.complete(&callback(path, &pairs), at).err(),
            Some(expected),
            "{path}"
        );
        // The attempt used the sign-in up: a corrected retry finds nothing.
        let retry = callback("/google/callback", &[("state", &state), ("code", CODE)]);
        assert_eq!(pending.complete(&retry, NOW).err(), Some(CallbackError::NoSignIn));
    }
}

#[test]
fn open_sign_ins_are_bounded_and_expire() {
    let mut pending = Pending::default();
    let states = (10..15u8)
        .map(|seed| {
            let sign_in = started(seed);
            let state = state_of(&sign_in);
            pending.begin(sign_in, NOW);
            state
        })
        .collect::<Vec<_>>();
    let by_state = |state: &str| callback("/google/callback", &[("state", state), ("code", CODE)]);
    // Five begun, four kept: the oldest went.
    assert_eq!(
        pending.complete(&by_state(&states[0]), NOW).err(),
        Some(CallbackError::NoSignIn)
    );
    assert!(pending.complete(&by_state(&states[4]), NOW).is_ok());
    // A later sign-in clears the expired ones.
    pending.begin(started(20), UnixSeconds(NOW.0 + 601));
    assert_eq!(
        pending.complete(&by_state(&states[1]), UnixSeconds(NOW.0 + 601)).err(),
        Some(CallbackError::NoSignIn)
    );
}

#[test]
fn the_exchange_yields_the_refresh_token_and_granted_scopes() {
    let received = || {
        let sign_in = started(4);
        let state = state_of(&sign_in);
        let mut pending = Pending::default();
        pending.begin(sign_in, NOW);
        pending
            .complete(&callback("/google/callback", &[("state", &state), ("code", CODE)]), NOW)
            .unwrap()
    };
    let signed_in = received()
        .finish(
            &token_response(
                200,
                serde_json::json!({
                    "access_token": ACCESS, "expires_in": 3599, "refresh_token": REFRESH,
                    "scope": "https://www.googleapis.com/auth/documents", "token_type": "Bearer"
                }),
            ),
            NOW,
        )
        .unwrap();
    assert_eq!(signed_in.refresh.expose(), REFRESH);
    // The operator unticked Sheets.
    assert_eq!(signed_in.scopes, [Scope::Documents]);
    assert_eq!(signed_in.access.usable(NOW).unwrap().expose(), ACCESS);
    assert!(signed_in.access.usable(UnixSeconds(NOW.0 + 3599 - 300)).is_none());

    let without_refresh = serde_json::json!({"access_token": ACCESS, "expires_in": 3599});
    assert_eq!(
        received().finish(&token_response(200, without_refresh), NOW).err(),
        Some(TokenError::Unavailable)
    );
    let revoked = serde_json::json!({"error": "invalid_grant", "error_description": "Bad Request"});
    assert_eq!(
        received().finish(&token_response(400, revoked), NOW).err(),
        Some(TokenError::Revoked)
    );
}

/// The vault as the refresh path sees it.
struct Vault {
    refresh: RefCell<String>,
    replaced: RefCell<usize>,
    fail_replace: bool,
}
impl Vault {
    fn new() -> Self {
        Self {
            refresh: RefCell::new(REFRESH.into()),
            replaced: RefCell::new(0),
            fail_replace: false,
        }
    }
}
impl Credentials for Vault {
    fn refresh_token(&self) -> Result<RefreshToken, TokenError> {
        Ok(RefreshToken::new(self.refresh.borrow().clone()))
    }
    fn client_secret(&self) -> Result<Option<ClientSecret>, TokenError> {
        Ok(Some(ClientSecret::new(SECRET.into())))
    }
    fn replace_refresh_token(&self, token: &RefreshToken) -> Result<(), TokenError> {
        if self.fail_replace {
            return Err(TokenError::Unavailable);
        }
        *self.refresh.borrow_mut() = token.expose().to_owned();
        *self.replaced.borrow_mut() += 1;
        Ok(())
    }
}

/// Answers token requests from a script, recording each.
struct Google {
    answers: RefCell<Vec<HttpResponse>>,
    sent: RefCell<Vec<HttpRequest>>,
}
impl Google {
    fn answering(answers: Vec<HttpResponse>) -> Self {
        Self {
            answers: RefCell::new(answers),
            sent: RefCell::default(),
        }
    }
}
impl Transport for Google {
    fn send(&self, request: &HttpRequest, bearer: Option<&AccessToken>) -> Result<HttpResponse, TransportError> {
        assert!(bearer.is_none(), "the token endpoint takes no bearer");
        self.sent.borrow_mut().push(request.clone());
        let mut answers = self.answers.borrow_mut();
        (!answers.is_empty())
            .then(|| answers.remove(0))
            .ok_or(TransportError::Unreachable)
    }
}
fn refreshed(refresh: Option<&str>) -> HttpResponse {
    let mut body = serde_json::json!({"access_token": ACCESS, "expires_in": 3600});
    if let Some(refresh) = refresh {
        body["refresh_token"] = refresh.into();
    }
    token_response(200, body)
}

#[test]
fn access_tokens_are_cached_refreshed_and_rotated() {
    let client = ClientId::try_from(CLIENT).unwrap();
    let vault = Vault::new();
    let google = Google::answering(vec![
        refreshed(None),
        refreshed(Some(ROTATED)),
        refreshed(Some(ROTATED)),
    ]);
    let mut cache = None;

    let token = access_token(&mut cache, &client, &vault, &google, NOW).unwrap();
    assert_eq!(token.expose(), ACCESS);
    let sent = fields(&google.sent.borrow()[0]);
    assert_eq!(
        (
            sent["grant_type"].as_str(),
            sent["refresh_token"].as_str(),
            sent["client_secret"].as_str()
        ),
        ("refresh_token", REFRESH, SECRET)
    );
    // Still fresh: no request.
    access_token(&mut cache, &client, &vault, &google, UnixSeconds(NOW.0 + 3000)).unwrap();
    assert_eq!(google.sent.borrow().len(), 1);
    // Within five minutes of expiry: refreshed, and Google rotated the grant.
    access_token(&mut cache, &client, &vault, &google, UnixSeconds(NOW.0 + 3301)).unwrap();
    assert_eq!(google.sent.borrow().len(), 2);
    assert_eq!(
        (vault.refresh.borrow().as_str(), *vault.replaced.borrow()),
        (ROTATED, 1)
    );
    // The next refresh uses the rotated grant; the same one again is not rewritten.
    access_token(&mut cache, &client, &vault, &google, UnixSeconds(NOW.0 + 7000)).unwrap();
    assert_eq!(fields(&google.sent.borrow()[2])["refresh_token"], ROTATED);
    assert_eq!(*vault.replaced.borrow(), 1);
}

#[test]
fn a_refresh_that_fails_leaves_nothing_usable() {
    let client = ClientId::try_from(CLIENT).unwrap();
    let revoked = token_response(400, serde_json::json!({"error": "invalid_grant"}));
    let mut cache = None;
    assert_eq!(
        access_token(
            &mut cache,
            &client,
            &Vault::new(),
            &Google::answering(vec![revoked]),
            NOW
        )
        .err(),
        Some(TokenError::Revoked)
    );
    assert_eq!(
        access_token(&mut cache, &client, &Vault::new(), &Google::answering(vec![]), NOW).err(),
        Some(TokenError::Unavailable)
    );
    // A rotated grant that cannot be stored is not silently dropped.
    let vault = Vault {
        fail_replace: true,
        ..Vault::new()
    };
    let google = Google::answering(vec![refreshed(Some(ROTATED))]);
    assert_eq!(
        access_token(&mut cache, &client, &vault, &google, NOW).err(),
        Some(TokenError::Unavailable)
    );
    assert!(cache.is_none());
}

#[test]
fn secrets_never_appear_in_debug_or_errors() {
    let sign_in = started(5);
    let state = state_of(&sign_in);
    let mut pending = Pending::default();
    pending.begin(sign_in, NOW);
    let received = pending
        .complete(&callback("/google/callback", &[("state", &state), ("code", CODE)]), NOW)
        .unwrap();
    let exchange = received.exchange_request(Some(&ClientSecret::new(SECRET.into())));
    let refresh = refresh_request(
        &ClientId::try_from(CLIENT).unwrap(),
        Some(&ClientSecret::new(SECRET.into())),
        &RefreshToken::new(REFRESH.into()),
    );
    let verifier = URL_SAFE_NO_PAD.encode(&entropy(5).0[..32]);
    let shown = [
        format!("{exchange:?}"),
        format!("{refresh:?}"),
        CallbackError::ALL.map(|e| format!("{e} {e:?}")).join(" "),
        [
            TokenError::NotConnected,
            TokenError::Unavailable,
            TokenError::Locked,
            TokenError::Revoked,
        ]
        .map(|e| format!("{e:?} {}", crate::Error::Token(e)))
        .join(" "),
    ]
    .join("\n");
    for canary in [SECRET, REFRESH, CODE, ACCESS, verifier.as_str()] {
        assert!(!shown.contains(canary), "{canary} in {shown}");
    }
    assert!(shown.contains("<redacted>"));
}

impl CallbackError {
    const ALL: [Self; 7] = [
        Self::MissingState,
        Self::NoSignIn,
        Self::WrongPath,
        Self::Expired,
        Self::Declined,
        Self::Failed,
        Self::MissingCode,
    ];
}
