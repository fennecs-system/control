//! Where the clients find the server. The address is parsed once here; the rest
//! of the client takes a [`ServerAddress`], never a URL string.
//!
//! Plain HTTP is only representable for loopback or explicitly opted-in private
//! same-network (LAN / Tailscale CGNAT / `.local` mDNS) hosts. Public-internet
//! hosts always require `https`: the operator credential never crosses the
//! public internet in clear.
use reqwest::Url;
use std::{
    fmt, io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
};

/// Environment variable naming the server for clients: an origin such as
/// `https://desktop.example.ts.net` or (with `CONTROL_ALLOW_LAN=1`) a private
/// same-network address such as `http://192.168.1.50:8080`.
pub const ENVIRONMENT: &str = "CONTROL_SERVER";
/// Opt-in environment variable permitting plain HTTP to private LAN / `.local`
/// / Tailscale CGNAT hosts (never public internet addresses).
pub const ALLOW_LAN_ENV: &str = "CONTROL_ALLOW_LAN";
/// File in the personal configuration directory holding the same origin.
pub const CONFIG_FILE: &str = "server-address";

/// A server origin the clients may send the operator credential to. Plain HTTP
/// to a public internet host is unrepresentable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerAddress {
    /// Plain HTTP to this machine; `localhost` is pinned to 127.0.0.1 because
    /// the name may resolve to `::1`, where another program can listen.
    Loopback(SocketAddr),
    /// Plain HTTP to an explicitly opted-in private LAN / Tailscale / `.local`
    /// host on the same network.
    Lan { host: Host, port: u16 },
    /// HTTPS to any host, verified against the platform's web roots.
    Tls { host: Host, port: u16 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Host {
    Ip(IpAddr),
    /// A DNS name as the URL parser normalised it (lower case, IDNA).
    Name(String),
}
impl Host {
    pub fn as_host_str(&self) -> String {
        match self {
            Self::Ip(IpAddr::V6(ip)) => format!("[{ip}]"),
            Self::Ip(IpAddr::V4(ip)) => ip.to_string(),
            Self::Name(name) => name.clone(),
        }
    }
    pub fn server_name(&self) -> String {
        match self {
            Self::Ip(ip) => ip.to_string(),
            Self::Name(name) => name.clone(),
        }
    }
}

/// Whether `ip` belongs to a private local network (RFC 1918, link-local,
/// IPv6 ULA, Tailscale/CGNAT `100.64.0.0/10`, or loopback).
pub fn is_private_lan_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_lan_v4(v4),
        IpAddr::V6(v6) => is_private_lan_v6(v6),
    }
}

fn is_private_lan_v4(v4: Ipv4Addr) -> bool {
    let [a, b, _, _] = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || (a == 100 && (64..=127).contains(&b))
}

fn is_private_lan_v6(v6: Ipv6Addr) -> bool {
    let first = v6.segments()[0];
    v6.is_loopback()
        || (first & 0xfe00) == 0xfc00 // Unique Local Address (fc00::/7)
        || (first & 0xffc0) == 0xfe80 // Link-local (fe80::/10)
}

/// Whether a host string (IP literal, `[ipv6]`, or `.local` mDNS hostname) is
/// strictly on a private local network.
pub fn is_private_lan_host(host: &str) -> bool {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return is_private_lan_ip(ip);
    }
    let lower = bare.to_ascii_lowercase();
    lower == "localhost" || (lower.ends_with(".local") && lower.len() > ".local".len() && !lower.contains(".."))
}

#[derive(Debug, PartialEq, Eq)]
pub enum AddressError {
    Unparseable,
    /// User info, a path, query or fragment: an origin is scheme, host and port only.
    NotAnOrigin,
    UnsupportedScheme,
    /// `http` to anything outside loopback (or private LAN when opted in) would
    /// send the operator credential in clear.
    PlainHttpOffLoopback,
}
impl fmt::Display for AddressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unparseable => "Invalid server address; use an origin such as https://host or http://127.0.0.1:8080.",
            Self::NotAnOrigin => {
                "A server address is scheme, host and port only: no credentials, path, query or fragment."
            }
            Self::UnsupportedScheme => "A server address must use http (loopback or opt-in LAN) or https.",
            Self::PlainHttpOffLoopback => {
                "Plain http is only allowed to loopback (or a private LAN address with --allow-lan / CONTROL_ALLOW_LAN=1); use https for another host."
            }
        })
    }
}
impl std::error::Error for AddressError {}

impl std::str::FromStr for ServerAddress {
    type Err = AddressError;
    fn from_str(value: &str) -> Result<Self, AddressError> {
        Self::parse_with_lan(value, false)
    }
}

impl fmt::Display for ServerAddress {
    /// The origin, without a trailing slash.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Loopback(socket) => write!(f, "http://{socket}"),
            Self::Lan { host, port } => write!(f, "http://{}:{port}", host.as_host_str()),
            Self::Tls { host, port } => write!(f, "https://{}:{port}", host.as_host_str()),
        }
    }
}

