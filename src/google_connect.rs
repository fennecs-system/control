//! The host edge of "Sign in with Google": the operator's Google page, the
//! start of a sign-in, and the loopback callback that finishes it. The flow
//! itself is `control_google::oauth`; this adds the network, the clock,
//! randomness, the client id file and the secrets vault. The refresh token
//! and the client secret live only in the vault.
use crate::server::routes::Response;
use control_google::{
    AccessCache, AccessToken, Body, Callback, CallbackError, ClientId, ClientSecret, Credentials, Entropy, HttpRequest,
    HttpResponse, Method, Pending, RedirectUri, RefreshToken, Scope, SignIn, TokenError, Transport, TransportError,
    UnixSeconds,
};
use std::{
    cell::Cell,
    io::{self, Read},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

/// The callback path. The one route the operator cookie does not gate: the
/// browser arrives from Google, so a `SameSite=Strict` cookie is not sent.
/// It completes only a sign-in the operator started, by its one-shot `state`.
pub(crate) const CALLBACK: &str = "/google/callback";
const PAGE: &str = "/google";
/// The refresh token's name in the vault. Only a completed sign-in writes it.
pub(crate) const REFRESH_TOKEN: &str = "google-refresh-token";
/// The Desktop client's secret, which the operator adds with `control secrets add`.
const CLIENT_SECRET: &str = "google-client-secret";
/// The largest token response read.
const RESPONSE_BYTES: usize = 64 * 1024;

/// This server's Google state, part of `Integrations`: open sign-ins, whether
/// a sign-in is stored, and the current access token. Memory only.
#[derive(Default)]
pub(crate) struct Connection {
    pending: Mutex<Pending>,
    connected: AtomicBool,
    access: Mutex<Option<AccessCache>>,
}

/// Why a callback connected nothing. Fixed text: the callback is reachable
/// without the operator cookie, so it reveals nothing else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Callback(CallbackError),
    Token(TokenError),
    Unreachable,
}
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Callback(error) => error.fmt(f),
            Self::Token(TokenError::Revoked) => f.write_str("Google refused the sign-in. Start again."),
            Self::Token(TokenError::NotConnected | TokenError::Unavailable) => {
                f.write_str("Google signed you in, but Control could not store it in the secrets vault.")
            }
            Self::Unreachable => f.write_str("Google could not be reached to finish the sign-in. Start again."),
        }
    }
}

impl Connection {
    /// Learns from the unlocked vault whether a sign-in is stored.
    pub(crate) fn detect(&self, vault: &Vault) {
        self.connected
            .store(vault.connected().unwrap_or(false), Ordering::Relaxed);
    }
    pub(crate) fn connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }
    /// An access token for a tool call: the cached one, or a refreshed one.
    /// A revoked sign-in stops the tools being listed.
    pub(crate) fn token(
        &self,
        transport: &impl Transport,
        vault: &impl Credentials,
        now: UnixSeconds,
    ) -> Result<AccessToken, TokenError> {
        let client = client_id().ok_or(TokenError::NotConnected)?;
        let mut cache = self.access.lock().unwrap_or_else(PoisonError::into_inner);
        let token = control_google::access_token(&mut cache, &client, vault, transport, now);
        if matches!(token, Err(TokenError::Revoked | TokenError::NotConnected)) {
            self.connected.store(false, Ordering::Relaxed);
        }
        token
    }
    /// Begins a sign-in and returns where to send the browser.
    pub(crate) fn begin(&self, client: ClientId, redirect: RedirectUri, entropy: &Entropy, now: UnixSeconds) -> String {
        let sign_in = SignIn::start(client, redirect, entropy, now);
        let url = sign_in.authorization_url();
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .begin(sign_in, now);
        url
    }

    /// Finishes the sign-in `target` (the callback's request target) belongs
    /// to: the code is exchanged and the refresh token stored in the vault.
    pub(crate) fn complete(
        &self,
        target: &str,
        now: UnixSeconds,
        transport: &impl Transport,
        vault: &impl Credentials,
    ) -> Result<Vec<Scope>, Failure> {
        let received = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .complete(&Callback::parse(target), now)
            .map_err(Failure::Callback)?;
        let secret = vault.client_secret().map_err(Failure::Token)?;
        let response = transport
            .send(&received.exchange_request(secret.as_ref()), None)
            .map_err(|_| Failure::Unreachable)?;
        let signed_in = received.finish(&response, now).map_err(Failure::Token)?;
        vault
            .replace_refresh_token(&signed_in.refresh)
            .map_err(Failure::Token)?;
        *self.access.lock().unwrap_or_else(PoisonError::into_inner) = Some(signed_in.access);
        self.connected.store(true, Ordering::Relaxed);
        Ok(signed_in.scopes)
    }
}

