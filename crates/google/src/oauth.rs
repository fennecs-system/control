//! "Sign in with Google" for the operator's own account: the installed-app
//! (Desktop client) authorization-code flow with PKCE and `state` on a
//! loopback redirect, as a typestate:
//! `SignIn<Started>` → `SignIn<CodeReceived>` → [`SignedIn`]. Every step is
//! a value or a request as data; the host sends requests, supplies the time
//! and randomness, and stores the refresh token in the secrets vault.
use crate::{AccessToken, Body, Field, Form, HttpRequest, HttpResponse, Method, TokenError, Transport, UnixSeconds};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use std::fmt;
use zeroize::Zeroizing;

const AUTHORIZE: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN: &str = "https://oauth2.googleapis.com/token";
/// How long the operator has to finish signing in.
const SIGN_IN_SECONDS: u64 = 10 * 60;
/// An access token is renewed this long before Google says it expires.
const RENEW_SECONDS: u64 = 5 * 60;
/// Sign-ins the operator may have open at once.
const PENDING: usize = 4;

/// The only scopes Control asks for. No Drive scope exists here, so no
/// token Control holds can list or search the Drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Documents,
    Spreadsheets,
}
impl Scope {
    pub const ALL: [Self; 2] = [Self::Documents, Self::Spreadsheets];
    pub const fn url(self) -> &'static str {
        match self {
            Self::Documents => "https://www.googleapis.com/auth/documents",
            Self::Spreadsheets => "https://www.googleapis.com/auth/spreadsheets",
        }
    }
    fn granted(scopes: &str) -> Vec<Self> {
        Self::ALL
            .into_iter()
            .filter(|scope| scopes.split_whitespace().any(|s| s == scope.url()))
            .collect()
    }
}

/// Why a value is refused when it is set up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadSetting(pub &'static str);
impl fmt::Display for BadSetting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for BadSetting {}

/// The operator's own OAuth client id (`….apps.googleusercontent.com`).
/// Not a secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientId(String);
impl ClientId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl TryFrom<&str> for ClientId {
    type Error = BadSetting;
    fn try_from(text: &str) -> Result<Self, BadSetting> {
        let text = text.trim();
        text.strip_suffix(".apps.googleusercontent.com")
            .filter(|id| (1..=200).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
            .map(|_| Self(text.to_owned()))
            .ok_or(BadSetting(
                "Expected an OAuth client id ending in .apps.googleusercontent.com",
            ))
    }
}

macro_rules! secret_strings {
    ($($(#[$doc:meta])* $name:ident;)*) => {$(
        $(#[$doc])*
        /// Cannot be printed or cloned; wiped on drop.
        pub struct $name(Zeroizing<String>);
        impl $name {
            pub fn new(value: String) -> Self {
                Self(Zeroizing::new(value))
            }
            /// For the vault adapter and the transport only.
            pub fn expose(&self) -> &str {
                &self.0
            }
        }
    )*};
}
secret_strings! {
    /// The Desktop client's secret. Google treats installed apps as public
    /// clients, so it is optional, but it is kept in the vault all the same.
    ///
    /// ```compile_fail
    /// let secret = control_google::ClientSecret::new(String::new());
    /// let _ = format!("{secret:?}");
    /// ```
    ClientSecret;
    /// The long-lived grant. Lives only in the secrets vault and memory.
    ///
    /// ```compile_fail
    /// let token = control_google::RefreshToken::new(String::new());
    /// let _ = token.clone();
    /// ```
    RefreshToken;
    /// A one-time authorization code from the callback.
    AuthCode;
    /// The PKCE code verifier.
    Verifier;
    /// The `state` value binding a callback to the sign-in that asked for it.
    CsrfState;
}

/// Where Google sends the browser back: Control's own loopback listener.
/// Loopback only: Google allows plain HTTP redirects to loopback addresses,
/// and Control admits no other host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedirectUri {
    uri: String,
    path: String,
}
impl RedirectUri {
    pub fn as_str(&self) -> &str {
        &self.uri
    }
}
impl TryFrom<&str> for RedirectUri {
    type Error = BadSetting;
    fn try_from(text: &str) -> Result<Self, BadSetting> {
        let url = url::Url::parse(text).ok();
        url.filter(|url| {
            url.scheme() == "http"
                && matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))
                && url.port().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.path().len() > 1
        })
        .map(|url| Self {
            uri: url.as_str().to_owned(),
            path: url.path().to_owned(),
        })
        .ok_or(BadSetting(
            "Expected a loopback redirect such as http://127.0.0.1:8080/google/callback",
        ))
    }
}

