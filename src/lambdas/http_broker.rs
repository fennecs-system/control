//! Host-brokered HTTP(S) egress for ephemeral lambdas.
//!
//! Containers remain strictly `--network none` and credential-free. When a
//! lambda has an allowlisted [`NetworkPolicy`], the host mounts an ephemeral
//! mailbox directory at `/run/control-http` (`CONTROL_HTTP_DIR`) and services
//! bounded HTTP(S) requests on the host side:
//! - Every URL and redirect target must be a public HTTP(S) origin present in
//!   `allowed_origins`, resolving exclusively to public unicast IP addresses.
//! - Operator-configured [`SecretHeader`] bindings inject vault secrets strictly
//!   on the host side for exact-origin matches only, overwriting any container
//!   header of the same name and never exposing secret names or values to models
//!   or containers.

use crate::{
    identity::Actor,
    store::Store,
    web_access::{Origin, addresses, checked_public_origin, checked_url, resolve},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use control_effect::spawn::{Kind, Spawner, Task};
use reqwest::{
    Method, Url,
    blocking::Client,
    header::{HeaderMap, HeaderName, HeaderValue},
    redirect::Policy,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{self, Read, Write},
    net::SocketAddr,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

pub const CONTAINER_HTTP_DIR: &str = "/run/control-http";
pub const CONTAINER_HTTP_REQ_FILE: &str = "/run/control-http/req.json";
pub const CONTAINER_HTTP_RES_DIR: &str = "/run/control-http/res";
pub const MAX_ALLOWED_ORIGINS: usize = 16;
pub const MAX_SECRET_HEADERS: usize = 8;
pub const MAX_REQUESTS_PER_RUN: usize = 16;
pub const MAX_REQUEST_FILE_BYTES: usize = 1_536 * 1024;
pub const MAX_REQUEST_BODY_BYTES: usize = 1024 * 1024;
pub const MAX_RESPONSE_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_REDIRECT_HOPS: usize = 3;
const MAX_HEADER_NAME_BYTES: usize = 64;
const MAX_PREFIX_BYTES: usize = 64;
const MAX_REQUEST_HEADERS: usize = 32;
const PER_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const POLL_INTERVAL: Duration = Duration::from_millis(15);

/// Operator-only binding that injects a vault secret into an outgoing HTTP
/// header strictly on the host when a lambda contacts `origin`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretHeader {
    pub origin: Origin,
    pub header: String,
    pub secret: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prefix: String,
}

impl SecretHeader {
    pub fn validate(&self) -> io::Result<()> {
        let name = self.header.trim();
        if name.is_empty()
            || name.len() > MAX_HEADER_NAME_BYTES
            || HeaderName::from_bytes(name.as_bytes()).is_err()
            || is_forbidden_header(name)
        {
            return Err(io::Error::other(format!(
                "Invalid or forbidden secret header name '{}'.",
                self.header
            )));
        }
        control_secrets::SecretName::try_from(self.secret.as_str())
            .map_err(|_| io::Error::other(format!("Invalid vault secret name '{}'.", self.secret)))?;
        if self.prefix.len() > MAX_PREFIX_BYTES || self.prefix.chars().any(char::is_control) {
            return Err(io::Error::other(
                "Secret header prefix must be at most 64 non-control bytes.",
            ));
        }
        Ok(())
    }

    /// Operator-visible metadata (never includes the secret value).
    pub fn operator_summary(&self) -> Value {
        json!({
            "origin": self.origin.as_str(),
            "header": self.header,
            "secret": self.secret,
            "prefix": self.prefix,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetworkPolicy {
    pub allowed_origins: Vec<Origin>,
    pub secret_headers: Vec<SecretHeader>,
    /// When set (inline worker lambdas), every outbound HTTP hop re-verifies
    /// an active WebOrigin grant for `(chat_id, actor)` before sending and
    /// before returning the response.
    pub grant_scope: Option<(String, Actor)>,
}

impl NetworkPolicy {
    pub fn is_empty(&self) -> bool {
        self.allowed_origins.is_empty()
    }

    pub fn validate(raw_origins: &[String], secret_headers: Vec<SecretHeader>) -> io::Result<Self> {
        let allowed_origins = validate_origins(raw_origins)?;
        validate_secret_headers(&secret_headers, &allowed_origins)?;
        Ok(Self {
            allowed_origins,
            secret_headers,
            grant_scope: None,
        })
    }

    pub fn allows_origin(&self, origin: &Origin) -> bool {
        self.allowed_origins.iter().any(|o| o == origin)
    }

    pub fn origins_csv(&self) -> String {
        self.allowed_origins
            .iter()
            .map(Origin::as_str)
            .collect::<Vec<_>>()
            .join(",")
    }
}

pub fn validate_origins(raw: &[String]) -> io::Result<Vec<Origin>> {
    if raw.len() > MAX_ALLOWED_ORIGINS {
        return Err(io::Error::other(format!(
            "At most {MAX_ALLOWED_ORIGINS} allowed origins may be declared per lambda."
        )));
    }
    let mut out = Vec::with_capacity(raw.len());
    let mut seen = HashSet::new();
    for item in raw {
        let origin = Origin::try_from(item.trim().to_owned()).map_err(io::Error::other)?;
        if seen.insert(origin.as_str().to_owned()) {
            out.push(origin);
        }
    }
    Ok(out)
}

pub fn validate_secret_headers(headers: &[SecretHeader], allowed_origins: &[Origin]) -> io::Result<()> {
    if headers.len() > MAX_SECRET_HEADERS {
        return Err(io::Error::other(format!(
            "At most {MAX_SECRET_HEADERS} secret headers may be bound per lambda."
        )));
    }
    let mut seen = HashSet::new();
    for binding in headers {
        binding.validate()?;
        if !allowed_origins.iter().any(|o| o == &binding.origin) {
            return Err(io::Error::other(format!(
                "Secret header origin {} must also be listed in allowed_origins.",
                binding.origin.as_str()
            )));
        }
        let key = (
            binding.origin.as_str().to_owned(),
            binding.header.trim().to_ascii_lowercase(),
        );
        if !seen.insert(key) {
            return Err(io::Error::other(format!(
                "Duplicate secret header '{}' for origin {}.",
                binding.header,
                binding.origin.as_str()
            )));
        }
    }
    Ok(())
}

fn is_forbidden_header(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "host"
            | "content-length"
            | "transfer-encoding"
            | "connection"
            | "keep-alive"
            | "upgrade"
            | "te"
            | "trailer"
            | "cookie"
    ) || lower.starts_with("proxy-")
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireRequest {
    #[serde(default)]
    id: String,
    #[serde(default = "default_method")]
    method: String,
    url: String,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    body_base64: Option<String>,
}

fn default_method() -> String {
    "GET".into()
}

#[derive(Debug, Serialize, Deserialize)]
struct WireResponse {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    headers: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    body_base64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    truncated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl WireResponse {
    fn error(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            status: None,
            url: None,
            headers: None,
            body: None,
            body_base64: None,
            truncated: None,
            error: Some(message.into()),
        }
    }
}

struct TransportReply {
    status: u16,
    headers: BTreeMap<String, String>,
    location: Option<String>,
    body: Vec<u8>,
    truncated: bool,
}

trait HttpTransport {
    fn resolve(&self, url: &Url) -> io::Result<Vec<SocketAddr>>;
    fn send(
        &self,
        method: &Method,
        url: &Url,
        resolved: &[SocketAddr],
        headers: &HeaderMap,
        body: Option<Vec<u8>>,
        timeout: Duration,
    ) -> io::Result<TransportReply>;
}

struct LiveTransport<'a> {
    spawner: &'a Spawner,
    stop: Arc<AtomicBool>,
    cancel: Option<Arc<AtomicBool>>,
}

impl LiveTransport<'_> {
    fn is_cancelled(&self) -> bool {
        self.stop.load(Ordering::Acquire) || self.cancel.as_ref().is_some_and(|flag| flag.load(Ordering::Acquire))
    }
}

fn check_cancelled(stop: Option<&AtomicBool>, cancel: Option<&AtomicBool>) -> io::Result<()> {
    if stop.is_some_and(|f| f.load(Ordering::Acquire)) || cancel.is_some_and(|f| f.load(Ordering::Acquire)) {
        return Err(io::Error::other("Lambda HTTP request cancelled."));
    }
    Ok(())
}

impl HttpTransport for LiveTransport<'_> {
    fn resolve(&self, url: &Url) -> io::Result<Vec<SocketAddr>> {
        if self.is_cancelled() {
            return Err(io::Error::other("Lambda HTTP request cancelled."));
        }
        let spawner = self.spawner.clone();
        let target = url.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let _ = self
            .spawner
            .spawn(Kind::Job, Some("lambda-http-dns".into()), move || {
                let _ = tx.send(resolve(&spawner, &target));
            })
            .map_err(|_| io::Error::other("Could not start DNS resolver."))?;
        let deadline = Instant::now() + PER_REQUEST_TIMEOUT;
        loop {
            if self.is_cancelled() {
                return Err(io::Error::other("Lambda HTTP request cancelled."));
            }
            match rx.recv_timeout(POLL_INTERVAL) {
                Ok(result) => return result,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    return Err(io::Error::other("DNS resolution timed out."));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::other("DNS resolver disconnected."));
                }
            }
        }
    }

    fn send(
        &self,
        method: &Method,
        url: &Url,
        resolved: &[SocketAddr],
        headers: &HeaderMap,
        body: Option<Vec<u8>>,
        timeout: Duration,
    ) -> io::Result<TransportReply> {
        if self.is_cancelled() {
            return Err(io::Error::other("Lambda HTTP request cancelled."));
        }
        let method = method.clone();
        let url = url.clone();
        let resolved = resolved.to_vec();
        let headers = headers.clone();
        let stop = Arc::clone(&self.stop);
        let cancel = self.cancel.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let _ = self
            .spawner
            .spawn(Kind::Job, Some("lambda-http-send".into()), move || {
                let outcome = (|| -> io::Result<TransportReply> {
                    check_cancelled(Some(&stop), cancel.as_deref())?;
                    let host = url
                        .host_str()
                        .ok_or_else(|| io::Error::other("Missing host"))?
                        .trim_start_matches('[')
                        .trim_end_matches(']');
                    let client = Client::builder()
                        .no_proxy()
                        .redirect(Policy::none())
                        .timeout(timeout)
                        .resolve_to_addrs(host, &resolved)
                        .build()
                        .map_err(|_| io::Error::other("Could not configure HTTP client"))?;
                    let mut req = client.request(method, url).headers(headers);
                    if let Some(payload) = body {
                        req = req.body(payload);
                    }
                    let mut response = req
                        .send()
                        .map_err(|_| io::Error::other("Outbound HTTP request failed"))?;
                    check_cancelled(Some(&stop), cancel.as_deref())?;
                    let status = response.status().as_u16();
                    let location = response
                        .headers()
                        .get(reqwest::header::LOCATION)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    let mut resp_headers = BTreeMap::new();
                    for (name, value) in response.headers() {
                        let key = name.as_str().to_ascii_lowercase();
                        if key == "set-cookie" {
                            continue;
                        }
                        if let Ok(text) = value.to_str() {
                            resp_headers.insert(key, text.to_owned());
                        }
                    }
                    let mut bytes = Vec::new();
                    let mut chunk = [0u8; 8192];
                    let mut limited = response.by_ref().take(MAX_RESPONSE_BODY_BYTES as u64 + 1);
                    loop {
                        check_cancelled(Some(&stop), cancel.as_deref())?;
                        let n = limited
                            .read(&mut chunk)
                            .map_err(|_| io::Error::other("Could not read HTTP response body"))?;
                        if n == 0 {
                            break;
                        }
                        bytes.extend_from_slice(&chunk[..n]);
                    }
                    let truncated = bytes.len() > MAX_RESPONSE_BODY_BYTES;
                    if truncated {
                        bytes.truncate(MAX_RESPONSE_BODY_BYTES);
                    }
                    Ok(TransportReply {
                        status,
                        headers: resp_headers,
                        location,
                        body: bytes,
                        truncated,
                    })
                })();
                let _ = tx.send(outcome);
            })
            .map_err(|_| io::Error::other("Could not start outbound HTTP worker."))?;

        let deadline = Instant::now() + timeout;
        loop {
            if self.is_cancelled() {
                return Err(io::Error::other("Lambda HTTP request cancelled."));
            }
            match rx.recv_timeout(POLL_INTERVAL) {
                Ok(result) => return result,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    return Err(io::Error::other("Lambda HTTP request timed out."));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::other("Outbound HTTP request worker disconnected."));
                }
            }
        }
    }
}