/// The node's secrets vault as the Google sign-in uses it: the store the
/// server unlocked once (`Integrations::unlock`), or none while locked. Each
/// value is opened, used and zeroized inside `Store::with_secret`.
pub(crate) struct Vault {
    store: Option<Arc<control_secrets::Store>>,
    /// The refresh token's generation when it was last read, so a rotation
    /// writes only over the token it replaces.
    read: Cell<Option<control_secrets::Generation>>,
}
impl Vault {
    /// Over the server's unlocked store; `None` reads and writes nothing.
    pub(crate) fn over(store: Option<Arc<control_secrets::Store>>) -> Self {
        Self {
            store,
            read: Cell::new(None),
        }
    }
    fn store(&self) -> Result<&control_secrets::Store, TokenError> {
        self.store.as_deref().ok_or(TokenError::Unavailable)
    }
    fn name(name: &str) -> Result<control_secrets::SecretName, TokenError> {
        control_secrets::SecretName::try_from(name).map_err(|_| TokenError::Unavailable)
    }
    /// `name`'s value and generation, or `None` when it is not stored.
    fn read(&self, name: &str) -> Result<Option<(String, control_secrets::Generation)>, TokenError> {
        match self
            .store()?
            .with_secret(&Self::name(name)?, |secret| String::from_utf8(secret.expose().to_vec()))
        {
            Ok((Ok(value), generation)) => Ok(Some((value, generation))),
            Ok((Err(_), _)) => Err(TokenError::Unavailable),
            Err(control_secrets::Error::Missing(_)) => Ok(None),
            Err(_) => Err(TokenError::Unavailable),
        }
    }
    /// Whether a sign-in is stored; reads the index only.
    pub(crate) fn connected(&self) -> Option<bool> {
        let names = self.store().ok()?.list().ok()?;
        Some(names.iter().any(|(name, _)| name.as_str() == REFRESH_TOKEN))
    }
}
impl Credentials for Vault {
    fn refresh_token(&self) -> Result<RefreshToken, TokenError> {
        let (token, generation) = self.read(REFRESH_TOKEN)?.ok_or(TokenError::NotConnected)?;
        self.read.set(Some(generation));
        Ok(RefreshToken::new(token))
    }
    fn client_secret(&self) -> Result<Option<ClientSecret>, TokenError> {
        Ok(self.read(CLIENT_SECRET)?.map(|(secret, _)| ClientSecret::new(secret)))
    }
    /// A sign-in replaces whatever is stored. A rotation writes only over the
    /// generation it read: if another writer rotated first, theirs is newer,
    /// so it is kept and re-read rather than overwritten.
    fn replace_refresh_token(&self, token: &RefreshToken) -> Result<(), TokenError> {
        let value =
            control_secrets::Secret::read_from(token.expose().as_bytes()).map_err(|_| TokenError::Unavailable)?;
        let expect = self
            .read
            .get()
            .map_or(control_secrets::Expect::Any, control_secrets::Expect::Current);
        match self.store()?.put(
            Self::name(REFRESH_TOKEN)?,
            &value,
            expect,
            control_secrets::UnixSeconds(crate::config::unix_seconds()),
            &mut control_secrets::system_rng(),
        ) {
            Ok(entry) => {
                self.read.set(Some(entry.generation));
                Ok(())
            }
            Err(control_secrets::Error::Conflict { .. }) => {
                self.read
                    .set(self.read(REFRESH_TOKEN)?.map(|(_, generation)| generation));
                Ok(())
            }
            Err(_) => Err(TokenError::Unavailable),
        }
    }
}

/// Google over HTTPS: fixed hosts in the requests, bounded responses, no redirects.
pub(crate) struct Https;
impl Transport for Https {
    fn send(&self, request: &HttpRequest, bearer: Option<&AccessToken>) -> Result<HttpResponse, TransportError> {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(15))
            .connect_timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| TransportError::Unreachable)?;
        let builder = match request.method {
            Method::Get => client.get(&request.url),
            Method::Post => client.post(&request.url),
            Method::Put => client.put(&request.url),
        };
        let builder = match &request.body {
            None => builder,
            Some(Body::Json(value)) => builder.json(value),
            Some(Body::Form(form)) => builder
                .header("Content-Type", "application/x-www-form-urlencoded")
                .body(form.encode().to_string()),
        };
        let builder = match bearer {
            Some(token) => builder.bearer_auth(token.expose()),
            None => builder,
        };
        let response = builder.send().map_err(|error| {
            if error.is_timeout() {
                TransportError::TimedOut
            } else {
                TransportError::Unreachable
            }
        })?;
        let status = response.status().as_u16();
        let mut body = Vec::new();
        response
            .take(RESPONSE_BYTES as u64 + 1)
            .read_to_end(&mut body)
            .map_err(|_| TransportError::Unreachable)?;
        Ok(HttpResponse { status, body })
    }
}