/// Fresh randomness from the host: 32 bytes for the PKCE verifier and 32
/// for `state`.
pub struct Entropy(pub [u8; 64]);

/// A form field holding a copy of a secret value.
fn hidden(value: &str) -> Field {
    Field::Secret(Zeroizing::new(value.to_owned()))
}

fn encoded(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Equal without revealing where two values first differ.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |diff, (x, y)| diff | (x ^ y)) == 0
}

/// A sign-in in one of its steps.
pub struct SignIn<Step> {
    client: ClientId,
    redirect: RedirectUri,
    step: Step,
}
/// The operator was sent to Google; the callback has not come back.
pub struct Started {
    state: CsrfState,
    verifier: Verifier,
    expires: UnixSeconds,
}
/// Google came back with a code; it has not been exchanged.
pub struct CodeReceived {
    code: AuthCode,
    verifier: Verifier,
}

impl SignIn<Started> {
    /// A sign-in begun at `now`. The host calls this only from the
    /// operator's authenticated page.
    pub fn start(client: ClientId, redirect: RedirectUri, entropy: &Entropy, now: UnixSeconds) -> Self {
        let (verifier, state) = entropy.0.split_at(32);
        Self {
            client,
            redirect,
            step: Started {
                state: CsrfState::new(encoded(state)),
                verifier: Verifier::new(encoded(verifier)),
                expires: UnixSeconds(now.0 + SIGN_IN_SECONDS),
            },
        }
    }

    /// Where to send the operator's browser.
    pub fn authorization_url(&self) -> String {
        let challenge =
            encoded(ring::digest::digest(&ring::digest::SHA256, self.step.verifier.expose().as_bytes()).as_ref());
        let scopes = Scope::ALL.map(Scope::url).join(" ");
        let mut url = url::Url::parse(AUTHORIZE).expect("The authorization endpoint is a valid URL");
        url.query_pairs_mut().extend_pairs([
            ("client_id", self.client.0.as_str()),
            ("redirect_uri", self.redirect.as_str()),
            ("response_type", "code"),
            ("scope", scopes.as_str()),
            ("state", self.step.state.expose()),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            // A refresh token on every connect, including a reconnect.
            ("access_type", "offline"),
            ("prompt", "consent"),
        ]);
        url.into()
    }

    /// Takes the callback, once: the sign-in is consumed whatever happens.
    fn receive(self, callback: &Callback, now: UnixSeconds) -> Result<SignIn<CodeReceived>, CallbackError> {
        if callback.path != self.redirect.path {
            return Err(CallbackError::WrongPath);
        }
        if now.0 >= self.step.expires.0 {
            return Err(CallbackError::Expired);
        }
        if let Some(error) = &callback.error {
            return Err(if error == "access_denied" {
                CallbackError::Declined
            } else {
                CallbackError::Failed
            });
        }
        let code = callback.code.as_ref().ok_or(CallbackError::MissingCode)?;
        Ok(SignIn {
            client: self.client,
            redirect: self.redirect,
            step: CodeReceived {
                code: AuthCode::new(code.expose().to_owned()),
                verifier: self.step.verifier,
            },
        })
    }
}

