//! Response serialization only. Routing, authorization and state remain in callers.
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use std::{
    borrow::Cow,
    io::{self, Write},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Policy {
    Page,
    Embedded,
    /// A chat page that runs the client but frames nothing (the DMs landing).
    Chat,
    /// A DM page: the client, its own panes (`/dm/{id}/transcript`,
    /// `/requests`) and exactly the preview origins in [`Frames`].
    Dm(Frames),
    /// A top-level page that runs the Rust/WASM client; never framed.
    Client,
    Restricted,
    RestrictedEmbedded,
    Access,
    Asset,
    ToolWindow,
    /// An agent-written file rendered in the Artifacts drawer. The `sandbox`
    /// directive gives it an opaque origin (no cookies, storage or DOM of
    /// Control, no top navigation, popups or forms) even when opened outside
    /// the frame. Its own files load and fetch only from [`Within`], readable
    /// cross-origin without credentials (see [`head`]); other subresources and
    /// connections only over https, never to the rest of Control.
    Artifact(Within),
}
impl Policy {
    pub fn csp(&self) -> Cow<'static, str> {
        Cow::Borrowed(match self {
            Self::Page => {
                "default-src 'self'; script-src 'none'; style-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'"
            }
            Self::Embedded => {
                "default-src 'self'; script-src 'none'; connect-src 'self'; style-src 'self'; form-action 'self'; frame-ancestors 'self'; base-uri 'none'"
            }
            Self::Chat => {
                "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self'; style-src 'self'; frame-src 'none'; form-action 'self'; frame-ancestors 'self'; base-uri 'none'"
            }
            Self::Client => {
                "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self'; style-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'"
            }
            Self::Restricted => {
                "default-src 'none'; style-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'"
            }
            Self::RestrictedEmbedded => {
                "default-src 'none'; style-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'self'"
            }
            Self::Access => "default-src 'none'; frame-ancestors 'none'",
            Self::Asset => "default-src 'none'; frame-ancestors 'self'",
            Self::ToolWindow => {
                "default-src 'none'; script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval'; style-src 'self'; connect-src 'self'; frame-ancestors 'self'; form-action 'none'; base-uri 'none'"
            }
            Self::Artifact(within) => {
                let w = &within.0;
                return Cow::Owned(format!(
                    "sandbox allow-scripts; default-src 'none'; script-src {w} 'unsafe-inline' https:; style-src {w} 'unsafe-inline' https:; img-src {w} data: blob: https:; font-src {w} data: https:; media-src {w} data: blob: https:; connect-src {w} https:; form-action 'none'; base-uri 'none'; frame-ancestors 'self'"
                ));
            }
            Self::Dm(frames) => {
                return Cow::Owned(format!(
                    "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self'; style-src 'self'; frame-src 'self'{}; form-action 'self'; frame-ancestors 'self'; base-uri 'none'",
                    frames.0.iter().map(|origin| format!(" {origin}")).collect::<String>()
                ));
            }
        })
    }
}

/// The exact origins a DM page may frame besides its own: each one
/// `http://HOST:PORT`, so a policy never holds a wildcard, a keyword or a
/// separator from the data it was built from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Frames(Vec<String>);
impl Frames {
    /// `origins` that have that shape; anything else is left out.
    pub fn new<'a>(origins: impl IntoIterator<Item = &'a str>) -> Self {
        Self(origins.into_iter().filter(|o| exact(o)).map(str::to_owned).collect())
    }
}
fn exact(origin: &str) -> bool {
    origin
        .strip_prefix("http://")
        .and_then(|rest| rest.split_once(':'))
        .is_some_and(|(host, port)| {
            !host.is_empty()
                && host
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
                && port.parse::<u16>().is_ok_and(|n| n != 0 && n.to_string() == port)
        })
}

