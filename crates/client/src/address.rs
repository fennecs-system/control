//! Where the clients find the server. The address is parsed once here; the rest
//! of the client takes a [`ServerAddress`], never a URL string.
//!
//! The server itself stays loopback-only. A remote server is reached through a
//! TLS proxy the operator runs in front of it, so anything off this machine
//! must be `https`: the operator credential never crosses a network in clear.
use reqwest::Url;
use std::{
    fmt, io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
};

/// Environment variable naming the server for clients: an origin such as
/// `https://desktop.example.ts.net`. Unlike `CONTROL_ADDR` (the server's own
/// bind address) it may name another machine.
pub const ENVIRONMENT: &str = "CONTROL_SERVER";
/// File in the personal configuration directory holding the same origin.
pub const CONFIG_FILE: &str = "server-address";

/// A server origin the clients may send the operator credential to. Plain HTTP
/// is unrepresentable for anything but this machine's loopback interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerAddress {
    /// Plain HTTP to this machine; `localhost` is pinned to 127.0.0.1 because
    /// the name may resolve to `::1`, where another program can listen.
    Loopback(SocketAddr),
    /// HTTPS to any host, verified against the platform's web roots.
    Tls { host: Host, port: u16 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Host {
    Ip(IpAddr),
    /// A DNS name as the URL parser normalised it (lower case, IDNA).
    Name(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum AddressError {
    Unparseable,
    /// User info, a path, query or fragment: an origin is scheme, host and port only.
    NotAnOrigin,
    UnsupportedScheme,
    /// `http` to anything but loopback would send the operator credential in clear.
    PlainHttpOffLoopback,
}
impl fmt::Display for AddressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unparseable => "Invalid server address; use an origin such as https://host or http://127.0.0.1:8080.",
            Self::NotAnOrigin => {
                "A server address is scheme, host and port only: no credentials, path, query or fragment."
            }
            Self::UnsupportedScheme => "A server address must use http (loopback only) or https.",
            Self::PlainHttpOffLoopback => {
                "Plain http is only allowed to this machine's loopback address; use https for another host."
            }
        })
    }
}
impl std::error::Error for AddressError {}

impl std::str::FromStr for ServerAddress {
    type Err = AddressError;
    fn from_str(value: &str) -> Result<Self, AddressError> {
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
                _ => Err(AddressError::PlainHttpOffLoopback),
            },
            "https" => Ok(Self::Tls {
                host: ip.map_or_else(|| Host::Name(name.into()), Host::Ip),
                port,
            }),
            _ => Err(AddressError::UnsupportedScheme),
        }
    }
}

impl fmt::Display for ServerAddress {
    /// The origin, without a trailing slash.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Loopback(socket) => write!(f, "http://{socket}"),
            Self::Tls {
                host: Host::Ip(IpAddr::V6(ip)),
                port,
            } => write!(f, "https://[{ip}]:{port}"),
            Self::Tls {
                host: Host::Ip(IpAddr::V4(ip)),
                port,
            } => write!(f, "https://{ip}:{port}"),
            Self::Tls {
                host: Host::Name(name),
                port,
            } => write!(f, "https://{name}:{port}"),
        }
    }
}

impl ServerAddress {
    /// The origin as a URL for the HTTP client; built from the parsed parts, so
    /// it cannot carry anything the parser rejected.
    pub fn origin(&self) -> Url {
        Url::parse(&format!("{self}/")).expect("a parsed server address is a valid origin")
    }
    /// The socket the raw loopback event stream dials; `None` off loopback.
    pub fn loopback(&self) -> Option<SocketAddr> {
        match self {
            Self::Loopback(socket) => Some(*socket),
            Self::Tls { .. } => None,
        }
    }
    /// The configured server: `flag`, else [`ENVIRONMENT`], else [`CONFIG_FILE`]
    /// in the personal configuration directory, else the local server's own
    /// address (`CONTROL_ADDR`, default 127.0.0.1:8080).
    pub fn resolve(flag: Option<&str>) -> io::Result<Self> {
        let environment = std::env::var(ENVIRONMENT).ok();
        let file = configured_file()?;
        select(
            flag,
            environment.as_deref(),
            file.as_deref(),
            &control_config::server_url(),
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
pub(crate) fn select(
    flag: Option<&str>,
    environment: Option<&str>,
    file: Option<&str>,
    default: &str,
) -> Result<ServerAddress, AddressError> {
    [flag, environment, file]
        .into_iter()
        .flatten()
        .find(|value| !value.trim().is_empty())
        .unwrap_or(default)
        .parse()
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