impl SignIn<CodeReceived> {
    /// The code exchange (Google's token endpoint).
    pub fn exchange_request(&self, secret: Option<&ClientSecret>) -> HttpRequest {
        let fields = [
            Some(("client_id", Field::Plain(self.client.0.clone()))),
            secret.map(|value| ("client_secret", hidden(value.expose()))),
            Some(("code", hidden(self.step.code.expose()))),
            Some(("code_verifier", hidden(self.step.verifier.expose()))),
            Some(("grant_type", Field::Plain("authorization_code".into()))),
            Some(("redirect_uri", Field::Plain(self.redirect.uri.clone()))),
        ];
        token_request(fields.into_iter().flatten().collect())
    }

    /// The signed-in account, from the exchange's response.
    pub fn finish(self, response: &HttpResponse, now: UnixSeconds) -> Result<SignedIn, TokenError> {
        let granted = granted(response, now)?;
        Ok(SignedIn {
            refresh: granted.refresh.ok_or(TokenError::Unavailable)?,
            access: granted.access,
            scopes: granted.scopes,
        })
    }
}

/// The result of a completed sign-in. The host stores `refresh` with
/// [`Credentials::replace_refresh_token`] and drops the rest of the flow.
pub struct SignedIn {
    pub refresh: RefreshToken,
    pub access: AccessCache,
    /// What the operator granted: Google lets them untick a scope.
    pub scopes: Vec<Scope>,
}

/// The callback's query, parsed once.
pub struct Callback {
    path: String,
    state: Option<CsrfState>,
    code: Option<AuthCode>,
    error: Option<String>,
}
impl Callback {
    /// From the request target, e.g. `/google/callback?state=…&code=…`.
    pub fn parse(target: &str) -> Self {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let pairs = url::form_urlencoded::parse(query.as_bytes()).collect::<Vec<_>>();
        let value = |key: &str| {
            pairs
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone().into_owned())
        };
        Self {
            path: path.to_owned(),
            state: value("state").map(CsrfState::new),
            code: value("code").map(AuthCode::new),
            error: value("error"),
        }
    }
}

/// Why a callback completes nothing. Fixed text; nothing from the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallbackError {
    MissingState,
    /// No sign-in is waiting for this `state`: forged, replayed or expired away.
    NoSignIn,
    WrongPath,
    Expired,
    Declined,
    Failed,
    MissingCode,
}
impl fmt::Display for CallbackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::MissingState | Self::NoSignIn | Self::WrongPath => {
                "This Google sign-in was not started here or was already used. Start again from Accounts."
            }
            Self::Expired => "This Google sign-in took too long. Start again from Accounts.",
            Self::Declined => "Google access was not granted.",
            Self::Failed => "Google did not complete the sign-in. Start again from Accounts.",
            Self::MissingCode => "Google's answer had no authorization code. Start again from Accounts.",
        })
    }
}
impl std::error::Error for CallbackError {}

/// The sign-ins the operator has open, held in the server's memory only.
#[derive(Default)]
pub struct Pending(Vec<SignIn<Started>>);
impl Pending {
    /// Keeps `sign_in` until its callback; expired ones are dropped and the
    /// oldest goes when too many are open.
    pub fn begin(&mut self, sign_in: SignIn<Started>, now: UnixSeconds) {
        self.0.retain(|open| now.0 < open.step.expires.0);
        if self.0.len() >= PENDING {
            self.0.remove(0);
        }
        self.0.push(sign_in);
    }

