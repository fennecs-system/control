//! What a DM's artifact pane reads: the files of a chat's newest published
//! output and one file's clipped text. Plain data for any interface (the web
//! client today; the TUI or MCP later), never markup.
use serde::{Deserialize, Serialize};

/// How an interface shows a file. The server decides it once from the
/// published manifest, so a listing and the bytes it serves agree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// UTF-8 without NUL bytes: source, markdown, CSS and the like, shown as
    /// plain text.
    Text,
    /// PNG, JPEG, GIF, WebP or SVG, shown as an image, never as markup.
    Image,
    /// HTML, rendered only in a sandboxed opaque origin (see
    /// [`Listing::render`]), or shown as text.
    Page,
    /// Anything else: offered as a download.
    Binary,
}

/// The newest output of a chat that has files.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Listing {
    /// The output's id; none before the chat published a file.
    pub artifact: Option<String>,
    /// Where that output's files render, sandboxed: the file's path is
    /// appended, so a page's relative links resolve to its neighbours.
    pub render: Option<String>,
    pub files: Vec<File>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct File {
    pub path: String,
    pub bytes: u64,
    pub kind: Kind,
    /// When the turn that wrote this content published it, as far back as the
    /// outputs the server compared (the newest 16).
    pub changed_unix: u64,
}

/// The start of one text file, at most `limit` bytes of it.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preview {
    pub artifact: String,
    pub path: String,
    /// The whole file's size.
    pub bytes: u64,
    pub text: String,
    /// Whether `text` stops before the end of the file.
    pub clipped: bool,
}

/// The `sandbox` of the frame a [`Kind::Page`] renders in: scripts run, in an
/// opaque origin (no `allow-same-origin`), with no forms, popups, modals or
/// top navigation. The server's response policy repeats it, so the page is
/// sandboxed even when opened outside the frame.
pub const SANDBOX: &str = "allow-scripts";
