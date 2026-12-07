//! Standalone local Web frontend (`control web --server ORIGIN`).
//!
//! Runs a loopback-only HTTP server on the client machine that serves the
//! Control Web UI in your local browser while authenticating every request to
//! a remote Control backend (same-network LAN HTTP or verified HTTPS) and
//! relaying live SSE `/events` streams.
use control_client::{Hive, ServerAddress, address::Host};
use control_effect::spawn::{Kind, Spawner};
use reqwest::{
    Method,
    blocking::Client,
    header::{AUTHORIZATION, COOKIE, HeaderMap, HeaderName, HeaderValue},
};
use std::{
    io::{self, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

const MAX_HEADER: usize = 65_536;
const MAX_BODY: usize = 8 * 1024 * 1024;

/// Configuration for the standalone local Web frontend.
#[derive(Clone, Debug)]
pub struct Config {
    pub listen: SocketAddr,
    pub remote: ServerAddress,
    pub token: String,
}

impl Config {
    /// Load the local operator token and build a validated loopback listener
    /// config targeting `remote`.
    pub fn load(listen: &str, remote: ServerAddress) -> io::Result<Self> {
        let listen: SocketAddr = listen
            .parse()
            .map_err(|_| io::Error::other(format!("--listen must be a loopback IP:port, got {listen:?}")))?;
        if !listen.ip().is_loopback() {
            return Err(io::Error::other(
                "The local web frontend listens only on loopback (e.g. 127.0.0.1:8081).",
            ));
        }
        let token = Hive::load_operator_token()?;
        Ok(Self { listen, remote, token })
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
    let mut content_length: usize = 0;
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
        } else if name.eq_ignore_ascii_case("content-length") {
            content_length = value.parse().unwrap_or(usize::MAX);
        } else if name.eq_ignore_ascii_case("cookie") {
            for part in value.split(';').map(str::trim).filter(|c| !c.is_empty()) {
                if !part.starts_with("control_operator=") {
                    browser_cookies.push(part);
                }
            }
        } else if matches!(
            name.to_ascii_lowercase().as_str(),
            "accept" | "content-type" | "mcp-protocol-version" | "last-event-id"
        ) {
            forward_headers.push((name, value));
        }
    }

    if !is_loopback_host(host) || origin.is_some_and(|v| v != format!("http://{host}") && v != "null") {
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

    if content_length > MAX_BODY {
        let _ = control_http::respond(
            &mut stream,
            "413 Payload Too Large",
            "text/plain",
            b"Request body too large\n",
            "",
            control_http::Policy::Page,
        );
        return Ok(());
    }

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
    if origin.is_some()
        && let Ok(hv) = HeaderValue::from_str(&config.remote.to_string())
    {
        headers.insert(HeaderName::from_static("origin"), hv);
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
            // Never leak the remote operator cookie into local browser storage if the remote sends one.
            if lower == "set-cookie" && val.starts_with("control_operator=") {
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
