//! Pure substring search over borrowed raw records; no storage or I/O.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Chat,
    Room,
    Claim,
    Activity,
}

impl SourceKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Room => "room",
            Self::Claim => "claim",
            Self::Activity => "activity",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.to_lowercase().as_str() {
            "chat" => Some(Self::Chat),
            "room" => Some(Self::Room),
            "claim" => Some(Self::Claim),
            "activity" => Some(Self::Activity),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Record<'a> {
    pub kind: SourceKind,
    pub id: &'a str,
    pub scope: &'a str,
    pub title: &'a str,
    pub body: &'a str,
    pub unix: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Query {
    pub terms: Vec<String>,
    pub phrase: Option<String>,
    pub kind: Option<SourceKind>,
    pub scope: Option<String>,
    pub since_unix: Option<u64>,
    pub until_unix: Option<u64>,
}

impl Query {
    /// Accepts 1–12 whitespace-delimited words and at most 200 Unicode characters.
    /// Multi-word phrases retain their interior whitespace for the verbatim bonus.
    pub fn parse(text: &str) -> Result<Self, &'static str> {
        if text.chars().count() > 200 {
            return Err("query exceeds 200 characters");
        }
        let text = text.trim().to_lowercase();
        let terms: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
        if terms.is_empty() || terms.len() > 12 {
            return Err("query must contain 1–12 words");
        }
        Ok(Self {
            phrase: (terms.len() > 1).then_some(text),
            terms,
            ..Self::default()
        })
    }

    pub fn kind(mut self, kind: SourceKind) -> Self {
        self.kind = Some(kind);
        self
    }

    pub fn scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = Some(scope.into());
        self
    }

    pub fn since(mut self, unix: u64) -> Self {
        self.since_unix = Some(unix);
        self
    }

    pub fn until(mut self, unix: u64) -> Self {
        self.until_unix = Some(unix);
        self
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Hit {
    pub index: usize,
    pub kind: SourceKind,
    pub id: String,
    pub scope: String,
    pub title: String,
    pub unix: u64,
    pub score: u32,
    pub snippet: String,
}

/// AND matching, weighted title/body presence (10/1), and a 20-point phrase bonus.
/// Scope is an exact identifier. Time bounds are inclusive. Limits clamp to 1–50.
pub fn search(records: &[Record<'_>], query: &Query, limit: usize) -> Vec<Hit> {
    let terms: Vec<String> = query.terms.iter().map(|term| term.to_lowercase()).collect();
    if terms.is_empty() || terms.iter().any(String::is_empty) {
        return Vec::new();
    }
    let phrase = query.phrase.as_ref().map(|phrase| phrase.to_lowercase());
    let mut ranked = Vec::new();
    for (index, record) in records.iter().enumerate() {
        if query.kind.is_some_and(|kind| kind != record.kind)
            || query.scope.as_ref().is_some_and(|scope| scope != record.scope)
            || query.since_unix.is_some_and(|since| record.unix < since)
            || query.until_unix.is_some_and(|until| record.unix > until)
        {
            continue;
        }
        let title = record.title.to_lowercase();
        let body = record.body.to_lowercase();
        let mut score = 0u32;
        let mut matches = true;
        for term in &terms {
            let in_title = title.contains(term);
            let in_body = body.contains(term);
            if !in_title && !in_body {
                matches = false;
                break;
            }
            score = score.saturating_add(u32::from(in_title) * 10 + u32::from(in_body));
        }
        if !matches {
            continue;
        }
        if terms.len() > 1
            && phrase
                .as_ref()
                .is_some_and(|phrase| title.contains(phrase) || body.contains(phrase))
        {
            score = score.saturating_add(20);
        }
        ranked.push((index, score));
    }
    ranked.sort_unstable_by(|&(a, sa), &(b, sb)| {
        sb.cmp(&sa)
            .then_with(|| records[b].unix.cmp(&records[a].unix))
            .then(a.cmp(&b))
    });
    ranked.truncate(limit.clamp(1, 50));
    ranked
        .into_iter()
        .map(|(index, score)| {
            let record = &records[index];
            Hit {
                index,
                kind: record.kind,
                id: record.id.into(),
                scope: record.scope.into(),
                title: record.title.into(),
                unix: record.unix,
                score,
                snippet: snippet(
                    if record.body.is_empty() {
                        record.title
                    } else {
                        record.body
                    },
                    &terms,
                ),
            }
        })
        .collect()
}

fn snippet(text: &str, terms: &[String]) -> String {
    let lower = text.to_lowercase();
    let offset = terms.iter().filter_map(|term| lower.find(term)).min().unwrap_or(0);
    // Map lowercase byte offsets back to original character positions, including
    // expanding lowercase mappings such as İ -> i + combining dot.
    let mut lowered_bytes = 0;
    let mut matched_char = 0;
    for (index, ch) in text.chars().enumerate() {
        let width: usize = ch.to_lowercase().map(char::len_utf8).sum();
        if lowered_bytes + width > offset {
            matched_char = index;
            break;
        }
        lowered_bytes += width;
    }
    text.chars().skip(matched_char.saturating_sub(60)).take(240).collect()
}

#[cfg(test)]
mod tests;
