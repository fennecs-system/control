//! The pure core of Control's Google Docs and Sheets tools: typed documents,
//! ranges and operations, the operator's allowlist checked into an
//! [`Authorized`] operation, the HTTP request as data, responses parsed into
//! short plain text and rows, size limits, and the operator's "Sign in with
//! Google" (`oauth`). The host holds tokens and sends requests; agents only
//! ever see outcomes.
use serde::Deserialize;
use serde_json::Value;
use std::fmt;

mod access;
mod create;
mod exec;
mod ids;
mod oauth;
mod request;
mod response;
pub use access::{Allowed, Authorized, Mode, Policy, Refusal, authorize};
pub use create::{CreateDoc, Created, create_document};
pub use exec::{AccessToken, Error, TokenError, TokenSource, Transport, TransportError, execute};
pub use ids::{A1Range, DocumentId, FileId, SpreadsheetId};
pub use oauth::{
    AccessCache, BadSetting, Callback, CallbackError, ClientId, ClientSecret, CodeReceived, Credentials, Entropy,
    Pending, RedirectUri, RefreshToken, Scope, SignIn, SignedIn, Started, access_token, refresh_request,
};
pub use request::{Body, Field, Form, HttpRequest, Method, request};
pub use response::{HttpResponse, Outcome, parse};

/// Why an agent's arguments are refused before anything is decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Invalid(pub &'static str);
impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Invalid {}

/// Seconds since the Unix epoch, from the host's clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct UnixSeconds(pub u64);

/// A length in characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Chars(pub usize);
/// A number of spreadsheet cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Cells(pub usize);
/// A length in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Bytes(pub usize);

/// How much goes in and out of one call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Text returned to the agent, a document's or a range's.
    pub text_out: Chars,
    /// Text one write may carry.
    pub text_in: Chars,
    /// Cells one write may set.
    pub cells_in: Cells,
    /// The largest Google response read; under Google's 2 MB payload advice.
    pub response: Bytes,
}
impl Limits {
    pub const DEFAULT: Self = Self {
        text_out: Chars(16_000),
        text_in: Chars(16_000),
        cells_in: Cells(1_000),
        response: Bytes(2 * 1024 * 1024),
    };
}

/// The agent-facing tools: one per kind of file, the operation chosen by
/// an `action` argument, so the swarm's tool index grows by two names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Doc,
    Sheet,
}
impl Tool {
    pub const ALL: [Self; 2] = [Self::Doc, Self::Sheet];
    pub const fn name(self) -> &'static str {
        match self {
            Self::Doc => "control_google_doc",
            Self::Sheet => "control_google_sheet",
        }
    }
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.name() == name)
    }
}

/// Text an agent writes: non-empty unless `empty_ok`, at most the limit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Text(String);
impl Text {
    fn new(text: String, empty_ok: bool, limits: &Limits) -> Result<Self, Invalid> {
        ((empty_ok || !text.is_empty()) && text.chars().count() <= limits.text_in.0)
            .then_some(Self(text))
            .ok_or(Invalid("Expected non-empty text within the write limit"))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One cell written as entered (`RAW`): a formula stays text.
#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Text(String),
    Number(f64),
    Bool(bool),
}
impl Cell {
    fn to_json(&self) -> Value {
        match self {
            Self::Text(text) => Value::from(text.as_str()),
            Self::Number(n) => Value::from(*n),
            Self::Bool(b) => Value::from(*b),
        }
    }
    fn chars(&self) -> usize {
        match self {
            Self::Text(text) => text.chars().count(),
            Self::Number(_) | Self::Bool(_) => 0,
        }
    }
}

/// Rows of cells to write: at least one cell, within the limits.
#[derive(Clone, Debug, PartialEq)]
pub struct Rows(Vec<Vec<Cell>>);
impl Rows {
    fn new(rows: Vec<Vec<Value>>, limits: &Limits) -> Result<Self, Invalid> {
        let invalid = Invalid("Expected rows: a list of lists of strings, numbers or booleans, within the cell limit");
        let rows = rows
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|value| match value {
                        Value::String(text) => Ok(Cell::Text(text)),
                        Value::Number(n) => n.as_f64().map(Cell::Number).ok_or(invalid),
                        Value::Bool(b) => Ok(Cell::Bool(b)),
                        Value::Null | Value::Array(_) | Value::Object(_) => Err(invalid),
                    })
                    .collect::<Result<Vec<_>, _>>()
            })
            .collect::<Result<Vec<_>, _>>()?;
        let cells = rows.iter().map(Vec::len).sum::<usize>();
        let chars = rows.iter().flatten().map(Cell::chars).sum::<usize>();
        ((1..=limits.cells_in.0).contains(&cells) && chars <= limits.text_in.0)
            .then_some(Self(rows))
            .ok_or(invalid)
    }
    pub fn to_json(&self) -> Value {
        Value::Array(
            self.0
                .iter()
                .map(|row| Value::Array(row.iter().map(Cell::to_json).collect()))
                .collect(),
        )
    }
}

