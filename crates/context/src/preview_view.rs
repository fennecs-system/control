//! What a DM's Preview drawer reads: the chat's container previews, each with
//! its state and, while it runs, its own loopback origin. Plain data for any
//! interface (the web client today; the TUI or MCP later), never markup.
use serde::{Deserialize, Serialize};

/// The `sandbox` a client frames a preview with. Scripts and forms run, but
/// without `allow-same-origin` the frame gets an opaque origin: it cannot
/// read its parent, use Control's cookies or reach Control's routes as a
/// same-site page, and it cannot navigate the top window or open popups.
pub const SANDBOX: &str = "allow-scripts allow-forms";

/// A chat's previews, oldest first.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Listing {
    pub endpoints: Vec<Endpoint>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub documents: Vec<Document>,
}

/// A bounded plain-text snapshot, refreshed whenever Control reads or edits it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Document {
    pub id: String,
    pub title: String,
    pub text: String,
    pub truncated: bool,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Endpoint {
    /// The preview's name, which is also its origin's host label.
    pub id: String,
    /// The port the server listens on inside its container.
    pub port: u16,
    pub state: State,
}

/// Only a running preview has an address, so nothing frames one that is not.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum State {
    Running {
        address: Address,
    },
    Preparing,
    Failed,
    Unavailable,
    /// A status this build does not know.
    Unknown,
}
impl State {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Running { .. } => "running",
            Self::Preparing => "preparing",
            Self::Failed => "failed",
            Self::Unavailable => "unavailable",
            Self::Unknown => "unknown",
        }
    }
}

/// A preview origin, `http://{label}.localhost:{port}/`, the only shape the
/// preview proxy serves. Parsing it again on every read means a client never
/// frames another URL, even one an agent wrote into state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Address(String);
impl Address {
    /// `url` if it is exactly preview `id`'s origin.
    pub fn of(id: &str, url: &str) -> Option<Self> {
        Self::try_from(url.to_owned())
            .ok()
            .filter(|address| address.label() == id)
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
    /// The address without its path: what a page's `frame-src` names.
    pub fn origin(&self) -> &str {
        self.0.strip_suffix('/').unwrap_or(&self.0)
    }
    fn label(&self) -> &str {
        parts(&self.0).map_or("", |(label, _)| label)
    }
}
impl TryFrom<String> for Address {
    type Error = &'static str;
    fn try_from(url: String) -> Result<Self, Self::Error> {
        match parts(&url) {
            Some(_) => Ok(Self(url)),
            None => Err("Expected a preview origin http://NAME.localhost:PORT/"),
        }
    }
}
impl From<Address> for String {
    fn from(address: Address) -> Self {
        address.0
    }
}
/// The host label and port of `http://{label}.localhost:{port}/`, written
/// canonically (lowercase label, no leading zeros, nothing after the slash).
fn parts(url: &str) -> Option<(&str, u16)> {
    let (label, port) = url.strip_prefix("http://")?.split_once(".localhost:")?;
    let digits = port.strip_suffix('/')?;
    let port = digits.parse::<u16>().ok().filter(|port| *port != 0)?;
    let label_ok = (1..=63).contains(&label.len())
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !label.starts_with('-')
        && !label.ends_with('-');
    (label_ok && port.to_string() == digits).then_some((label, port))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_preview_origin_parses_as_an_address() {
        let ok = "http://control-w1-preview.localhost:43210/";
        assert_eq!(Address::try_from(ok.to_owned()).unwrap().as_str(), ok);
        assert!(Address::of("control-w1-preview", ok).is_some());
        // Another preview's origin is not this one's.
        assert!(Address::of("control-w2-preview", ok).is_none());
        for bad in [
            "https://control-w1-preview.localhost:43210/",
            "http://control-w1-preview.localhost:43210/path",
            "http://control-w1-preview.localhost:43210/?q",
            "http://control-w1-preview.localhost:043210/",
            "http://control-w1-preview.localhost:0/",
            "http://control-w1-preview.localhost:70000/",
            "http://control-w1-preview.localhost/",
            "http://localhost:43210/",
            "http://127.0.0.1:43210/",
            "http://a.b.localhost:43210/",
            "http://evil.example/.localhost:1/",
            "http://user@x.localhost:1/",
            "http://X.localhost:1/",
            "http://-x.localhost:1/",
            "javascript:alert(1)//.localhost:1/",
            "//x.localhost:1/",
            "",
        ] {
            assert!(Address::try_from(bad.to_owned()).is_err(), "{bad}");
            assert!(
                serde_json::from_value::<Address>(serde_json::json!(bad)).is_err(),
                "{bad}"
            );
        }
    }
    #[test]
    fn a_frame_has_an_opaque_origin_and_cannot_leave_it() {
        let tokens = SANDBOX.split_ascii_whitespace().collect::<Vec<_>>();
        assert_eq!(tokens, ["allow-scripts", "allow-forms"]);
        for forbidden in [
            "allow-same-origin",
            "allow-top-navigation",
            "allow-top-navigation-by-user-activation",
            "allow-popups",
            "allow-popups-to-escape-sandbox",
            "allow-modals",
            "allow-downloads",
        ] {
            assert!(!tokens.contains(&forbidden), "{forbidden}");
        }
    }
    #[test]
    fn only_a_running_preview_carries_an_address() {
        let listing: Listing = serde_json::from_str(
            r#"{"endpoints":[{"id":"p","port":3000,"state":{"status":"failed"}},{"id":"q","port":80,"state":{"status":"running","address":"http://q.localhost:1/"}}]}"#,
        )
        .unwrap();
        assert_eq!(listing.endpoints[0].state, State::Failed);
        assert_eq!(listing.endpoints[1].state.label(), "running");
        assert!(serde_json::from_str::<State>(r#"{"status":"running"}"#).is_err());
    }
}