/// The one place a rendered artifact may load its own files from:
/// `http://HOST[:PORT]/PATH/`, a loopback host as the browser named it and a
/// path of letters, digits, `-` and `/`. Anything else is refused, so the
/// policy never holds a wildcard, keyword, quote or separator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Within(String);
impl Within {
    pub fn new(host: &str, path: &str) -> Option<Self> {
        let (name, port) = match host.rsplit_once(':') {
            Some((name, port)) if !host.ends_with(']') => (name, Some(port)),
            _ => (host, None),
        };
        let name_ok = ["127.0.0.1", "localhost", "[::1]"].contains(&name);
        let port_ok = port.is_none_or(|port| port.parse::<u16>().is_ok_and(|n| n != 0 && n.to_string() == port));
        let path_ok = path.len() > 1
            && path.starts_with('/')
            && path.ends_with('/')
            && !path.contains("//")
            && path
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'/');
        (name_ok && port_ok && path_ok).then(|| Self(format!("http://{host}{path}")))
    }
}

/// Compatibility boundary for existing route handlers. Protocol types validate
/// all fields before the first byte is sent. Extra headers cannot override framing
/// or security headers. Duplicate Set-Cookie headers remain distinct.
pub fn respond(
    output: &mut impl Write,
    status: &str,
    mime: &str,
    body: &[u8],
    extra: &str,
    policy: Policy,
) -> io::Result<()> {
    let head = head(status, mime, body.len(), extra, policy)?;
    output.write_all(head.as_bytes())?;
    output.write_all(body)
}

/// The status line and headers [`respond`] writes before a body of `length`
/// bytes, for a caller that sends the body itself.
pub fn head(status: &str, mime: &str, length: usize, extra: &str, policy: Policy) -> io::Result<String> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "Invalid response headers");
    HeaderValue::from_str(status).map_err(|_| invalid())?;
    let status = StatusCode::from_bytes(status.split_ascii_whitespace().next().unwrap_or("").as_bytes())
        .map_err(|_| invalid())?;
    let mime = HeaderValue::from_str(mime).map_err(|_| invalid())?;
    let mut headers = HeaderMap::new();
    for line in extra.split("\r\n").filter(|line| !line.is_empty()) {
        let (name, value) = line.split_once(':').ok_or_else(invalid)?;
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| invalid())?;
        if [
            "content-length",
            "content-type",
            "connection",
            "transfer-encoding",
            "cache-control",
            "content-security-policy",
            "referrer-policy",
            "x-content-type-options",
        ]
        .contains(&name.as_str())
            || name.as_str().starts_with("access-control-")
        {
            return Err(invalid());
        }
        headers.append(name, HeaderValue::from_str(value.trim()).map_err(|_| invalid())?);
    }
    if matches!(status.as_u16(), 204 | 304) && length != 0 {
        return Err(invalid());
    }
    let mut head = format!(
        "HTTP/1.1 {} {}\r\n",
        status.as_u16(),
        status.canonical_reason().unwrap_or("")
    );
    if !matches!(status.as_u16(), 204 | 304) {
        head.push_str(&format!(
            "Content-Type: {}\r\nContent-Length: {}\r\n",
            mime.to_str().map_err(|_| invalid())?,
            length
        ));
    }
    head.push_str("Cache-Control: no-store\r\nConnection: close\r\nX-Content-Type-Options: nosniff\r\n");
    // An artifact's URL carries its read grant; its page sends it nowhere.
    head.push_str(if matches!(policy, Policy::Access | Policy::Artifact(_)) {
        "Referrer-Policy: no-referrer\r\n"
    } else {
        "Referrer-Policy: same-origin\r\n"
    });
    // An artifact's own files are readable to its opaque origin (`Origin:
    // null`) and nowhere else: no other answer carries a CORS header (extras
    // may not add one), and without `Allow-Credentials` no credentialed read
    // succeeds. No `Allow-Methods` or `Allow-Headers`: only simple GETs.
    if let Policy::Artifact(_) = policy {
        head.push_str("Access-Control-Allow-Origin: null\r\n");
    }
    head.push_str(&format!("Content-Security-Policy: {}\r\n", policy.csp()));
    for (name, value) in &headers {
        head.push_str(&format!(
            "{}: {}\r\n",
            name.as_str(),
            value.to_str().map_err(|_| invalid())?
        ));
    }
    head.push_str("\r\n");
    Ok(head)
}

#[cfg(test)]
#[path = "lib/tests.rs"]
mod tests;
