//! The host edge of "Sign in with Google": the operator's Google page, the
//! start of a sign-in, and the loopback callback that finishes it. The flow
//! itself is `control_google::oauth`; this adds the network, the clock,
//! randomness, the client id file and the secrets vault. The refresh token
//! and the client secret live only in the vault.
use crate::node_secrets::{NodeSecrets, Standing};
use crate::server::routes::Response;
use control_google::{
    AccessCache, AccessToken, Body, Callback, CallbackError, ClientId, ClientSecret, Credentials, Entropy, HttpRequest,
    HttpResponse, Method, Pending, RedirectUri, RefreshToken, Scope, SignIn, TokenError, Transport, TransportError,
    UnixSeconds,
};
use control_secrets::{Tier, Unlock};
use std::{
    cell::Cell,
    io::{self, Read},
    sync::{
        Mutex, PoisonError,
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
/// The Desktop client's secret, which the operator adds with `control secrets add google-client-secret --tier standard`.
pub(crate) const CLIENT_SECRET: &str = "google-client-secret";
/// The largest token response read.
const RESPONSE_BYTES: usize = 64 * 1024;

/// This server's Google state, part of `Integrations`: open sign-ins, whether
/// a sign-in is stored, and the current access token. Memory only.
#[derive(Default)]
pub(crate) struct Connection {
    sign_ins: Mutex<SignIns>,
    connected: AtomicBool,
    access: Mutex<Option<AccessCache>>,
}
#[derive(Default)]
struct SignIns {
    pending: Pending,
    /// A disconnect also cancels callbacks already exchanging a code.
    generation: u64,
}

/// Why a callback connected nothing. Fixed text: the callback is reachable
/// without the operator cookie, so it reveals nothing else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Callback(CallbackError),
    Token(TokenError),
    VaultRead,
    VaultWrite,
    Unreachable,
}
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Callback(error) => error.fmt(f),
            Self::Token(TokenError::Revoked) => f.write_str("Google refused the sign-in. Start again."),
            Self::Token(TokenError::NotConnected | TokenError::Unavailable) => {
                f.write_str("Google did not return a usable sign-in. Check the OAuth client id and its matching client secret, then start again.")
            }
            Self::Token(TokenError::Locked) => f.write_str(
                "Google signed you in, but the secrets vault is locked. Unlock it on the Google page, then connect again.",
            ),
            Self::VaultRead => f.write_str("Control could not unlock or read its secrets vault. Check the vault locally, then start again."),
            Self::VaultWrite => f.write_str("Google signed you in, but Control could not save the sign-in in its secrets vault. Check the vault locally, then start again."),
            Self::Unreachable => f.write_str("Google could not be reached to finish the sign-in. Start again."),
        }
    }
}

impl Connection {
    pub(crate) fn status(&self, secrets: &NodeSecrets, now: UnixSeconds) -> serde_json::Value {
        let stored = Vault::new(secrets, now).stored();
        serde_json::json!({
            "client_id": client_id().map(|c| c.as_str().to_owned()),
            "vault_available": stored.is_some(),
            "vault_access": secrets.standing(control_secrets::UnixSeconds(now.0)).label(),
            "client_secret_stored": stored.as_ref().is_some_and(|s| s.client_secret),
            "connected": stored.as_ref().is_some_and(|s| s.refresh_token),
            "callback": format!("{}{CALLBACK}", crate::config::server_url()),
            "setup_url": format!("{}{PAGE}", crate::config::server_url()),
            "secrets_url": format!("{}/secrets", crate::config::server_url()),
        })
    }

