//! Each operation as the one HTTP request Google documents for it. The
//! request holds no credential: the edge adds the bearer token as it sends.
use crate::{Authorized, Op, Rows};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Put,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HttpRequest {
    pub method: Method,
    pub url: String,
    /// A JSON body, for writes.
    pub body: Option<Value>,
}

const DOCS: &str = "https://docs.googleapis.com/v1/documents";
const SHEETS: &str = "https://sheets.googleapis.com/v4/spreadsheets";

/// `base` with each segment percent-encoded and the query appended.
fn url(base: &str, segments: &[&str], query: &[(&str, &str)]) -> String {
    let mut url = url::Url::parse(base).expect("API bases are valid URLs");
    url.path_segments_mut().expect("API bases have paths").extend(segments);
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query);
    }
    url.into()
}

/// A values write as Google's `ValueRange`.
fn value_range(range: &str, rows: &Rows) -> Value {
    json!({"range": range, "majorDimension": "ROWS", "values": rows.to_json()})
}

/// Values are written as entered, so an agent's `=IMPORTXML(…)` stays text
/// and never makes Google fetch anything.
const RAW: (&str, &str) = ("valueInputOption", "RAW");

/// The request for an authorized operation.
pub fn request(authorized: &Authorized) -> HttpRequest {
    let batch = |doc: &str, request: Value| HttpRequest {
        method: Method::Post,
        url: url(DOCS, &[&format!("{doc}:batchUpdate")], &[]),
        body: Some(json!({"requests": [request]})),
    };
    match authorized.op() {
        Op::ReadDoc(doc) => HttpRequest {
            method: Method::Get,
            url: url(DOCS, &[doc.as_str()], &[]),
            body: None,
        },
        Op::AppendText { doc, text } => batch(
            doc.as_str(),
            json!({"insertText": {"text": text.as_str(), "endOfSegmentLocation": {}}}),
        ),
        Op::ReplaceText {
            doc,
            find,
            with,
            match_case,
        } => batch(
            doc.as_str(),
            json!({"replaceAllText": {
                "replaceText": with.as_str(),
                "containsText": {"text": find.as_str(), "matchCase": match_case},
            }}),
        ),
        Op::ReadRange { sheet, range } => HttpRequest {
            method: Method::Get,
            url: url(SHEETS, &[sheet.as_str(), "values", range.as_str()], &[]),
            body: None,
        },
        Op::WriteRange { sheet, range, rows } => HttpRequest {
            method: Method::Put,
            url: url(SHEETS, &[sheet.as_str(), "values", range.as_str()], &[RAW]),
            body: Some(value_range(range.as_str(), rows)),
        },
        Op::AppendRows { sheet, range, rows } => HttpRequest {
            method: Method::Post,
            url: url(
                SHEETS,
                &[sheet.as_str(), "values", &format!("{}:append", range.as_str())],
                &[RAW, ("insertDataOption", "INSERT_ROWS")],
            ),
            body: Some(value_range(range.as_str(), rows)),
        },
    }
}