/// The operator's client id, in `google.json` in the node configuration.
#[derive(serde::Serialize, serde::Deserialize)]
struct Settings {
    client_id: String,
}
const SETTINGS: &str = "google.json";
fn client_id() -> Option<ClientId> {
    let path = crate::config::directory().ok()?.join(SETTINGS);
    let bytes = crate::config::read_regular(&path, 4096, false).ok()?;
    let settings: Settings = serde_json::from_slice(&bytes).ok()?;
    ClientId::try_from(settings.client_id.as_str()).ok()
}
fn save_client_id(client: &ClientId) -> io::Result<()> {
    let text = serde_json::to_vec(&Settings {
        client_id: client.as_str().to_owned(),
    })?;
    crate::config::write_private(SETTINGS, &text)
}

/// `/google`, `/google/client`, `/google/unlock`, `/google/connect` and the
/// callback. All but the callback sit behind the operator gate like every page.
pub(crate) fn http(
    integrations: &crate::integrations::Integrations,
    method: &str,
    target: &str,
    body: &[u8],
) -> Option<Response> {
    let connection = integrations.google();
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let reply = match (method, path) {
        ("GET", PAGE) => Reply::Page(crate::pages::google(&crate::pages::GoogleView {
            client_id: client_id().map(|c| c.as_str().to_owned()),
            connected: integrations
                .secrets()
                .and_then(|store| Vault::over(Some(store)).connected()),
            note: match query {
                "connected" => "Google is connected.",
                "saved" => "Client id saved.",
                "unlocked" => "The secrets vault is unlocked.",
                _ => "",
            },
        })),
        ("POST", "/google/client") => {
            let fields = crate::fields(&String::from_utf8_lossy(body));
            match ClientId::try_from(fields.get("client_id").map_or("", String::as_str)) {
                Ok(client) => match save_client_id(&client) {
                    Ok(()) => Reply::Redirect(format!("{PAGE}?saved")),
                    Err(_) => Reply::Error("Could not save the client id.".into()),
                },
                Err(error) => Reply::Error(error.to_string()),
            }
        }
        // The operator's retry after the start-up unlock was refused or timed out.
        ("POST", "/google/unlock") => {
            if integrations.unlock(crate::secrets_cli::node_store) {
                Reply::Redirect(format!("{PAGE}?unlocked"))
            } else {
                Reply::Error(LOCKED.into())
            }
        }
        // Connecting is an operator action too, so it may unlock first.
        ("POST", "/google/connect") if !integrations.unlock(crate::secrets_cli::node_store) => {
            Reply::Error(LOCKED.into())
        }
        ("POST", "/google/connect") => match start() {
            Ok(entropy) => match (
                client_id(),
                RedirectUri::try_from(format!("{}{CALLBACK}", crate::config::server_url()).as_str()),
            ) {
                (Some(client), Ok(redirect)) => Reply::Redirect(connection.begin(
                    client,
                    redirect,
                    &entropy,
                    UnixSeconds(crate::config::unix_seconds()),
                )),
                (None, _) => Reply::Error("Save your Google client id first.".into()),
                (_, Err(_)) => Reply::Error("Sign in from Control's loopback address, http://127.0.0.1:PORT.".into()),
            },
            Err(_) => Reply::Error("Could not start the sign-in.".into()),
        },
        // Never unlocks: the callback is reachable without the operator cookie.
        ("GET", CALLBACK) => {
            match connection.complete(
                target,
                UnixSeconds(crate::config::unix_seconds()),
                &Https,
                &Vault::over(integrations.secrets()),
            ) {
                Ok(_) => Reply::Redirect(format!("{PAGE}?connected")),
                Err(failure) => Reply::Error(failure.to_string()),
            }
        }
        (_, PAGE | "/google/client" | "/google/unlock" | "/google/connect" | CALLBACK) => {
            Reply::Error("Method not allowed.".into())
        }
        _ => return None,
    };
    Some(reply.response())
}

/// Why a vault action could not run.
const LOCKED: &str = "The secrets vault could not be unlocked (set it up with control secrets init, or confirm the unlock on this Mac), then try again.";

/// Randomness for a sign-in's verifier and `state`.
fn start() -> Result<Entropy, ring::error::Unspecified> {
    use ring::rand::SecureRandom;
    let mut bytes = [0u8; 64];
    ring::rand::SystemRandom::new().fill(&mut bytes)?;
    Ok(Entropy(bytes))
}

enum Reply {
    Page(String),
    Redirect(String),
    Error(String),
}
impl Reply {
    fn response(self) -> Response {
        match self {
            Self::Page(page) => Response::built(
                "200 OK",
                "text/html; charset=utf-8",
                page.as_bytes(),
                "",
                control_http::Policy::Page,
            ),
            Self::Redirect(location) => Response::built(
                "303 See Other",
                "text/plain",
                b"",
                &format!("Location: {location}\r\n"),
                control_http::Policy::Page,
            ),
            Self::Error(message) => Response::built(
                "400 Bad Request",
                "text/html; charset=utf-8",
                crate::error_page(&message, PAGE).as_bytes(),
                "",
                control_http::Policy::Page,
            ),
        }
    }
}

#[cfg(test)]
mod tests;