impl ServerAddress {
    /// Parse a server origin; when `allow_lan` is true, plain `http://` is also
    /// permitted for strictly private LAN / Tailscale CGNAT / `.local` hosts.
    pub fn parse_with_lan(value: &str, allow_lan: bool) -> Result<Self, AddressError> {
        let url = Url::parse(value.trim()).map_err(|_| AddressError::Unparseable)?;
        if url.username() != ""
            || url.password().is_some()
            || url.path() != "/"
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(AddressError::NotAnOrigin);
        }
        let name = url.host_str().ok_or(AddressError::Unparseable)?;
        let ip = name
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .ok();
        let port = url.port_or_known_default().ok_or(AddressError::UnsupportedScheme)?;
        match url.scheme() {
            "http" => match (ip, name) {
                (Some(ip), _) if ip.is_loopback() => Ok(Self::Loopback(SocketAddr::new(ip, port))),
                (None, "localhost") => Ok(Self::Loopback(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port))),
                (Some(ip), _) if allow_lan && is_private_lan_ip(ip) => Ok(Self::Lan {
                    host: Host::Ip(ip),
                    port,
                }),
                (None, name) if allow_lan && is_private_lan_host(name) => Ok(Self::Lan {
                    host: Host::Name(name.into()),
                    port,
                }),
                _ => Err(AddressError::PlainHttpOffLoopback),
            },
            "https" => Ok(Self::Tls {
                host: ip.map_or_else(|| Host::Name(name.into()), Host::Ip),
                port,
            }),
            _ => Err(AddressError::UnsupportedScheme),
        }
    }
    /// The origin as a URL for the HTTP client; built from the parsed parts, so
    /// it cannot carry anything the parser rejected.
    pub fn origin(&self) -> Url {
        Url::parse(&format!("{self}/")).expect("a parsed server address is a valid origin")
    }
    /// The HTTP `Host` header value for this server.
    pub fn host_header(&self) -> String {
        match self {
            Self::Loopback(socket) => socket.to_string(),
            Self::Lan { host, port } | Self::Tls { host, port } => format!("{}:{port}", host.as_host_str()),
        }
    }
    /// The socket the raw loopback event stream dials; `None` off loopback.
    pub fn loopback(&self) -> Option<SocketAddr> {
        match self {
            Self::Loopback(socket) => Some(*socket),
            Self::Lan { .. } | Self::Tls { .. } => None,
        }
    }
    /// Whether `CONTROL_ALLOW_LAN` is explicitly opted in via environment.
    pub fn lan_env_enabled() -> bool {
        std::env::var(ALLOW_LAN_ENV)
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes" | "on"))
    }
    /// The configured server: `flag`, else [`ENVIRONMENT`], else [`CONFIG_FILE`]
    /// in the personal configuration directory, else the local server's own
    /// address (`CONTROL_ADDR`, default 127.0.0.1:8080).
    pub fn resolve(flag: Option<&str>) -> io::Result<Self> {
        Self::resolve_with_lan(flag, Self::lan_env_enabled())
    }
    /// [`resolve`](Self::resolve) with an explicit LAN plain-HTTP opt-in flag.
    pub fn resolve_with_lan(flag: Option<&str>, allow_lan: bool) -> io::Result<Self> {
        let environment = std::env::var(ENVIRONMENT).ok();
        let file = configured_file()?;
        select_with_lan(
            flag,
            environment.as_deref(),
            file.as_deref(),
            &control_config::server_url(),
            allow_lan || Self::lan_env_enabled(),
        )
        .map_err(io::Error::other)
    }
    /// [`resolve`](Self::resolve) for clients without a `--server` flag.
    pub fn configured() -> io::Result<Self> {
        Self::resolve(None)
    }
}

/// Precedence, kept pure so it is tested without environment or files. The
/// first source present wins; an invalid one is an error, never skipped, so a
/// typo cannot silently send the credential somewhere else.
#[cfg(test)]
pub(crate) fn select(
    flag: Option<&str>,
    environment: Option<&str>,
    file: Option<&str>,
    default: &str,
) -> Result<ServerAddress, AddressError> {
    select_with_lan(flag, environment, file, default, false)
}

pub(crate) fn select_with_lan(
    flag: Option<&str>,
    environment: Option<&str>,
    file: Option<&str>,
    default: &str,
    allow_lan: bool,
) -> Result<ServerAddress, AddressError> {
    let raw = [flag, environment, file]
        .into_iter()
        .flatten()
        .find(|value| !value.trim().is_empty())
        .unwrap_or(default);
    ServerAddress::parse_with_lan(raw, allow_lan)
}

fn configured_file() -> io::Result<Option<String>> {
    let Ok(directory) = control_config::directory() else {
        return Ok(None);
    };
    match control_config::read_regular(&directory.join(CONFIG_FILE), 1024, false) {
        Ok(bytes) => String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| io::Error::other("The server-address file must be UTF-8.")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(io::Error::other(
            "The server-address configuration file must be a small regular file.",
        )),
    }
}