fn read_vault_secret(shared: Option<&Store>, name: &str) -> io::Result<String> {
    let shared = shared.ok_or_else(|| io::Error::other("Secrets vault is unavailable for this lambda."))?;
    let secret_name = control_secrets::SecretName::try_from(name)
        .map_err(|_| io::Error::other("Invalid secret binding on lambda."))?;
    shared
        .integrations()
        .secrets()
        .with_secret(&secret_name, |secret| {
            std::str::from_utf8(secret.expose())
                .map(|s| s.trim().to_owned())
                .map_err(|_| io::Error::other("Bound vault secret is not valid UTF-8."))
        })
        .map_err(|err| {
            let msg = err.to_string();
            if msg.contains("locked") {
                io::Error::other("Secrets vault is locked for Standard secrets; unlock it in Control first.")
            } else if msg.contains("Guarded") {
                io::Error::other("Bound vault secret requires Guarded tier; move it to Everyday or Standard tier.")
            } else if msg.contains("unavailable") {
                io::Error::other("Secrets vault is unavailable.")
            } else {
                // Never echo vault secret names into container-visible errors.
                io::Error::other("Could not read bound vault secret.")
            }
        })
}

fn parse_method(raw: &str) -> io::Result<Method> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "GET" => Ok(Method::GET),
        "HEAD" => Ok(Method::HEAD),
        "POST" => Ok(Method::POST),
        "PUT" => Ok(Method::PUT),
        "PATCH" => Ok(Method::PATCH),
        "DELETE" => Ok(Method::DELETE),
        _ => Err(io::Error::other(
            "Unsupported HTTP method; use GET, HEAD, POST, PUT, PATCH, or DELETE.",
        )),
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_wire_request(
    policy: &NetworkPolicy,
    transport: &impl HttpTransport,
    secret_lookup: &(impl Fn(&str) -> io::Result<String> + ?Sized),
    origin_authorized: &(impl Fn(&Origin) -> io::Result<()> + ?Sized),
    request: WireRequest,
    deadline: Instant,
    stop: Option<&AtomicBool>,
    cancel: Option<&AtomicBool>,
) -> WireResponse {
    match execute_wire_request_inner(
        policy,
        transport,
        secret_lookup,
        origin_authorized,
        request,
        deadline,
        stop,
        cancel,
    ) {
        Ok(reply) => reply,
        Err(err) => WireResponse::error(err.to_string()),
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_wire_request_inner(
    policy: &NetworkPolicy,
    transport: &impl HttpTransport,
    secret_lookup: &(impl Fn(&str) -> io::Result<String> + ?Sized),
    origin_authorized: &(impl Fn(&Origin) -> io::Result<()> + ?Sized),
    request: WireRequest,
    deadline: Instant,
    stop: Option<&AtomicBool>,
    cancel: Option<&AtomicBool>,
) -> io::Result<WireResponse> {
    check_cancelled(stop, cancel)?;
    let mut method = parse_method(&request.method)?;
    let mut body = match (request.body, request.body_base64) {
        (Some(_), Some(_)) => {
            return Err(io::Error::other("Specify either body or body_base64, not both."));
        }
        (Some(text), None) => {
            if text.len() > MAX_REQUEST_BODY_BYTES {
                return Err(io::Error::other("Request body exceeds 1 MiB limit."));
            }
            Some(text.into_bytes())
        }
        (None, Some(encoded)) => {
            let decoded = BASE64
                .decode(encoded.as_bytes())
                .map_err(|_| io::Error::other("Invalid base64 in body_base64."))?;
            if decoded.len() > MAX_REQUEST_BODY_BYTES {
                return Err(io::Error::other("Decoded body_base64 exceeds 1 MiB limit."));
            }
            Some(decoded)
        }
        (None, None) => None,
    };
    if request.headers.len() > MAX_REQUEST_HEADERS {
        return Err(io::Error::other("Too many request headers (max 32)."));
    }

    let mut url = checked_url(&request.url)?;
    let initial_origin = checked_public_origin(&url)?;
    for hop in 0..=MAX_REDIRECT_HOPS {
        check_cancelled(stop, cancel)?;
        let origin = checked_public_origin(&url)?;
        let cross_origin = origin != initial_origin;
        if !policy.allows_origin(&origin) {
            return Err(io::Error::other(format!(
                "Origin {} is not in this lambda's allowed_origins.",
                origin.as_str()
            )));
        }
        origin_authorized(&origin)?;
        let resolved = addresses(&url, transport.resolve(&url)?)?;
        check_cancelled(stop, cancel)?;
        origin_authorized(&origin)?;

        // Build per-hop headers: container headers first (filtered), then exact-origin host vault headers.
        // Never forward container-supplied Authorization or any policy-bound secret header name across hops.
        let mut header_map = HeaderMap::new();
        let bound_names: HashSet<String> = policy
            .secret_headers
            .iter()
            .map(|h| h.header.trim().to_ascii_lowercase())
            .collect();
        for (raw_name, raw_value) in &request.headers {
            let trimmed = raw_name.trim();
            let lower = trimmed.to_ascii_lowercase();
            if trimmed.is_empty()
                || trimmed.len() > MAX_HEADER_NAME_BYTES
                || is_forbidden_header(trimmed)
                || bound_names.contains(&lower)
                || (cross_origin && lower == "authorization")
            {
                continue;
            }
            let name = HeaderName::from_bytes(trimmed.as_bytes())
                .map_err(|_| io::Error::other("Invalid HTTP header name."))?;
            let value = HeaderValue::from_str(raw_value).map_err(|_| io::Error::other("Invalid HTTP header value."))?;
            header_map.insert(name, value);
        }
        for binding in policy.secret_headers.iter().filter(|h| h.origin == origin) {
            let secret_value = secret_lookup(&binding.secret)?;
            let combined = format!("{}{secret_value}", binding.prefix);
            let name = HeaderName::from_bytes(binding.header.trim().as_bytes())
                .map_err(|_| io::Error::other("Invalid bound secret header name."))?;
            let value = HeaderValue::from_str(&combined)
                .map_err(|_| io::Error::other("Bound vault secret contains invalid HTTP header bytes."))?;
            header_map.insert(name, value);
        }

        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| io::Error::other("Lambda HTTP request timed out."))?
            .min(PER_REQUEST_TIMEOUT);
        let reply = transport.send(&method, &url, &resolved, &header_map, body.clone(), remaining)?;
        check_cancelled(stop, cancel)?;
        origin_authorized(&origin)?;

        if matches!(reply.status, 301 | 302 | 303 | 307 | 308) {
            if hop == MAX_REDIRECT_HOPS {
                return Err(io::Error::other("Redirect limit reached."));
            }
            let location = reply
                .location
                .as_deref()
                .ok_or_else(|| io::Error::other("Redirect missing Location header."))?;
            let next = url
                .join(location)
                .map_err(|_| io::Error::other("Invalid redirect URL."))?;
            url = checked_url(next.as_str())?;
            if reply.status == 303 || (matches!(reply.status, 301 | 302) && method == Method::POST) {
                method = Method::GET;
                body = None;
            }
            continue;
        }

        let (text_body, b64_body) = match String::from_utf8(reply.body) {
            Ok(text) => (Some(text), None),
            Err(err) => {
                let bytes = err.into_bytes();
                (None, Some(BASE64.encode(&bytes)))
            }
        };
        return Ok(WireResponse {
            ok: true,
            status: Some(reply.status),
            url: Some(url.to_string()),
            headers: Some(reply.headers),
            body: text_body,
            body_base64: b64_body,
            truncated: Some(reply.truncated),
            error: None,
        });
    }
    Err(io::Error::other("Redirect limit reached."))
}

fn valid_request_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 32 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn read_regular_bounded(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    // Open non-blocking and no-follow first, then validate via fstat on the open
    // descriptor so symlink swaps and FIFOs can never redirect or block the host.
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(io::Error::other("HTTP mailbox entry must be a regular file."));
    }
    if meta.len() > limit as u64 {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            "HTTP request file exceeds size limit.",
        ));
    }
    let mut buf = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut buf)?;
    if buf.len() > limit {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            "HTTP request file exceeds size limit.",
        ));
    }
    Ok(buf)
}

