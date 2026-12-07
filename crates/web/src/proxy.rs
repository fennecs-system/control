//! Standalone local Web frontend (`control web --server ORIGIN`).
//!
//! Runs a loopback-only HTTP server on the client machine that proxies the
//! Control Web UI in your local browser while authenticating privileged
//! requests to a remote Control backend serving HTML routes (same-network LAN
//! HTTP without `--headless`, or verified HTTPS) and relaying live SSE `/events`
//! streams.
//!
//! Trust boundary:
//! - Every privileged request (HTTP and SSE `/events`) requires a local
//!   browser operator session (`control_web_session`, `HttpOnly; SameSite=Strict`)
//!   minted via the proxy's single-use `/unlock/<token>` link.
//! - Opaque browser origins (`Origin: null`) are accepted ONLY for sealed
//!   artifact reads (`GET /dm/<chat>/artifacts/render/<64-hex>/<output>/<file>`),
//!   are forwarded with `Origin: null` verbatim (never rewritten to the backend's
//!   origin), and never receive the remote operator credential.
use control_client::{Hive, ServerAddress, address::Host};
use control_effect::spawn::{Kind, Spawner};
use reqwest::{
    Method,
    blocking::Client,
    header::{AUTHORIZATION, COOKIE, HeaderMap, HeaderName, HeaderValue},
};
use std::{
    fs::File,
    io::{self, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

const MAX_HEADER: usize = 65_536;
const MAX_BODY: usize = 8 * 1024 * 1024;
const LOCAL_COOKIE_NAME: &str = "control_web_session";
const ARTIFACT_RENDER_ROUTE: &str = "/artifacts/render/";

fn random_hex_token() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.bytes().zip(b.bytes()).fold(0u8, |diff, (x, y)| diff | (x ^ y)) == 0
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn valid_hex_token(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Whether a request targets a sealed artifact render read
/// (`GET /dm/<chat>/artifacts/render/<64-hex-seal>/<output>/<file>`).
/// Such pages run in a sandboxed opaque origin (`Origin: null`, no cookies)
/// and are authenticated by the backend solely via the HMAC seal in the path.
pub(crate) fn is_sealed_artifact_read(method: &str, target: &str) -> bool {
    if method != "GET" {
        return false;
    }
    let path = target.split_once('?').map_or(target, |(p, _)| p);
    let Some((chat, rest)) = path
        .strip_prefix("/dm/")
        .and_then(|s| s.split_once(ARTIFACT_RENDER_ROUTE))
    else {
        return false;
    };
    let mut parts = rest.splitn(3, '/');
    let (Some(seal), Some(output), Some(file)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    valid_id(chat)
        && valid_hex_token(seal)
        && valid_id(output)
        && !file.is_empty()
        && !file.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..")
}

/// Local browser operator session state for one running `control web` instance.
#[derive(Debug)]
pub struct LocalAuth {
    session: String,
    unlock: Mutex<Option<String>>,
}

impl LocalAuth {
    /// Generates a fresh in-memory local session cookie and a single-use unlock token.
    pub fn generate() -> io::Result<Self> {
        Ok(Self {
            session: random_hex_token()?,
            unlock: Mutex::new(Some(random_hex_token()?)),
        })
    }

    #[cfg(test)]
    pub(crate) fn fixed(session: &str, unlock: &str) -> Self {
        Self {
            session: session.to_owned(),
            unlock: Mutex::new(Some(unlock.to_owned())),
        }
    }

    /// Returns the single-use unlock token if not yet redeemed.
    pub fn unlock_token(&self) -> Option<String> {
        self.unlock.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn authorized(&self, cookie_value: Option<&str>) -> bool {
        cookie_value.is_some_and(|v| constant_time_eq(v, &self.session))
    }

    fn redeem_unlock(&self, candidate: &str) -> bool {
        if !valid_hex_token(candidate) {
            return false;
        }
        let mut guard = self.unlock.lock().unwrap_or_else(|e| e.into_inner());
        let matches = guard
            .as_deref()
            .is_some_and(|expected| constant_time_eq(candidate, expected));
        if matches {
            *guard = None;
        }
        matches
    }
}

/// Configuration for the standalone local Web frontend.
#[derive(Clone, Debug)]
pub struct Config {
    pub listen: SocketAddr,
    pub remote: ServerAddress,
    pub token: String,
    pub auth: Arc<LocalAuth>,
}

impl Config {
    /// Load the per-origin operator token for `remote`, generate a local
    /// browser session gate, and build a validated loopback listener config.
    pub fn load(listen: &str, remote: ServerAddress) -> io::Result<Self> {
        let listen: SocketAddr = listen
            .parse()
            .map_err(|_| io::Error::other(format!("--listen must be a loopback IP:port, got {listen:?}")))?;
        if !listen.ip().is_loopback() {
            return Err(io::Error::other(
                "The local web frontend listens only on loopback (e.g. 127.0.0.1:8081).",
            ));
        }
        let token = Hive::load_operator_token_for(&remote)?;
        let auth = Arc::new(LocalAuth::generate()?);
        Ok(Self {
            listen,
            remote,
            token,
            auth,
        })
    }
}

/// Runs the local Web frontend until the process exits or the listener fails.
pub fn serve(spawner: &Spawner, config: Config) -> io::Result<()> {
    let listener = TcpListener::bind(config.listen).map_err(|error| {
        if error.kind() == io::ErrorKind::AddrInUse {
            io::Error::other(format!(
                "{} is already in use. Choose another address with --listen 127.0.0.1:8082.",
                config.listen
            ))
        } else {
            error
        }
    })?;
    let client = Arc::new(build_client(&config.remote)?);
    let config = Arc::new(config);
    println!("control web · http://{} -> {}", config.listen, config.remote);
    if let Some(unlock) = config.auth.unlock_token() {
        println!(
            "Open once in your browser to sign in: http://{}/unlock/{unlock}",
            config.listen
        );
    }
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                let client = client.clone();
                let config = config.clone();
                let _ = spawner.spawn(Kind::Job, Some("control-web-proxy".into()), move || {
                    let _ = handle_connection(stream, &client, &config);
                });
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

fn build_client(remote: &ServerAddress) -> io::Result<Client> {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .https_only(matches!(remote, ServerAddress::Tls { .. }))
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| io::Error::other(format!("Cannot build remote web client: {e}")))
}

fn is_loopback_host(host: &str) -> bool {
    ["127.0.0.1", "localhost", "[::1]"].iter().any(|name| {
        host == *name
            || host
                .strip_prefix(name)
                .is_some_and(|rest| rest.starts_with(':') && rest[1..].parse::<u16>().is_ok())
    })
}

fn read_head(stream: &mut TcpStream, data: &mut Vec<u8>, deadline: Instant) -> Option<usize> {
    let mut buf = [0u8; 4096];
    let mut scanned = 0usize;
    loop {
        let start = scanned.saturating_sub(3);
        if let Some(pos) = data[start..].windows(4).position(|w| w == b"\r\n\r\n") {
            return Some(start + pos + 4);
        }
        scanned = data.len();
        let left = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())?;
        let _ = stream.set_read_timeout(Some(left.min(Duration::from_secs(3))));
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => return None,
            Ok(n) => data.extend_from_slice(&buf[..n]),
        }
        if data.len() > MAX_HEADER {
            return None;
        }
    }
}

enum BodyLength {
    Length(usize),
    Chunked,
    Invalid,
}

fn parse_body_length(head: &str) -> BodyLength {
    let mut has_te = false;
    let mut lengths: Vec<&str> = Vec::new();
    for line in head.lines().skip(1) {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let (name, value) = (name.trim(), value.trim());
        if name.eq_ignore_ascii_case("transfer-encoding") {
            has_te = true;
        } else if name.eq_ignore_ascii_case("content-length") {
            lengths.push(value);
        }
    }
    if has_te {
        return BodyLength::Chunked;
    }
    match lengths.as_slice() {
        [] => BodyLength::Length(0),
        [first, rest @ ..] if rest.iter().all(|v| v == first) && first.bytes().all(|b| b.is_ascii_digit()) => {
            first.parse().map_or(BodyLength::Invalid, BodyLength::Length)
        }
        _ => BodyLength::Invalid,
    }
}

fn respond_denied(stream: &mut TcpStream, reason: &str) {
    let detail = if reason.is_empty() {
        String::new()
    } else {
        format!("<p>{}</p>", crate::html::escape(reason))
    };
    let body = format!(
        "<!doctype html><html lang='en'><head><meta charset='utf-8'><meta name='color-scheme' content='dark'><meta name='darkreader-lock'><title>Control / operator access</title></head><body><h1>Operator access required</h1>{detail}<p>Open the single-use sign-in link printed by <code>control web</code>.</p></body></html>"
    );
    let _ = control_http::respond(
        stream,
        "401 Unauthorized",
        "text/html; charset=utf-8",
        body.as_bytes(),
        "",
        control_http::Policy::Access,
    );
}

/// Handles one local browser TCP connection against the configured remote backend.
pub(crate) fn handle_connection(mut stream: TcpStream, client: &Client, config: &Config) -> io::Result<()> {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut data = Vec::new();
    let Some(header_end) = read_head(&mut stream, &mut data, deadline) else {
        return Ok(());
    };
    let head = String::from_utf8_lossy(&data[..header_end]).into_owned();
    let mut first = head.lines().next().unwrap_or("").split_whitespace();
    let method_str = first.next().unwrap_or("");
    let target = first.next().unwrap_or("/");
    if !target.starts_with('/') {
        let _ = control_http::respond(
            &mut stream,
            "400 Bad Request",
            "text/plain",
            b"Invalid target\n",
            "",
            control_http::Policy::Page,
        );
        return Ok(());
    }

    let mut host = "";
    let mut origin: Option<&str> = None;
    let mut local_session_cookie: Option<&str> = None;
    let mut forward_headers: Vec<(&str, &str)> = Vec::new();
    let mut browser_cookies: Vec<&str> = Vec::new();

    for line in head.lines().skip(1) {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let (name, value) = (name.trim(), value.trim());
        if name.eq_ignore_ascii_case("host") {
            host = value;
        } else if name.eq_ignore_ascii_case("origin") {
            origin = Some(value);
        } else if name.eq_ignore_ascii_case("cookie") {
            for part in value.split(';').map(str::trim).filter(|c| !c.is_empty()) {
                if let Some((cookie_name, cookie_val)) = part.split_once('=') {
                    let cookie_name = cookie_name.trim();
                    if cookie_name == LOCAL_COOKIE_NAME {
                        local_session_cookie = Some(cookie_val.trim());
                        continue;
                    }
                    if cookie_name == "control_operator" {
                        continue;
                    }
                }
                browser_cookies.push(part);
            }
        } else if matches!(
            name.to_ascii_lowercase().as_str(),
            "accept" | "content-type" | "mcp-protocol-version" | "last-event-id"
        ) {
            forward_headers.push((name, value));
        }
    }

    let sealed_read = is_sealed_artifact_read(method_str, target);
    let expected_origin = format!("http://{host}");
    let origin_allowed = match origin {
        None => true,
        Some(v) if v == expected_origin => true,
        // Match the backend's trust boundary: opaque origins (`Origin: null`)
        // are allowed ONLY for sealed artifact reads, never for privileged requests.
        Some("null") => sealed_read,
        Some(_) => false,
    };
    if !is_loopback_host(host) || !origin_allowed {
        let _ = control_http::respond(
            &mut stream,
            "403 Forbidden",
            "text/plain",
            b"Forbidden\n",
            "",
            control_http::Policy::Page,
        );
        return Ok(());
    }

    // Local liveness check (never touches backend or credentials).
    if method_str == "GET" && target == "/health" {
        let _ = control_http::respond(
            &mut stream,
            "200 OK",
            "text/plain",
            b"Control web frontend is running.",
            "",
            control_http::Policy::Access,
        );
        return Ok(());
    }

    // Local single-use browser unlock route for the proxy itself.
    if method_str == "GET"
        && let Some(rest) = target.strip_prefix("/unlock/")
    {
        let path_token = rest.split_once('?').map_or(rest, |(p, _)| p);
        if config.auth.redeem_unlock(path_token) {
            let _ = control_http::respond(
                &mut stream,
                "303 See Other",
                "text/plain",
                b"",
                &format!(
                    "Location: /\r\nSet-Cookie: {LOCAL_COOKIE_NAME}={}; Path=/; HttpOnly; SameSite=Strict\r\n",
                    config.auth.session
                ),
                control_http::Policy::Access,
            );
        } else if config.auth.authorized(local_session_cookie) {
            let _ = control_http::respond(
                &mut stream,
                "303 See Other",
                "text/plain",
                b"",
                "Location: /\r\n",
                control_http::Policy::Access,
            );
        } else {
            respond_denied(
                &mut stream,
                "This sign-in link was already used or has expired. Restart control web for a new link.",
            );
        }
        return Ok(());
    }

    // Require a valid local operator session for every privileged request.
    // Sealed artifact reads are explicitly unauthenticated (backend verifies the HMAC seal).
    let locally_authorized = config.auth.authorized(local_session_cookie);
    if !sealed_read && !locally_authorized {
        respond_denied(&mut stream, "");
        return Ok(());
    }

    let content_length = match parse_body_length(&head) {
        BodyLength::Length(n) if n <= MAX_BODY => n,
        BodyLength::Length(_) => {
            let _ = control_http::respond(
                &mut stream,
                "413 Content Too Large",
                "text/plain",
                b"Request body too large\n",
                "",
                control_http::Policy::Page,
            );
            return Ok(());
        }
        BodyLength::Chunked => {
            let _ = control_http::respond(
                &mut stream,
                "411 Length Required",
                "text/plain",
                b"Send a fixed Content-Length.\n",
                "",
                control_http::Policy::Page,
            );
            return Ok(());
        }
        BodyLength::Invalid => {
            let _ = control_http::respond(
                &mut stream,
                "400 Bad Request",
                "text/plain",
                b"Invalid Content-Length.\n",
                "",
                control_http::Policy::Page,
            );
            return Ok(());
        }
    };

    if method_str == "GET" && target == "/events" {
        return relay_sse(&mut stream, config);
    }

    while data.len() < header_end + content_length {
        let left = match deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) {
            Some(d) => d,
            None => return Ok(()),
        };
        let _ = stream.set_read_timeout(Some(left.min(Duration::from_secs(3))));
        let mut buf = [0u8; 4096];
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => return Ok(()),
            Ok(n) => data.extend_from_slice(&buf[..n]),
        }
    }
    let body = data[header_end..header_end + content_length].to_vec();

    let method = match Method::from_bytes(method_str.as_bytes()) {
        Ok(m) => m,
        Err(_) => {
            let _ = control_http::respond(
                &mut stream,
                "405 Method Not Allowed",
                "text/plain",
                b"Unsupported method\n",
                "",
                control_http::Policy::Page,
            );
            return Ok(());
        }
    };

    let url = format!("{}{target}", config.remote);
    let mut headers = HeaderMap::new();
    if sealed_read {
        // Never attach operator credentials to a sealed artifact read, and
        // preserve opaque `Origin: null` verbatim so the backend enforces its
        // own sealed-origin rules.
        if let Some(raw_origin) = origin {
            let forwarded = if raw_origin == expected_origin {
                config.remote.to_string()
            } else {
                raw_origin.to_owned()
            };
            if let Ok(hv) = HeaderValue::from_str(&forwarded) {
                headers.insert(HeaderName::from_static("origin"), hv);
            }
        }
    } else {
        // Privileged request already verified `locally_authorized` and non-null same-origin.
        let mut cookie_value = format!("control_operator={}", config.token);
        for c in browser_cookies {
            cookie_value.push_str("; ");
            cookie_value.push_str(c);
        }
        if let Ok(mut hv) = HeaderValue::from_str(&cookie_value) {
            hv.set_sensitive(true);
            headers.insert(COOKIE, hv);
        }
        if let Ok(mut hv) = HeaderValue::from_str(&format!("Bearer {}", config.token)) {
            hv.set_sensitive(true);
            headers.insert(AUTHORIZATION, hv);
        }
        if origin == Some(expected_origin.as_str())
            && let Ok(hv) = HeaderValue::from_str(&config.remote.to_string())
        {
            headers.insert(HeaderName::from_static("origin"), hv);
        }
    }
    for (name, value) in forward_headers {
        if let (Ok(k), Ok(v)) = (HeaderName::from_bytes(name.as_bytes()), HeaderValue::from_str(value)) {
            headers.insert(k, v);
        }
    }

    let response = match client.request(method, &url).headers(headers).body(body).send() {
        Ok(resp) => resp,
        Err(err) => {
            let msg = format!("Remote Control backend ({}) unreachable: {err}\n", config.remote);
            let _ = control_http::respond(
                &mut stream,
                "502 Bad Gateway",
                "text/plain; charset=utf-8",
                msg.as_bytes(),
                "",
                control_http::Policy::Page,
            );
            return Ok(());
        }
    };

    let status = response.status();
    let reason = status.canonical_reason().unwrap_or("");
    let mut out_head = format!("HTTP/1.1 {} {reason}\r\n", status.as_u16());
    for (name, value) in response.headers() {
        let lower = name.as_str().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "connection" | "transfer-encoding" | "keep-alive" | "content-length"
        ) {
            continue;
        }
        if let Ok(val) = value.to_str() {
            // Never leak the remote operator cookie or let the remote overwrite the local session cookie.
            if lower == "set-cookie"
                && (val.starts_with("control_operator=") || val.starts_with(&format!("{LOCAL_COOKIE_NAME}=")))
            {
                continue;
            }
            out_head.push_str(&format!("{}: {val}\r\n", name.as_str()));
        }
    }
    let resp_body = response.bytes().unwrap_or_default();
    out_head.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        resp_body.len()
    ));
    let _ = stream.write_all(out_head.as_bytes());
    let _ = stream.write_all(&resp_body);
    let _ = stream.flush();
    Ok(())
}

