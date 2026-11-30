//! The executor: an authorized operation, a token from the host's source,
//! one request through the passed-in transport. The token never enters a
//! request value, an outcome or an error.
use crate::{Authorized, HttpRequest, HttpResponse, Limits, Outcome, UnixSeconds, parse, request};
use std::fmt;
use zeroize::Zeroizing;

/// A short-lived OAuth access token. It cannot be printed, cloned or
/// serialized, and is wiped when dropped.
///
/// ```compile_fail
/// let token = control_google::AccessToken::new(String::new());
/// let _ = format!("{token:?}");
/// ```
/// ```compile_fail
/// let token = control_google::AccessToken::new(String::new());
/// let _ = token.clone();
/// ```
pub struct AccessToken(Zeroizing<String>);
impl AccessToken {
    pub fn new(token: String) -> Self {
        Self(Zeroizing::new(token))
    }
    /// For the transport's `Authorization` header only.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

/// Why no token is available. Carries no token text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenError {
    /// Google is not set up on this node.
    NotConnected,
    /// Set up, but no token could be had now (Google unreachable).
    Unavailable,
    /// The vault holding the sign-in is locked until the operator unlocks it.
    Locked,
    /// Google refused the stored sign-in: it expired or was revoked.
    Revoked,
}

/// The host's source of access tokens: the vault-backed one mints and
/// caches them; tests script one.
pub trait TokenSource {
    fn token(&self, now: UnixSeconds) -> Result<AccessToken, TokenError>;
}

/// Why a request got no response. Carries no text from the network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportError {
    Unreachable,
    TimedOut,
}

/// Sends one request, with `bearer` as its `Authorization` credential when
/// given (API calls) and none for the token endpoint.
pub trait Transport {
    fn send(&self, request: &HttpRequest, bearer: Option<&AccessToken>) -> Result<HttpResponse, TransportError>;
}

/// Why an operation did not complete. Messages are fixed text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Token(TokenError),
    Transport(TransportError),
    Denied,
    NotFound,
    RateLimited,
    Failed(u16),
    TooLarge,
    Unrecognized,
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Token(TokenError::NotConnected) => {
                f.write_str("Google is not connected on this node. Ask the operator to connect it.")
            }
            Self::Token(TokenError::Unavailable) => {
                f.write_str("Google is connected but no access token is available now. Retry later.")
            }
            Self::Token(TokenError::Locked) => f.write_str(
                "Google is connected but the operator's secrets vault is locked. Ask the operator to unlock it on the Google page.",
            ),
            Self::Token(TokenError::Revoked) => {
                f.write_str("Google sign-in expired or was revoked. Ask the operator to connect Google again.")
            }
            Self::Transport(TransportError::Unreachable) => f.write_str("Google could not be reached. Retry later."),
            Self::Transport(TransportError::TimedOut) => f.write_str("Google did not answer in time. Retry later."),
            Self::Denied => f.write_str(
                "Google denied access: the file is not shared with Control's Google account, or access was revoked.",
            ),
            Self::NotFound => f.write_str("Google has no such file or range."),
            Self::RateLimited => f.write_str("Google's rate limit was reached. Retry in a minute."),
            Self::Failed(status) => write!(f, "Google failed the request (HTTP {status})."),
            Self::TooLarge => f.write_str("Google's response is larger than Control reads. Ask for a smaller range."),
            Self::Unrecognized => f.write_str("Google's response was not in the expected format."),
        }
    }
}
impl std::error::Error for Error {}

/// Runs one authorized operation. The token is fetched only after the
/// operation was authorized and dropped as soon as the request returns.
pub fn execute(
    authorized: &Authorized,
    transport: &impl Transport,
    tokens: &impl TokenSource,
    limits: &Limits,
    now: UnixSeconds,
) -> Result<Outcome, Error> {
    let request = request(authorized);
    let response = {
        let token = tokens.token(now).map_err(Error::Token)?;
        transport.send(&request, Some(&token)).map_err(Error::Transport)?
    };
    parse(authorized, &response, limits)
}