fn write_response_atomic(res_dir: &Path, id: &str, seq: u64, response: &WireResponse) -> io::Result<()> {
    // `res_dir` is mounted read-only inside the container, and the host still
    // creates temporary files exclusively without following symlinks or blocking.
    let tmp = res_dir.join(format!(".res-{id}-{seq}.tmp"));
    let final_path = res_dir.join(format!("res-{id}.json"));
    let payload = serde_json::to_vec(response).map_err(io::Error::other)?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&tmp)?;
    if let Err(err) = file.write_all(&payload) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    drop(file);
    if let Err(err) = fs::rename(&tmp, &final_path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

/// Processes one observed payload from the single bind-mounted `req.json` slot.
/// Returns `true` when the broker must abort the container and stop processing
/// (e.g., request file exceeded size limit or the hard per-run request cap was
/// exceeded). Never writes more than `MAX_REQUESTS_PER_RUN + 1` response files.
#[allow(clippy::too_many_arguments)]
fn process_request_file<T: HttpTransport>(
    req_file: &Path,
    res_dir: &Path,
    policy: &NetworkPolicy,
    transport: &T,
    lookup: &dyn Fn(&str) -> io::Result<String>,
    origin_auth: &dyn Fn(&Origin) -> io::Result<()>,
    deadline: Instant,
    stop: Option<&AtomicBool>,
    cancel: Option<&AtomicBool>,
    processed: &mut usize,
    seen_ids: &mut HashSet<String>,
    last_invalid: &mut Option<Vec<u8>>,
    response_seq: &mut u64,
) -> bool {
    let bytes = match read_regular_bounded(req_file, MAX_REQUEST_FILE_BYTES) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::FileTooLarge => return true,
        Err(_) => return false,
    };
    if bytes.is_empty() || !bytes.ends_with(b"\n") {
        return false;
    }
    let req = match serde_json::from_slice::<WireRequest>(&bytes) {
        Ok(req) if valid_request_id(&req.id) => {
            *last_invalid = None;
            req
        }
        Ok(_) => {
            if last_invalid.as_deref() != Some(bytes.as_slice()) {
                *last_invalid = Some(bytes);
                *response_seq = response_seq.wrapping_add(1);
                let _ = write_response_atomic(
                    res_dir,
                    "error",
                    *response_seq,
                    &WireResponse::error("Invalid or missing request id (1..=32 ASCII [A-Za-z0-9_-])."),
                );
            }
            return false;
        }
        Err(err) => {
            if last_invalid.as_deref() != Some(bytes.as_slice()) {
                *last_invalid = Some(bytes);
                *response_seq = response_seq.wrapping_add(1);
                let _ = write_response_atomic(
                    res_dir,
                    "error",
                    *response_seq,
                    &WireResponse::error(format!("Invalid HTTP request JSON: {err}")),
                );
            }
            return false;
        }
    };
    if seen_ids.contains(&req.id) {
        return false;
    }
    let id = req.id.clone();
    if *processed >= MAX_REQUESTS_PER_RUN {
        *response_seq = response_seq.wrapping_add(1);
        let _ = write_response_atomic(
            res_dir,
            &id,
            *response_seq,
            &WireResponse::error(format!(
                "Lambda HTTP request limit reached (max {MAX_REQUESTS_PER_RUN} requests per run)."
            )),
        );
        return true;
    }
    *processed += 1;
    seen_ids.insert(id.clone());
    let response = execute_wire_request(policy, transport, lookup, origin_auth, req, deadline, stop, cancel);
    if check_cancelled(stop, cancel).is_err() {
        return false;
    }
    *response_seq = response_seq.wrapping_add(1);
    let _ = write_response_atomic(res_dir, &id, *response_seq, &response);
    false
}