fn tls_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let config =
                rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                    .with_safe_default_protocol_versions()
                    .expect("safe TLS versions")
                    .with_root_certificates(roots)
                    .with_no_client_auth();
            Arc::new(config)
        })
        .clone()
}

fn connect_remote_tcp(remote: &ServerAddress) -> io::Result<TcpStream> {
    match remote {
        ServerAddress::Loopback(socket) => TcpStream::connect_timeout(socket, Duration::from_secs(3)),
        ServerAddress::Lan { host, port } | ServerAddress::Tls { host, port } => match host {
            Host::Ip(ip) => TcpStream::connect_timeout(&SocketAddr::new(*ip, *port), Duration::from_secs(3)),
            Host::Name(name) => {
                let mut last = None;
                for addr in (name.as_str(), *port).to_socket_addrs()? {
                    match TcpStream::connect_timeout(&addr, Duration::from_secs(3)) {
                        Ok(s) => return Ok(s),
                        Err(e) => last = Some(e),
                    }
                }
                Err(last.unwrap_or_else(|| io::Error::new(io::ErrorKind::AddrNotAvailable, "No address resolved")))
            }
        },
    }
}

fn relay_sse(client_stream: &mut TcpStream, config: &Config) -> io::Result<()> {
    let request = format!(
        "GET /events HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nCookie: control_operator={}\r\nAccept: text/event-stream\r\nConnection: close\r\n\r\n",
        config.remote.host_header(),
        config.token,
        config.token
    );
    let remote_tcp = connect_remote_tcp(&config.remote)?;
    remote_tcp.set_nodelay(true)?;
    remote_tcp.set_read_timeout(Some(Duration::from_secs(30)))?;
    remote_tcp.set_write_timeout(Some(Duration::from_secs(5)))?;

    match &config.remote {
        ServerAddress::Loopback(_) | ServerAddress::Lan { .. } => pump_sse(remote_tcp, client_stream, &request),
        ServerAddress::Tls { host, .. } => {
            let server_name = rustls::pki_types::ServerName::try_from(host.server_name())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "Invalid TLS server name"))?;
            let tls = rustls::ClientConnection::new(tls_config(), server_name)
                .map_err(|e| io::Error::other(e.to_string()))?;
            pump_sse(rustls::StreamOwned::new(tls, remote_tcp), client_stream, &request)
        }
    }
}

fn pump_sse<R: Read + Write>(mut remote: R, client: &mut TcpStream, request: &str) -> io::Result<()> {
    remote.write_all(request.as_bytes())?;
    remote.flush()?;
    let mut buf = [0u8; 4096];
    loop {
        match remote.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                client.write_all(&buf[..n])?;
                client.flush()?;
            }
            Err(err) if matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                // Keep-alive comment so the local browser detects disconnects cleanly.
                client.write_all(b": ping\n\n")?;
                client.flush()?;
            }
            Err(_) => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests;
