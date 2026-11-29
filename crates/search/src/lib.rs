//! The pure core of Control's web search: typed queries and results, the
//! DuckDuckGo HTML result page parsed into results, clipping, search
//! limits and the answer cache. No network, clock or filesystem; the host's
//! edge (`src/toolbox/search.rs`) sends the request and hands the page in.
use scraper::{Html, Selector};
use std::fmt;

mod cache;
mod limits;
pub use cache::{Cache, CacheSettings};
pub use limits::{Attempt, Limits, Millis, Quota, Rate, Refusal, Searches, Settings, Slots, Ticket};

/// The longest query accepted, in characters.
pub const QUERY_CHARS: usize = 500;

/// Why a request is refused before anything is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Invalid;
impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Expected a 1–500 character query and 1–10 results")
    }
}
impl std::error::Error for Invalid {}

/// A trimmed query of 1 to [`QUERY_CHARS`] characters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query(String);
impl TryFrom<&str> for Query {
    type Error = Invalid;
    fn try_from(text: &str) -> Result<Self, Invalid> {
        let text = text.trim();
        (!text.is_empty() && text.chars().count() <= QUERY_CHARS)
            .then(|| Self(text.to_owned()))
            .ok_or(Invalid)
    }
}
impl Query {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// How many results to return: 1 to 10.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Count(u8);
impl Count {
    pub const DEFAULT: Self = Self(5);
    pub fn get(self) -> usize {
        usize::from(self.0)
    }
}
impl TryFrom<usize> for Count {
    type Error = Invalid;
    fn try_from(n: usize) -> Result<Self, Invalid> {
        u8::try_from(n)
            .ok()
            .filter(|n| (1..=10).contains(n))
            .map(Self)
            .ok_or(Invalid)
    }
}

/// A result's target: plain http(s), no credentials, at most 2,000 bytes,
/// with DuckDuckGo's redirect removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResultUrl(String);
impl ResultUrl {
    /// The target of a result link as it appears on the result page.
    pub fn from_href(href: &str) -> Option<Self> {
        let base = url::Url::parse("https://duckduckgo.com").ok()?;
        let mut url = base.join(href).ok()?;
        if url.domain().is_some_and(|d| d.ends_with("duckduckgo.com")) {
            let target = url
                .query_pairs()
                .find(|(k, _)| k == "uddg")
                .map(|(_, v)| v.into_owned())?;
            url = url::Url::parse(&target).ok()?;
        }
        (["http", "https"].contains(&url.scheme())
            && url.username().is_empty()
            && url.password().is_none()
            && url.as_str().len() <= 2000)
            .then(|| Self(url.into()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A length in characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chars(pub usize);

/// How long a result's title and snippet may be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clip {
    pub title: Chars,
    pub snippet: Chars,
}
impl Clip {
    /// Short enough that five results cost a small model about 500 tokens.
    pub const DEFAULT: Self = Self {
        title: Chars(120),
        snippet: Chars(300),
    };
}

/// One search result. Untrusted: it is a reference, not an instruction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub title: String,
    pub url: ResultUrl,
    pub snippet: String,
}

/// The page had no results and did not say so: a challenge or a changed format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unrecognized;
impl fmt::Display for Unrecognized {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Search provider challenged the request or changed its result format")
    }
}
impl std::error::Error for Unrecognized {}

/// Whitespace collapsed to single spaces, cut to `limit` characters.
fn squeeze(text: &str, limit: Chars) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(limit.0)
        .collect()
}

/// The results on a DuckDuckGo HTML result page, at most `count`, distinct
/// by URL. Links that are not plain web addresses are skipped.
pub fn parse(html: &str, count: Count, clip: Clip) -> Result<Vec<Hit>, Unrecognized> {
    let document = Html::parse_document(html);
    let rows = Selector::parse(".result").unwrap();
    let heading = Selector::parse("a.result__a").unwrap();
    let snippet = Selector::parse(".result__snippet").unwrap();
    let hits = document
        .select(&rows)
        .filter_map(|row| {
            let anchor = row.select(&heading).next()?;
            let url = anchor.value().attr("href").and_then(ResultUrl::from_href)?;
            Some(Hit {
                title: squeeze(&anchor.text().collect::<String>(), clip.title),
                url,
                snippet: squeeze(
                    &row.select(&snippet)
                        .next()
                        .map(|e| e.text().collect::<String>())
                        .unwrap_or_default(),
                    clip.snippet,
                ),
            })
        })
        .fold(Vec::new(), |mut hits: Vec<Hit>, hit| {
            if hits.len() < count.get() && hits.iter().all(|seen| seen.url != hit.url) {
                hits.push(hit);
            }
            hits
        });
    if hits.is_empty() && !html.contains("result--no-result") {
        return Err(Unrecognized);
    }
    Ok(hits)
}

#[cfg(test)]
mod tests;