fn check_grant_scope(shared: Option<&Store>, scope: Option<&(String, Actor)>, origin: &Origin) -> io::Result<()> {
    let Some((chat, actor)) = scope else {
        return Ok(());
    };
    let shared = shared.ok_or_else(|| io::Error::other("Control state unavailable for WebOrigin check."))?;
    let now = crate::config::unix_seconds();
    let permitted = shared
        .read(|state| crate::web_access::permits_origin(state, chat, actor, origin, now))
        .map_err(|_| io::Error::other("Control state unavailable for WebOrigin check."))?;
    if !permitted {
        return Err(io::Error::other(format!(
            "WebOrigin grant for {} has expired or been revoked.",
            origin.as_str()
        )));
    }
    Ok(())
}

/// Active host-side HTTP mailbox broker bound to one lambda invocation.
/// Mounts a single pre-created regular file `req.json` read-write (bounded at
/// the kernel level by `RLIMIT_FSIZE`, with zero ability to create, symlink, or
/// unlink files on the host) and `res/` read-only inside the container. Stops
/// the worker thread and deletes its temporary directory on [`Drop`].
pub(crate) struct HttpBroker {
    root: PathBuf,
    req_file: PathBuf,
    res_dir: PathBuf,
    stop: Arc<AtomicBool>,
    /// Internal abort flag raised ONLY by broker policy violations (quota or
    /// oversized request file). Kept distinct from caller `cancel` so a broker
    /// failure is recorded as `LambdaFailed` rather than skipped as cancelled.
    broker_abort: Arc<AtomicBool>,
    handle: Option<Task<()>>,
}