    pub(crate) fn connect(&self, secrets: &NodeSecrets, now: UnixSeconds) -> io::Result<String> {
        let client = client_id().ok_or_else(|| io::Error::other("Save your Google OAuth client id first."))?;
        let stored = Vault::new(secrets, now).stored().ok_or_else(|| {
            io::Error::other("The secrets vault could not be opened. Open /secrets to initialize or recover it.")
        })?;
        if !stored.client_secret {
            return Err(io::Error::other(
                "Save google-client-secret in the Standard access tier before connecting.",
            ));
        }
        let redirect = RedirectUri::try_from(format!("{}{CALLBACK}", crate::config::server_url()).as_str())
            .map_err(|_| io::Error::other("Sign in from Control's loopback address, http://127.0.0.1:PORT."))?;
        let entropy = start().map_err(|_| io::Error::other("Could not start the sign-in."))?;
        if !secrets.browser_unlock_possible() {
            return Err(io::Error::other(
                "Google sign-in needs a Standard unlock that lasts through the browser callback. Set a positive auto_lock_seconds in secrets.json, then restart Control.",
            ));
        }
        unlock_if_locked(secrets, now).map_err(io::Error::other)?;
        Ok(self.begin(client, redirect, &entropy, UnixSeconds(crate::config::unix_seconds())))
    }

    pub(crate) fn unlock(&self, secrets: &NodeSecrets) -> io::Result<()> {
        unlock(secrets).map_err(io::Error::other)?;
        let now = UnixSeconds(crate::config::unix_seconds());
        let _ = self.token(&Https, &Vault::new(secrets, now), now);
        Ok(())
    }

    /// Forget local credentials and open sign-ins. Google account access can
    /// additionally be revoked in the account's third-party connections page.
    pub(crate) fn disconnect(&self, secrets: &NodeSecrets) -> io::Result<()> {
        self.disconnect_from(|| {
            let store = secrets
                .store()
                .ok_or_else(|| io::Error::other(control_secrets::Error::NoVault))?;
            let name = control_secrets::SecretName::try_from(REFRESH_TOKEN).map_err(io::Error::other)?;
            match store.remove(&name) {
                Ok(()) | Err(control_secrets::Error::Missing(_)) => Ok(()),
                Err(error) => Err(io::Error::other(error)),
            }
        })
    }
    fn disconnect_from(&self, forget: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        // Serialize removal with a callback's final vault write, but never
        // hold this integration lock during a token-exchange network request.
        let mut sign_ins = self.sign_ins.lock().unwrap_or_else(PoisonError::into_inner);
        forget()?;
        self.connected.store(false, Ordering::Relaxed);
        *self.access.lock().unwrap_or_else(PoisonError::into_inner) = None;
        sign_ins.pending = Pending::default();
        sign_ins.generation = sign_ins.generation.wrapping_add(1);
        Ok(())
    }
    /// The connection as the node's vault leaves it: connected if a sign-in is stored.
    pub(crate) fn detected(secrets: &NodeSecrets) -> Self {
        let connection = Self::default();
        let now = UnixSeconds(crate::config::unix_seconds());
        connection
            .connected
            .store(Vault::new(secrets, now).connected().unwrap_or(false), Ordering::Relaxed);
        connection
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
        self.sign_ins
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pending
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
        let (received, generation) = {
            let mut sign_ins = self.sign_ins.lock().unwrap_or_else(PoisonError::into_inner);
            let received = sign_ins
                .pending
                .complete(&Callback::parse(target), now)
                .map_err(Failure::Callback)?;
            (received, sign_ins.generation)
        };
        let secret = vault.client_secret().map_err(|error| match error {
            TokenError::Locked => Failure::Token(error),
            _ => Failure::VaultRead,
        })?;
        let response = transport
            .send(&received.exchange_request(secret.as_ref()), None)
            .map_err(|_| Failure::Unreachable)?;
        let signed_in = received.finish(&response, now).map_err(Failure::Token)?;
        let sign_ins = self.sign_ins.lock().unwrap_or_else(PoisonError::into_inner);
        if sign_ins.generation != generation {
            return Err(Failure::Callback(CallbackError::NoSignIn));
        }
        vault
            .replace_refresh_token(&signed_in.refresh)
            .map_err(|_| Failure::VaultWrite)?;
        *self.access.lock().unwrap_or_else(PoisonError::into_inner) = Some(signed_in.access);
        self.connected.store(true, Ordering::Relaxed);
        Ok(signed_in.scopes)
    }
}

