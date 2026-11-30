//! Documents, spreadsheets and ranges, parsed once from what an agent sends.
use crate::Invalid;
use std::fmt;

/// Drive ids are URL-safe base64-like strings; anything else is refused
/// before it can reach a request path.
fn file_id(text: &str) -> Option<String> {
    (10..=128)
        .contains(&text.len())
        .then_some(text)
        .filter(|id| id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
        .map(str::to_owned)
}

/// The id in `https://docs.google.com/{kind}/d/{id}/…`, or a bare id.
fn from_url_or_id(text: &str, kind: &str) -> Option<String> {
    let text = text.trim();
    if !text.contains('/') {
        return file_id(text);
    }
    let url = url::Url::parse(text).ok()?;
    let mut segments = url.path_segments()?;
    (url.scheme() == "https" && url.host_str() == Some("docs.google.com"))
        .then_some(())
        .and_then(|()| match (segments.next(), segments.next(), segments.next()) {
            (Some(found), Some("d"), Some(id)) if found == kind => file_id(id),
            _ => None,
        })
}

macro_rules! file_ids {
    ($($name:ident: $kind:literal, $what:literal;)*) => {$(
        #[doc = concat!("A Google ", $what, ", from its URL or id.")]
        /// Stored as its id, checked again when read back.
        #[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);
        impl TryFrom<String> for $name {
            type Error = Invalid;
            fn try_from(text: String) -> Result<Self, Invalid> {
                Self::try_from(text.as_str())
            }
        }
        impl From<$name> for String {
            fn from(id: $name) -> String {
                id.0
            }
        }
        impl TryFrom<&str> for $name {
            type Error = Invalid;
            fn try_from(text: &str) -> Result<Self, Invalid> {
                from_url_or_id(text, $kind)
                    .map(Self)
                    .ok_or(Invalid(concat!("Expected a Google ", $what, " URL (docs.google.com/", $kind, "/d/…) or id")))
            }
        }
        impl $name {
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }
    )*};
}
file_ids! {
    DocumentId: "document", "Docs document";
    SpreadsheetId: "spreadsheets", "Sheets spreadsheet";
}

/// What the operator allowlists: one document or one spreadsheet.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileId {
    Document(DocumentId),
    Spreadsheet(SpreadsheetId),
}
impl fmt::Display for FileId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Document(id) => write!(f, "document {}", id.as_str()),
            Self::Spreadsheet(id) => write!(f, "spreadsheet {}", id.as_str()),
        }
    }
}

/// An A1 range: an optional sheet name (`Sheet1!`, `'My sheet'!`) and
/// `A1`, `A1:C10`, `A:C` or `2:5`, or a sheet name alone. Kept as the
/// canonical text Google accepts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct A1Range(String);
impl A1Range {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl TryFrom<&str> for A1Range {
    type Error = Invalid;
    fn try_from(text: &str) -> Result<Self, Invalid> {
        let text = text.trim();
        (!text.is_empty() && text.chars().count() <= 200)
            .then(|| split_sheet(text))
            .flatten()
            .filter(|(sheet, cells)| match cells {
                Some(cells) => sheet.is_none_or(sheet_name) && cell_range(cells),
                None => sheet.is_some_and(sheet_name),
            })
            .map(|_| Self(text.to_owned()))
            .ok_or(Invalid(
                "Expected an A1 range such as Sheet1!A1:C10, 'My sheet'!A:B or A2:D",
            ))
    }
}

/// `(sheet, cells)`: either may be absent, not both. A quoted sheet name
/// keeps its quotes; `''` inside it is an escaped quote.
fn split_sheet(text: &str) -> Option<(Option<&str>, Option<&str>)> {
    if let Some(rest) = text.strip_prefix('\'') {
        let close = rest
            .char_indices()
            .scan(false, |escaped, (i, c)| {
                let quote = c == '\'' && !*escaped;
                let next_is_quote = rest[i + c.len_utf8()..].starts_with('\'');
                *escaped = quote && next_is_quote;
                Some((i, quote && !next_is_quote))
            })
            .find_map(|(i, closes)| closes.then_some(i))?;
        let (sheet, after) = text.split_at(close + 2);
        return match after.strip_prefix('!') {
            Some(cells) => Some((Some(sheet), Some(cells))),
            None => after.is_empty().then_some((Some(sheet), None)),
        };
    }
    match text.split_once('!') {
        Some((sheet, cells)) => Some((Some(sheet), Some(cells))),
        None if cell_range(text) => Some((None, Some(text))),
        None => Some((Some(text), None)),
    }
}

fn sheet_name(name: &str) -> bool {
    match name.strip_prefix('\'').and_then(|n| n.strip_suffix('\'')) {
        Some(quoted) => !quoted.is_empty(),
        None => !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_'),
    }
}

fn cell_range(cells: &str) -> bool {
    let mut ends = cells.split(':');
    match (ends.next(), ends.next(), ends.next()) {
        (Some(one), None, None) => cell(one, true),
        (Some(from), Some(to), None) => cell(from, false) && cell(to, false),
        _ => false,
    }
}

/// A cell (`B7`), a column (`B`) or a row (`7`); a single reference must
/// be a cell. Columns go up to three letters and rows to seven digits.
fn cell(text: &str, whole: bool) -> bool {
    let letters = text.chars().take_while(char::is_ascii_uppercase).count();
    let digits = &text[letters..];
    (0..=3).contains(&letters)
        && digits.len() <= 7
        && digits.chars().all(|c| c.is_ascii_digit())
        && !digits.starts_with('0')
        && letters + digits.len() > 0
        && (!whole || (letters > 0 && !digits.is_empty()))
}