/// Everything an agent can ask of Google. Writes are a typed plan, never
/// raw API requests.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    ReadDoc(DocumentId),
    /// Read in preparation for editing, requesting read-write authority once.
    PrepareEdit(DocumentId),
    /// Text added at the end of the document's body.
    AppendText {
        doc: DocumentId,
        text: Text,
    },
    /// Every occurrence of `find` replaced; `with` may be empty.
    ReplaceText {
        doc: DocumentId,
        find: Text,
        with: Text,
        match_case: bool,
    },
    ReadRange {
        sheet: SpreadsheetId,
        range: A1Range,
    },
    /// The range overwritten with `rows`.
    WriteRange {
        sheet: SpreadsheetId,
        range: A1Range,
        rows: Rows,
    },
    /// `rows` inserted after the table found in `range`.
    AppendRows {
        sheet: SpreadsheetId,
        range: A1Range,
        rows: Rows,
    },
}
impl Op {
    /// The file the operation touches.
    pub fn file(&self) -> FileId {
        match self {
            Self::ReadDoc(doc)
            | Self::PrepareEdit(doc)
            | Self::AppendText { doc, .. }
            | Self::ReplaceText { doc, .. } => FileId::Document(doc.clone()),
            Self::ReadRange { sheet, .. } | Self::WriteRange { sheet, .. } | Self::AppendRows { sheet, .. } => {
                FileId::Spreadsheet(sheet.clone())
            }
        }
    }
    /// The access the operation needs.
    pub fn needs(&self) -> Mode {
        match self {
            Self::ReadDoc(_) | Self::ReadRange { .. } => Mode::Read,
            Self::PrepareEdit(_)
            | Self::AppendText { .. }
            | Self::ReplaceText { .. }
            | Self::WriteRange { .. }
            | Self::AppendRows { .. } => Mode::ReadWrite,
        }
    }

    /// The operation an agent's call to `tool` asks for, checked once.
    pub fn from_tool(tool: Tool, args: &Value, limits: &Limits) -> Result<Self, Invalid> {
        match tool {
            Tool::Doc => {
                #[derive(Deserialize)]
                #[serde(rename_all = "lowercase")]
                enum Action {
                    Read,
                    #[serde(rename = "prepare_edit")]
                    PrepareEdit,
                    Append,
                    Replace,
                }
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Input {
                    document: String,
                    action: Action,
                    text: Option<String>,
                    find: Option<String>,
                    match_case: Option<bool>,
                }
                let expected = "Expected document and action: read; append with text; replace with find and text";
                let input = Input::deserialize(args).map_err(|_| Invalid(expected))?;
                let doc = DocumentId::try_from(input.document.as_str())?;
                match (input.action, input.text, input.find, input.match_case) {
                    (Action::Read, None, None, None) => Ok(Self::ReadDoc(doc)),
                    (Action::PrepareEdit, None, None, None) => Ok(Self::PrepareEdit(doc)),
                    (Action::Append, Some(text), None, None) => Ok(Self::AppendText {
                        doc,
                        text: Text::new(text, false, limits)?,
                    }),
                    (Action::Replace, Some(with), Some(find), match_case) => Ok(Self::ReplaceText {
                        doc,
                        find: Text::new(find, false, limits)?,
                        with: Text::new(with, true, limits)?,
                        match_case: match_case.unwrap_or(true),
                    }),
                    (Action::Read | Action::PrepareEdit | Action::Append | Action::Replace, ..) => {
                        Err(Invalid(expected))
                    }
                }
            }
            Tool::Sheet => {
                #[derive(Deserialize)]
                #[serde(rename_all = "lowercase")]
                enum Action {
                    Read,
                    Write,
                    Append,
                }
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Input {
                    spreadsheet: String,
                    range: String,
                    action: Action,
                    rows: Option<Vec<Vec<Value>>>,
                }
                let expected = "Expected spreadsheet, range and action: read; write or append with rows";
                let input = Input::deserialize(args).map_err(|_| Invalid(expected))?;
                let sheet = SpreadsheetId::try_from(input.spreadsheet.as_str())?;
                let range = A1Range::try_from(input.range.as_str())?;
                match (input.action, input.rows) {
                    (Action::Read, None) => Ok(Self::ReadRange { sheet, range }),
                    (Action::Write, Some(rows)) => Ok(Self::WriteRange {
                        sheet,
                        range,
                        rows: Rows::new(rows, limits)?,
                    }),
                    (Action::Append, Some(rows)) => Ok(Self::AppendRows {
                        sheet,
                        range,
                        rows: Rows::new(rows, limits)?,
                    }),
                    (Action::Read, Some(_)) | (Action::Write | Action::Append, None) => Err(Invalid(expected)),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