/// The node's secrets vault as the Google sign-in uses it. The refresh token
/// and the client secret are standard-tier secrets: each read needs the
/// operator's held unlock (or, with no hardware factor, a key-file read for
/// that use) and reports [`TokenError::Locked`] otherwise; nothing here can
/// prompt. Each value is opened, used and zeroized inside `with_secret`.
pub(crate) struct Vault<'a> {
    secrets: &'a NodeSecrets,
    now: control_secrets::UnixSeconds,
    /// The refresh token's generation when it was last read, so a rotation
    /// writes only over the token it replaces.
    read: Cell<Option<control_secrets::Generation>>,
}
struct Stored {
    refresh_token: bool,
    client_secret: bool,
}
impl<'a> Vault<'a> {
    pub(crate) fn new(secrets: &'a NodeSecrets, now: UnixSeconds) -> Self {
        Self {
            secrets,
            now: control_secrets::UnixSeconds(now.0),
            read: Cell::new(None),
        }
    }
    fn name(name: &str) -> Result<control_secrets::SecretName, TokenError> {
        control_secrets::SecretName::try_from(name).map_err(|_| TokenError::Unavailable)
    }
    /// `name`'s value and generation, or `None` when it is not stored.
    fn read(&self, name: &str) -> Result<Option<(String, control_secrets::Generation)>, TokenError> {
        let name = Self::name(name)?;
        let read = self.secrets.with_standard(self.now, |store, session| {
            store.with_secret(&name, Unlock::Standard(session), self.now, |secret| {
                String::from_utf8(secret.expose().to_vec())
            })
        });
        match read {
            Ok((Ok(value), generation)) => Ok(Some((value, generation))),
            Ok((Err(_), _)) => Err(TokenError::Unavailable),
            Err(control_secrets::Error::Missing(_)) => Ok(None),
            Err(control_secrets::Error::Locked) => Err(TokenError::Locked),
            Err(_) => Err(TokenError::Unavailable),
        }
    }
    /// Whether a sign-in is stored; reads the index only.
    pub(crate) fn connected(&self) -> Option<bool> {
        self.stored().map(|stored| stored.refresh_token)
    }
    fn stored(&self) -> Option<Stored> {
        let names = self.secrets.store()?.list().ok()?;
        Some(Stored {
            refresh_token: names.iter().any(|(name, _)| name.as_str() == REFRESH_TOKEN),
            client_secret: names
                .iter()
                .any(|(name, entry)| name.as_str() == CLIENT_SECRET && entry.tier == Tier::Standard),
        })
    }
}
impl Credentials for Vault<'_> {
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
    /// so it is kept and re-read rather than overwritten. Sealing needs no
    /// unlock, so a write never depends on the session.
    fn replace_refresh_token(&self, token: &RefreshToken) -> Result<(), TokenError> {
        let value =
            control_secrets::Secret::read_from(token.expose().as_bytes()).map_err(|_| TokenError::Unavailable)?;
        let expect = self
            .read
            .get()
            .map_or(control_secrets::Expect::Any, control_secrets::Expect::Current);
        let store = self.secrets.store().ok_or(TokenError::Unavailable)?;
        match store.put(
            Self::name(REFRESH_TOKEN)?,
            Tier::Standard,
            &value,
            expect,
            self.now,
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
pub(crate) fn client_id() -> Option<ClientId> {
    let path = crate::config::directory().ok()?.join(SETTINGS);
    let bytes = crate::config::read_regular(&path, 4096, false).ok()?;
    let settings: Settings = serde_json::from_slice(&bytes).ok()?;
    ClientId::try_from(settings.client_id.as_str()).ok()
}
pub(crate) fn save_client_id(client: &ClientId) -> io::Result<()> {
    let text = serde_json::to_vec(&Settings {
        client_id: client.as_str().to_owned(),
    })?;
    crate::config::write_private(SETTINGS, &text)
}

/// `/google`, `/google/client`, `/google/unlock`, `/google/connect` and the
/// callback. All but the callback sit behind the operator gate like every
/// page; only the operator's Unlock and Connect may ask for a touch.
pub(crate) fn http(
    integrations: &crate::integrations::Integrations,
    method: &str,
    target: &str,
    body: &[u8],
    sidebar: crate::Sidebar,
    dms: impl FnOnce() -> crate::navigation::SidebarDms,
) -> Option<Response> {
    let (connection, secrets) = (integrations.google(), integrations.secrets());
    let now = UnixSeconds(crate::config::unix_seconds());
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let reply = match (method, path) {
        ("GET", PAGE) => {
            let stored = Vault::new(secrets, now).stored();
            Reply::Page(crate::pages::google_with(
                &crate::pages::GoogleView {
                    client_id: client_id().map(|c| c.as_str().to_owned()),
                    connected: stored.as_ref().map(|s| s.refresh_token),
                    standing: secrets.standing(control_secrets::UnixSeconds(now.0)),
                    client_secret: stored.is_some_and(|s| s.client_secret),
                    callback: format!("{}{CALLBACK}", crate::config::server_url()),
                    note: match query {
                        "connected" => "Google connected.",
                        "saved" => "Client ID saved.",
                        "unlocked" => "Vault unlocked.",
                        _ => "",
                    },
                },
                sidebar,
                &dms(),
            ))
        }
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
        // The operator unlocks; an access token is fetched at once, so the
        // tools work for its hour even with an auto-lock of 0.
        ("POST", "/google/unlock") => match connection.unlock(secrets) {
            Ok(()) => Reply::Redirect(format!("{PAGE}?unlocked")),
            Err(error) => Reply::Error(error.to_string()),
        },
        ("POST", "/google/connect") => match connection.connect(secrets, now) {
            Ok(url) => Reply::Redirect(url),
            Err(error) => Reply::Error(error.to_string()),
        },
        ("POST", "/google/disconnect") => match connection.disconnect(secrets) {
            Ok(()) => Reply::Redirect(PAGE.into()),
            Err(_) => Reply::Error("Could not remove the saved Google sign-in. Check the vault and try again.".into()),
        },
        // Never unlocks: the callback is reachable without the operator cookie.
        ("GET", CALLBACK) => match connection.complete(target, now, &Https, &Vault::new(secrets, now)) {
            Ok(_) => Reply::Redirect(format!("{PAGE}?connected")),
            Err(failure) => Reply::Error(failure.to_string()),
        },
        (_, PAGE | "/google/client" | "/google/unlock" | "/google/connect" | "/google/disconnect" | CALLBACK) => {
            Reply::Error("Method not allowed.".into())
        }
        _ => return None,
    };
    Some(reply.response())
}

/// The operator's unlock, with the hardware factor this machine offers.
fn unlock(secrets: &NodeSecrets) -> Result<(), control_secrets::Error> {
    crate::secrets_cli::with_factor(|factor| {
        secrets.unlock(factor, || control_secrets::UnixSeconds(crate::config::unix_seconds()))
    })
}

fn unlock_if_locked(secrets: &NodeSecrets, now: UnixSeconds) -> Result<(), control_secrets::Error> {
    match secrets.standing(control_secrets::UnixSeconds(now.0)) {
        Standing::Locked => unlock(secrets),
        Standing::Unavailable => Err(control_secrets::Error::NoVault),
        Standing::PerUse | Standing::Unlocked { .. } => Ok(()),
    }
}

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