    /// The sign-in this callback belongs to, removed so a callback works
    /// once. Only a `state` that a started sign-in holds completes anything.
    pub fn complete(&mut self, callback: &Callback, now: UnixSeconds) -> Result<SignIn<CodeReceived>, CallbackError> {
        let state = callback.state.as_ref().ok_or(CallbackError::MissingState)?;
        let index = self
            .0
            .iter()
            .position(|open| same(open.step.state.expose(), state.expose()))
            .ok_or(CallbackError::NoSignIn)?;
        self.0.remove(index).receive(callback, now)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// An access token and when to stop using it.
pub struct AccessCache {
    token: AccessToken,
    renew_at: UnixSeconds,
}
impl AccessCache {
    /// A copy of the token while it is still good at `now`.
    pub fn usable(&self, now: UnixSeconds) -> Option<AccessToken> {
        (now.0 < self.renew_at.0).then(|| AccessToken::new(self.token.expose().to_owned()))
    }
}

/// What the host's secrets vault holds for Google.
pub trait Credentials {
    fn refresh_token(&self) -> Result<RefreshToken, TokenError>;
    fn client_secret(&self) -> Result<Option<ClientSecret>, TokenError>;
    /// Stores `token` in place of the current one, atomically.
    fn replace_refresh_token(&self, token: &RefreshToken) -> Result<(), TokenError>;
}

/// The refresh request for `refresh`.
pub fn refresh_request(client: &ClientId, secret: Option<&ClientSecret>, refresh: &RefreshToken) -> HttpRequest {
    let fields = [
        Some(("client_id", Field::Plain(client.0.clone()))),
        secret.map(|value| ("client_secret", hidden(value.expose()))),
        Some(("grant_type", Field::Plain("refresh_token".into()))),
        Some(("refresh_token", hidden(refresh.expose()))),
    ];
    token_request(fields.into_iter().flatten().collect())
}

/// A usable access token: the cached one, or a refreshed one. A refresh
/// token Google rotates is stored before the new access token is used.
pub fn access_token(
    cache: &mut Option<AccessCache>,
    client: &ClientId,
    credentials: &impl Credentials,
    transport: &impl Transport,
    now: UnixSeconds,
) -> Result<AccessToken, TokenError> {
    if let Some(token) = cache.as_ref().and_then(|cached| cached.usable(now)) {
        return Ok(token);
    }
    let refresh = credentials.refresh_token()?;
    let request = refresh_request(client, credentials.client_secret()?.as_ref(), &refresh);
    let response = transport.send(&request, None).map_err(|_| TokenError::Unavailable)?;
    let granted = granted(&response, now)?;
    if let Some(rotated) = granted
        .refresh
        .filter(|rotated| !same(rotated.expose(), refresh.expose()))
    {
        credentials.replace_refresh_token(&rotated)?;
    }
    let token = granted.access.usable(now).ok_or(TokenError::Unavailable)?;
    *cache = Some(granted.access);
    Ok(token)
}

fn token_request(fields: Vec<(&'static str, Field)>) -> HttpRequest {
    HttpRequest {
        method: Method::Post,
        url: TOKEN.to_owned(),
        body: Some(Body::Form(Form(fields))),
    }
}

struct Granted {
    access: AccessCache,
    refresh: Option<RefreshToken>,
    scopes: Vec<Scope>,
}

/// A token endpoint response. `invalid_grant` means the sign-in is gone.
fn granted(response: &HttpResponse, now: UnixSeconds) -> Result<Granted, TokenError> {
    let body: serde_json::Value = serde_json::from_slice(&response.body).map_err(|_| TokenError::Unavailable)?;
    if !(200..=299).contains(&response.status) {
        return Err(if body["error"] == "invalid_grant" {
            TokenError::Revoked
        } else {
            TokenError::Unavailable
        });
    }
    let text = |key: &str| body[key].as_str().filter(|value| !value.is_empty());
    let access = text("access_token").ok_or(TokenError::Unavailable)?;
    let expires_in = body["expires_in"].as_u64().ok_or(TokenError::Unavailable)?;
    Ok(Granted {
        access: AccessCache {
            token: AccessToken::new(access.to_owned()),
            renew_at: UnixSeconds(now.0 + expires_in.saturating_sub(RENEW_SECONDS)),
        },
        refresh: text("refresh_token").map(|token| RefreshToken::new(token.to_owned())),
        scopes: Scope::granted(text("scope").unwrap_or("")),
    })
}

#[cfg(test)]
mod tests;