impl HttpBroker {
    pub(crate) fn start(
        spawner: &Spawner,
        shared: Option<Store>,
        policy: NetworkPolicy,
        deadline: Instant,
        tag: &str,
        cancel: Option<Arc<AtomicBool>>,
    ) -> io::Result<Self> {
        let root = std::env::temp_dir().join(format!("control-lambda-http-{tag}"));
        let req_file = root.join("req.json");
        let res_dir = root.join("res");
        fs::create_dir_all(&res_dir)?;
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
        // Container runs as uid 65532 inside `--network none` with `--read-only` rootfs:
        // only this single pre-created file is writable (and bounded by kernel RLIMIT_FSIZE),
        // while `res/` is mounted read-only.
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o666)
            .open(&req_file)?;
        fs::set_permissions(&req_file, fs::Permissions::from_mode(0o666))?;
        fs::set_permissions(&res_dir, fs::Permissions::from_mode(0o755))?;

        let stop = Arc::new(AtomicBool::new(false));
        let broker_abort = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let broker_abort_thread = Arc::clone(&broker_abort);
        let cancel_thread = cancel;
        let req_thread = req_file.clone();
        let res_thread = res_dir.clone();
        let spawner_thread = spawner.clone();

        let handle = spawner
            .spawn(Kind::Job, Some(format!("lambda-http-{tag}")), move || {
                let transport = LiveTransport {
                    spawner: &spawner_thread,
                    stop: Arc::clone(&stop_thread),
                    cancel: cancel_thread.clone(),
                };
                let lookup = |name: &str| read_vault_secret(shared.as_ref(), name);
                let origin_auth =
                    |origin: &Origin| check_grant_scope(shared.as_ref(), policy.grant_scope.as_ref(), origin);
                let mut processed = 0usize;
                let mut seen_ids = HashSet::new();
                let mut last_invalid = None;
                let mut response_seq = 0u64;
                while check_cancelled(Some(&stop_thread), cancel_thread.as_deref()).is_ok() && Instant::now() < deadline
                {
                    if process_request_file(
                        &req_thread,
                        &res_thread,
                        &policy,
                        &transport,
                        &lookup,
                        &origin_auth,
                        deadline,
                        Some(&stop_thread),
                        cancel_thread.as_deref(),
                        &mut processed,
                        &mut seen_ids,
                        &mut last_invalid,
                        &mut response_seq,
                    ) {
                        broker_abort_thread.store(true, Ordering::Release);
                        break;
                    }
                    thread::sleep(POLL_INTERVAL);
                }
            })
            .map_err(|_| io::Error::other("Could not start lambda HTTP broker thread."))?;

