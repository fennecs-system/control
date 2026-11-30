//! A small ranked full-text scorer over titles, descriptions and bodies.
//!
//! Cost: one lowercase copy and one substring scan per term of each entry's
//! title, description and body, so O(total text × terms), with at most
//! [`Query::MAX_TERMS`] terms. No index is kept; callers bound the entry set.
use crate::{Entry, Name, Note};

/// Search words, parsed once: lowercase, at most [`Self::MAX_TERMS`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    text: String,
    terms: Vec<String>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueryError {
    Empty,
    TooLong,
}
impl QueryError {
    pub fn message(self) -> &'static str {
        match self {
            Self::Empty => "Use a query of 1–200 characters",
            Self::TooLong => "Use a query of 1–200 characters and at most 8 words",
        }
    }
}
impl Query {
    pub const MAX_CHARS: usize = 200;
    pub const MAX_TERMS: usize = 8;
    pub fn parse(text: &str) -> Result<Self, QueryError> {
        let text = text.trim().to_lowercase();
        let terms: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
        match () {
            () if terms.is_empty() => Err(QueryError::Empty),
            () if text.chars().count() > Self::MAX_CHARS || terms.len() > Self::MAX_TERMS => Err(QueryError::TooLong),
            () => Ok(Self { text, terms }),
        }
    }
}

/// A matching entry, its score and a snippet around the first match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub index: usize,
    pub score: u32,
    pub snippet: String,
}

/// Characters a snippet keeps.
pub const SNIPPET: usize = 160;
/// Body occurrences of one term that still raise the score.
const BODY_CAP: u32 = 5;

/// Entries containing every query word (in the title, description or body),
/// best first; ties keep entry order. A word in the title counts 10, in the
/// description 4 and each body occurrence 1 (up to 5); a title that is the
/// whole query adds 20.
pub fn search(entries: &[Entry<'_>], query: &Query, limit: usize) -> Vec<Hit> {
    let mut hits: Vec<Hit> = entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| score(entry, query).map(|(score, snippet)| Hit { index, score, snippet }))
        .collect();
    hits.sort_by(|a, b| b.score.cmp(&a.score).then(a.index.cmp(&b.index)));
    hits.truncate(limit);
    hits
}
fn score(entry: &Entry<'_>, query: &Query) -> Option<(u32, String)> {
    let note = Note::parse(entry.body);
    let title = entry.title.to_lowercase();
    let description = note.description.unwrap_or("").to_lowercase();
    let content = note.content.to_lowercase();
    let score = query.terms.iter().try_fold(0u32, |total, term| {
        let in_title = title.contains(term.as_str());
        let in_description = description.contains(term.as_str());
        let in_body = (content.matches(term.as_str()).count() as u32).min(BODY_CAP);
        (in_title || in_description || in_body > 0)
            .then(|| total + 10 * u32::from(in_title) + 4 * u32::from(in_description) + in_body)
    })?;
    let exact = Name::of(entry.title).is_some_and(|name| name.as_str() == query.text);
    let first = query.terms.iter().filter_map(|term| content.find(term.as_str())).min();
    let snippet = match first {
        Some(at) => window(note.content, content[..at].chars().count()),
        None => window(note.description.unwrap_or(note.content), 0),
    };
    Some((score + if exact { 20 } else { 0 }, snippet))
}
/// About [`SNIPPET`] characters of `text` around character `at`, on one line.
fn window(text: &str, at: usize) -> String {
    let start = at.saturating_sub(SNIPPET / 4);
    let total = text.chars().count();
    let body: String = text.chars().skip(start).take(SNIPPET).collect();
    format!(
        "{}{}{}",
        if start > 0 { "…" } else { "" },
        one_line(&body),
        if start + SNIPPET < total { "…" } else { "" }
    )
}
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
