//! Google's answers reduced to what an agent needs: a document as short
//! plain text, a range as rows of strings, a write as counts. What a
//! document says is untrusted data and is marked so.
use crate::{Authorized, Chars, Error, Limits, Op};
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

/// What one operation came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Document {
        title: String,
        text: String,
        truncated: bool,
    },
    Range {
        range: String,
        rows: Vec<Vec<String>>,
        truncated: bool,
    },
    /// `replaced` counts the occurrences a replace changed; None for an append.
    DocumentEdited {
        replaced: Option<u64>,
    },
    RangeWritten {
        range: String,
        rows: u64,
        cells: u64,
    },
}
impl Outcome {
    pub fn to_json(&self) -> Value {
        match self {
            Self::Document { title, text, truncated } => {
                json!({"title": title, "text": text, "truncated": truncated, "untrusted": true})
            }
            Self::Range { range, rows, truncated } => {
                json!({"range": range, "rows": rows, "truncated": truncated, "untrusted": true})
            }
            Self::DocumentEdited { replaced } => json!({"edited": true, "replaced": replaced}),
            Self::RangeWritten { range, rows, cells } => {
                json!({"written": true, "range": range, "rows": rows, "cells": cells})
            }
        }
    }
}

/// `text` cut to `limit` characters, and whether anything was cut.
fn clip(text: &str, limit: Chars) -> (String, bool) {
    let clipped = text.chars().take(limit.0).collect::<String>();
    let truncated = clipped.len() < text.len();
    (clipped, truncated)
}

fn array<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value[key].as_array().map_or(&[], Vec::as_slice)
}

/// The plain text of a run of structural elements.
fn content_text(content: &[Value]) -> String {
    content.iter().map(element_text).collect()
}

/// A paragraph as one line (headings as `#` lines, list items as `- `), a
/// table as tab-separated rows; images, styles and breaks are dropped.
fn element_text(element: &Value) -> String {
    if let Some(paragraph) = element.get("paragraph") {
        let text = array(paragraph, "elements")
            .iter()
            .filter_map(|e| e["textRun"]["content"].as_str())
            .collect::<String>();
        let marker = match paragraph["paragraphStyle"]["namedStyleType"].as_str() {
            Some("TITLE") => "# ".to_owned(),
            Some(style) => style
                .strip_prefix("HEADING_")
                .and_then(|n| n.parse::<usize>().ok())
                .map(|n| format!("{} ", "#".repeat(n.min(6))))
                .unwrap_or_default(),
            None => String::new(),
        };
        let marker = if marker.is_empty() && paragraph.get("bullet").is_some() {
            "- ".to_owned()
        } else {
            marker
        };
        return if text.trim().is_empty() { text } else { marker + &text };
    }
    if let Some(table) = element.get("table") {
        return array(table, "tableRows")
            .iter()
            .map(|row| {
                array(row, "tableCells")
                    .iter()
                    .map(|cell| {
                        content_text(array(cell, "content"))
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .collect::<Vec<_>>()
                    .join("\t")
                    + "\n"
            })
            .collect();
    }
    element
        .get("tableOfContents")
        .map(|toc| content_text(array(toc, "content")))
        .unwrap_or_default()
}

/// Rows of display strings, kept whole while they fit in `limit` characters.
fn rows(values: &[Value], limit: Chars) -> (Vec<Vec<String>>, bool) {
    let cell = |value: &Value| match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    let kept = values
        .iter()
        .map(|row| {
            row.as_array()
                .map_or(&[][..], Vec::as_slice)
                .iter()
                .map(cell)
                .collect::<Vec<_>>()
        })
        .scan(0usize, |used, row| {
            *used += row.iter().map(|c| c.chars().count()).sum::<usize>();
            (*used <= limit.0).then_some(row)
        })
        .collect::<Vec<_>>();
    let truncated = kept.len() < values.len();
    (kept, truncated)
}

fn count(value: &Value) -> u64 {
    value.as_u64().unwrap_or(0)
}

/// Bounded JSON from a successful Google response.
pub(crate) fn body(response: &HttpResponse, limits: &Limits) -> Result<Value, Error> {
    match response.status {
        200..=299 => {}
        401 | 403 => return Err(Error::Denied),
        404 => return Err(Error::NotFound),
        429 => return Err(Error::RateLimited),
        status => return Err(Error::Failed(status)),
    }
    if response.body.len() > limits.response.0 {
        return Err(Error::TooLarge);
    }
    let body: Value = serde_json::from_slice(&response.body).map_err(|_| Error::Unrecognized)?;
    if !body.is_object() {
        return Err(Error::Unrecognized);
    }
    Ok(body)
}

/// What Google's response to `authorized` says, or why it failed.
pub fn parse(authorized: &Authorized, response: &HttpResponse, limits: &Limits) -> Result<Outcome, Error> {
    let body = body(response, limits)?;
    Ok(match authorized.op() {
        Op::ReadDoc(_) => {
            let (text, truncated) = clip(&content_text(array(&body["body"], "content")), limits.text_out);
            Outcome::Document {
                title: clip(body["title"].as_str().unwrap_or(""), Chars(200)).0,
                text,
                truncated,
            }
        }
        Op::AppendText { .. } => Outcome::DocumentEdited { replaced: None },
        Op::ReplaceText { .. } => Outcome::DocumentEdited {
            replaced: Some(count(&body["replies"][0]["replaceAllText"]["occurrencesChanged"])),
        },
        Op::ReadRange { .. } => {
            let (rows, truncated) = rows(array(&body, "values"), limits.text_out);
            Outcome::Range {
                range: body["range"].as_str().unwrap_or("").to_owned(),
                rows,
                truncated,
            }
        }
        Op::WriteRange { .. } | Op::AppendRows { .. } => {
            let updates = body.get("updates").unwrap_or(&body);
            Outcome::RangeWritten {
                range: updates["updatedRange"].as_str().unwrap_or("").to_owned(),
                rows: count(&updates["updatedRows"]),
                cells: count(&updates["updatedCells"]),
            }
        }
    })
}
