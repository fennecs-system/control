//! Each operation as the one HTTP request Google documents for it. The
//! request holds no credential: the edge adds the bearer token as it sends.
use crate::{Authorized, Op, Rows};
use serde_json::{Value, json};
use std::fmt;
use zeroize::Zeroizing;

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
    pub body: Option<Body>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    /// A JSON body, for writes. Never holds a credential.
    Json(Value),
    /// A form body, for the token endpoint.
    Form(Form),
}

/// One form field's value: secret values (codes, verifiers, tokens, the
/// client secret) are wiped on drop and never shown by `Debug`.
#[derive(Clone, PartialEq)]
pub enum Field {
    Plain(String),
    Secret(Zeroizing<String>),
}

/// An `application/x-www-form-urlencoded` body.
#[derive(Clone, PartialEq)]
pub struct Form(pub Vec<(&'static str, Field)>);
impl Form {
    /// The encoded body, for the transport only.
    pub fn encode(&self) -> Zeroizing<String> {
        let mut encoder = url::form_urlencoded::Serializer::new(String::new());
        self.0.iter().for_each(|(name, field)| {
            encoder.append_pair(
                name,
                match field {
                    Field::Plain(value) => value,
                    Field::Secret(value) => value,
                },
            );
        });
        Zeroizing::new(encoder.finish())
    }
}
impl fmt::Debug for Form {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(self.0.iter().map(|(name, field)| {
                (
                    name,
                    match field {
                        Field::Plain(value) => value.as_str(),
                        Field::Secret(_) => "<redacted>",
                    },
                )
            }))
            .finish()
    }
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
        body: Some(Body::Json(json!({"requests": [request]}))),
    };
    match authorized.op() {
        Op::ReadDoc(doc) | Op::PrepareEdit(doc) => HttpRequest {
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
            body: Some(Body::Json(value_range(range.as_str(), rows))),
        },
        Op::AppendRows { sheet, range, rows } => HttpRequest {
            method: Method::Post,
            url: url(
                SHEETS,
                &[sheet.as_str(), "values", &format!("{}:append", range.as_str())],
                &[RAW, ("insertDataOption", "INSERT_ROWS")],
            ),
            body: Some(Body::Json(value_range(range.as_str(), rows))),
        },
    }
}