        Ok(Self {
            root,
            req_file,
            res_dir,
            stop,
            broker_abort,
            handle: Some(handle),
        })
    }

    pub(crate) fn abort_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.broker_abort)
    }

    pub(crate) fn host_req_file(&self) -> &Path {
        &self.req_file
    }

    pub(crate) fn host_res_dir(&self) -> &Path {
        &self.res_dir
    }
}

impl Drop for HttpBroker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct FakeTransport {
        addrs: Vec<SocketAddr>,
        replies: RefCell<Vec<TransportReply>>,
        seen_headers: RefCell<Vec<(String, HeaderMap)>>,
    }

    impl FakeTransport {
        fn new(replies: Vec<TransportReply>) -> Self {
            Self {
                addrs: vec!["93.184.216.34:443".parse().unwrap()],
                replies: RefCell::new(replies),
                seen_headers: RefCell::new(Vec::new()),
            }
        }
    }

    impl HttpTransport for FakeTransport {
        fn resolve(&self, _url: &Url) -> io::Result<Vec<SocketAddr>> {
            Ok(self.addrs.clone())
        }

        fn send(
            &self,
            _method: &Method,
            url: &Url,
            _resolved: &[SocketAddr],
            headers: &HeaderMap,
            _body: Option<Vec<u8>>,
            _timeout: Duration,
        ) -> io::Result<TransportReply> {
            self.seen_headers.borrow_mut().push((url.to_string(), headers.clone()));
            Ok(self.replies.borrow_mut().remove(0))
        }
    }

    #[test]
    fn validates_origins_and_secret_header_bindings_strictly() {
        let policy = NetworkPolicy::validate(
            &["https://api.example.com".into()],
            vec![SecretHeader {
                origin: Origin::try_from("https://api.example.com".to_owned()).unwrap(),
                header: "Authorization".into(),
                secret: "ocr-key".into(),
                prefix: "Bearer ".into(),
            }],
        )
        .unwrap();
        assert_eq!(policy.allowed_origins.len(), 1);
        assert_eq!(policy.secret_headers.len(), 1);

        // Private/loopback origins rejected.
        assert!(NetworkPolicy::validate(&["http://127.0.0.1:8080".into()], vec![]).is_err());
        assert!(NetworkPolicy::validate(&["http://169.254.169.254".into()], vec![]).is_err());

        // Secret header for an origin not in allowed_origins is rejected.
        assert!(
            NetworkPolicy::validate(
                &["https://news.ycombinator.com".into()],
                vec![SecretHeader {
                    origin: Origin::try_from("https://api.example.com".to_owned()).unwrap(),
                    header: "Authorization".into(),
                    secret: "ocr-key".into(),
                    prefix: "Bearer ".into(),
                }],
            )
            .is_err()
        );

        // Forbidden headers like Host / Cookie are rejected.
        assert!(
            NetworkPolicy::validate(
                &["https://api.example.com".into()],
                vec![SecretHeader {
                    origin: Origin::try_from("https://api.example.com".to_owned()).unwrap(),
                    header: "Cookie".into(),
                    secret: "ocr-key".into(),
                    prefix: String::new(),
                }],
            )
            .is_err()
        );
    }

    #[test]
    fn injects_vault_secret_only_on_exact_origin_and_strips_on_cross_origin_redirect() {
        let policy = NetworkPolicy::validate(
            &["https://api.example.com".into(), "https://cdn.example.org".into()],
            vec![SecretHeader {
                origin: Origin::try_from("https://api.example.com".to_owned()).unwrap(),
                header: "Authorization".into(),
                secret: "ocr-key".into(),
                prefix: "Bearer ".into(),
            }],
        )
        .unwrap();

        let transport = FakeTransport::new(vec![
            TransportReply {
                status: 302,
                headers: BTreeMap::new(),
                location: Some("https://cdn.example.org/result.bin".into()),
                body: Vec::new(),
                truncated: false,
            },
            TransportReply {
                status: 200,
                headers: BTreeMap::from([("content-type".into(), "application/octet-stream".into())]),
                location: None,
                body: vec![0xff, 0xfe, 0x00, 0x01],
                truncated: false,
            },
        ]);

        let mut container_headers = BTreeMap::new();
        container_headers.insert("Authorization".into(), "Bearer spoofed".into());
        container_headers.insert("Accept".into(), "application/json".into());

        let resp = execute_wire_request(
            &policy,
            &transport,
            &|name| {
                assert_eq!(name, "ocr-key");
                Ok("super-secret-token".into())
            },
            &|_| Ok(()),
            WireRequest {
                id: "1".into(),
                method: "POST".into(),
                url: "https://api.example.com/v1/ocr".into(),
                headers: container_headers,
                body: Some(r#"{"image":"..."}"#.into()),
                body_base64: None,
            },
            Instant::now() + Duration::from_secs(10),
            None,
            None,
        );
        assert!(resp.ok, "{resp:?}");
        assert_eq!(resp.status, Some(200));
        assert!(resp.body.is_none());
        assert_eq!(resp.body_base64.as_deref(), Some("//4AAQ=="));

        let seen = transport.seen_headers.borrow();
        assert_eq!(seen.len(), 2);
        // Hop 1 (exact origin): host injected real vault token, overwriting spoofed header.
        assert_eq!(seen[0].1.get("authorization").unwrap(), "Bearer super-secret-token");
        assert_eq!(seen[0].1.get("accept").unwrap(), "application/json");
        // Hop 2 (different allowed origin): vault secret NOT sent to cdn.example.org!
        assert!(seen[1].1.get("authorization").is_none());
    }

    #[test]
    fn refuses_disallowed_origin_and_private_dns_resolution() {
        let policy = NetworkPolicy::validate(&["https://api.example.com".into()], vec![]).unwrap();
        let transport = FakeTransport::new(vec![]);
        let resp = execute_wire_request(
            &policy,
            &transport,
            &|_| Ok(String::new()),
            &|_| Ok(()),
            WireRequest {
                id: "1".into(),
                method: "GET".into(),
                url: "https://evil.example.net/steal".into(),
                headers: BTreeMap::new(),
                body: None,
                body_base64: None,
            },
            Instant::now() + Duration::from_secs(10),
            None,
            None,
        );
        assert!(!resp.ok);
        assert!(
            resp.error
                .as_deref()
                .unwrap()
                .contains("not in this lambda's allowed_origins")
        );

        let mut private_dns = FakeTransport::new(vec![]);
        private_dns.addrs = vec!["169.254.169.254:443".parse().unwrap()];
        let resp = execute_wire_request(
            &policy,
            &private_dns,
            &|_| Ok(String::new()),
            &|_| Ok(()),
            WireRequest {
                id: "2".into(),
                method: "GET".into(),
                url: "https://api.example.com/latest".into(),
                headers: BTreeMap::new(),
                body: None,
                body_base64: None,
            },
            Instant::now() + Duration::from_secs(10),
            None,
            None,
        );
        assert!(!resp.ok);
        assert!(resp.error.as_deref().unwrap().contains("public unicast"));
    }

    #[test]
    fn revalidates_origin_grant_before_and_after_request_and_enforces_mailbox_safety() {
        let policy = NetworkPolicy::validate(&["https://api.example.com".into()], vec![]).unwrap();
        let transport = FakeTransport::new(vec![]);

        // Revoked WebOrigin grant fails closed before hitting the transport.
        let revoked = execute_wire_request(
            &policy,
            &transport,
            &|_| Ok(String::new()),
            &|_| {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Origin access for https://api.example.com is no longer active.",
                ))
            },
            WireRequest {
                id: "3".into(),
                method: "GET".into(),
                url: "https://api.example.com/v1/feed".into(),
                headers: BTreeMap::new(),
                body: None,
                body_base64: None,
            },
            Instant::now() + Duration::from_secs(10),
            None,
            None,
        );
        assert!(!revoked.ok);
        assert!(revoked.error.as_deref().unwrap().contains("no longer active"));
        assert!(transport.seen_headers.borrow().is_empty());

        // Symlink refusal in read_regular_bounded, hard request cap + abort in process_request_file.
        let dir = std::env::temp_dir().join(format!("control-http-broker-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let res_dir = dir.join("res");
        fs::create_dir_all(&res_dir).unwrap();
        let req_file = dir.join("req.json");
        fs::write(
            &req_file,
            br#"{"id":"1","method":"GET","url":"https://api.example.com"}"#,
        )
        .unwrap();
        let link = dir.join("req-sym.json");
        std::os::unix::fs::symlink(&req_file, &link).unwrap();
        assert!(read_regular_bounded(&link, MAX_REQUEST_FILE_BYTES).is_err());
        assert!(read_regular_bounded(&req_file, MAX_REQUEST_FILE_BYTES).is_ok());

        // Exceeding MAX_REQUESTS_PER_RUN writes at most one final error response and returns abort=true.
        let mut processed = MAX_REQUESTS_PER_RUN;
        let mut seen_ids = HashSet::new();
        let mut last_invalid = None;
        let mut response_seq = 0u64;
        fs::write(
            &req_file,
            b"{\"id\":\"over-limit\",\"method\":\"GET\",\"url\":\"https://api.example.com\"}\n",
        )
        .unwrap();
        let should_abort = process_request_file(
            &req_file,
            &res_dir,
            &policy,
            &transport,
            &|_| Ok(String::new()),
            &|_| Ok(()),
            Instant::now() + Duration::from_secs(10),
            None,
            None,
            &mut processed,
            &mut seen_ids,
            &mut last_invalid,
            &mut response_seq,
        );
        assert!(should_abort);
        let written: Vec<_> = fs::read_dir(&res_dir).unwrap().flatten().collect();
        assert_eq!(written.len(), 1);
        assert!(res_dir.join("res-over-limit.json").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancellation_stops_redirect_chain_and_broker_abort_preserves_external_cancel() {
        let policy = NetworkPolicy::validate(&["https://api.example.com".into()], vec![]).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        struct CancellingTransport {
            cancel: Arc<AtomicBool>,
            calls: RefCell<usize>,
        }
        impl HttpTransport for CancellingTransport {
            fn resolve(&self, _url: &Url) -> io::Result<Vec<SocketAddr>> {
                Ok(vec!["93.184.216.34:443".parse().unwrap()])
            }
            fn send(
                &self,
                _method: &Method,
                _url: &Url,
                _resolved: &[SocketAddr],
                _headers: &HeaderMap,
                _body: Option<Vec<u8>>,
                _timeout: Duration,
            ) -> io::Result<TransportReply> {
                *self.calls.borrow_mut() += 1;
                // Simulate external cancellation arriving during hop 1.
                self.cancel.store(true, Ordering::Release);
                Ok(TransportReply {
                    status: 302,
                    headers: BTreeMap::new(),
                    location: Some("https://api.example.com/hop-2".into()),
                    body: Vec::new(),
                    truncated: false,
                })
            }
        }
        let transport = CancellingTransport {
            cancel: Arc::clone(&cancel),
            calls: RefCell::new(0),
        };
        let resp = execute_wire_request(
            &policy,
            &transport,
            &|_| Ok(String::new()),
            &|_| Ok(()),
            WireRequest {
                id: "c1".into(),
                method: "GET".into(),
                url: "https://api.example.com/hop-1".into(),
                headers: BTreeMap::new(),
                body: None,
                body_base64: None,
            },
            Instant::now() + Duration::from_secs(10),
            None,
            Some(&cancel),
        );
        assert!(!resp.ok);
        assert!(resp.error.as_deref().unwrap().contains("cancelled"));
        assert_eq!(*transport.calls.borrow(), 1, "redirect hop 2 must never execute");

        // Broker-triggered abort (oversized request file) sets broker_abort WITHOUT mutating external cancel.
        let external_cancel = Arc::new(AtomicBool::new(false));
        let broker = HttpBroker::start(
            &crate::test_support::threads(),
            None,
            policy,
            Instant::now() + Duration::from_secs(5),
            &format!("cancel-sep-{}", std::process::id()),
            Some(Arc::clone(&external_cancel)),
        )
        .unwrap();
        let broker_abort = broker.abort_flag();
        fs::write(broker.host_req_file(), vec![b'x'; MAX_REQUEST_FILE_BYTES + 1]).unwrap();
        let wait_until = Instant::now() + Duration::from_secs(2);
        while !broker_abort.load(Ordering::Acquire) && Instant::now() < wait_until {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            broker_abort.load(Ordering::Acquire),
            "broker must raise its own abort flag"
        );
        assert!(
            !external_cancel.load(Ordering::Acquire),
            "broker violation must never mutate external workflow cancel flag"
        );
    }
}
