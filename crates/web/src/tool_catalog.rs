//! Pure HTML renderer for the Tools catalogue search page.
use crate::html::escape;
use std::{borrow::Cow, collections::BTreeSet};

/// What `lens:` terms in a tool catalogue search allow.
pub enum LensFilter {
    Any,
    Tools(BTreeSet<String>),
    Unknown,
}

fn split_tokens(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty())
}

fn href_tokens(href: &str) -> impl Iterator<Item = &str> {
    let stripped = href
        .strip_prefix("/tools/")
        .or_else(|| href.strip_prefix("/?view="))
        .unwrap_or(href);
    split_tokens(stripped)
}

/// Simple English singular/plural normalization for catalogue matching.
fn stem(word: &str) -> Cow<'_, str> {
    if word.len() > 4
        && let Some(root) = word.strip_suffix("ies")
    {
        return Cow::Owned(format!("{root}y"));
    }
    if word.len() > 4
        && (word.ends_with("ses")
            || word.ends_with("xes")
            || word.ends_with("zes")
            || word.ends_with("ches")
            || word.ends_with("shes"))
        && let Some(root) = word.strip_suffix("es")
    {
        return Cow::Borrowed(root);
    }
    if word.len() > 3
        && !word.ends_with("ss")
        && !word.ends_with("us")
        && !word.ends_with("is")
        && let Some(root) = word.strip_suffix('s')
    {
        return Cow::Borrowed(root);
    }
    Cow::Borrowed(word)
}

/// Damerau-Levenshtein distance <= 1 (one insertion, deletion, substitution,
/// or adjacent transposition) on ASCII tokens.
fn within_edit_distance_one(a: &str, b: &str) -> bool {
    if !a.is_ascii() || !b.is_ascii() {
        return false;
    }
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a == b {
        return true;
    }
    if a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    let diff = a.iter().zip(b.iter()).position(|(x, y)| x != y);
    let Some(i) = diff else {
        return true;
    };
    if a.len() == b.len() {
        // Single substitution or adjacent transposition.
        a[i + 1..] == b[i + 1..]
            || (i + 1 < a.len() && a[i] == b[i + 1] && a[i + 1] == b[i] && a[i + 2..] == b[i + 2..])
    } else if a.len() + 1 == b.len() {
        a[i..] == b[i + 1..]
    } else {
        a[i + 1..] == b[i..]
    }
}

fn token_exact_or_prefix(token: &str, word: &str, word_stem: &str) -> bool {
    token == word
        || token.starts_with(word)
        || stem(token) == word_stem
        || (word_stem.len() >= 3 && token.starts_with(word_stem))
}

fn token_fuzzy(token: &str, word: &str, word_stem: &str) -> bool {
    if token.len() >= 4 && word.len() >= 4 && within_edit_distance_one(token, word) {
        return true;
    }
    let token_stem = stem(token);
    token_stem.len() >= 4 && word_stem.len() >= 4 && within_edit_distance_one(&token_stem, word_stem)
}

/// Relevance tier for a single lowercased search word against one tool entry.
/// Lower is a stronger match:
/// - 0: exact/prefix (or stemmed) match on title or href segment, or exact name
/// - 1: exact/prefix (or stemmed) match on name segment or aliases
/// - 2: substring on title/name/href/aliases/mcp_names, or fuzzy on title/href
/// - 3: fuzzy on name/aliases
/// - 4: match in description only
fn word_tier(entry: &control_context::Tool, word: &str) -> Option<u8> {
    let word_stem = stem(word);
    let title = entry.title.to_lowercase();
    let name = entry.name.to_lowercase();
    let href = entry.href.map(str::to_lowercase);
    if title == word
        || name == word
        || split_tokens(&title).any(|t| token_exact_or_prefix(t, word, &word_stem))
        || href
            .as_deref()
            .is_some_and(|h| href_tokens(h).any(|t| token_exact_or_prefix(t, word, &word_stem)))
    {
        return Some(0);
    }
    let aliases = entry.aliases.to_lowercase();
    if split_tokens(&name).any(|t| token_exact_or_prefix(t, word, &word_stem))
        || split_tokens(&aliases).any(|t| token_exact_or_prefix(t, word, &word_stem))
    {
        return Some(1);
    }
    if title.contains(word)
        || name.contains(word)
        || aliases.contains(word)
        || href.as_deref().is_some_and(|h| h.contains(word))
        || entry.mcp_names.iter().any(|m| {
            let mcp = m.name.to_lowercase();
            mcp.contains(word) || (word_stem.len() >= 3 && mcp.contains(word_stem.as_ref()))
        })
        || split_tokens(&title).any(|t| token_fuzzy(t, word, &word_stem))
        || href
            .as_deref()
            .is_some_and(|h| href_tokens(h).any(|t| token_fuzzy(t, word, &word_stem)))
    {
        return Some(2);
    }
    if split_tokens(&name).any(|t| token_fuzzy(t, word, &word_stem))
        || split_tokens(&aliases).any(|t| token_fuzzy(t, word, &word_stem))
    {
        return Some(3);
    }
    let description = entry.description.to_lowercase();
    if description.contains(word) || split_tokens(&description).any(|t| token_exact_or_prefix(t, word, &word_stem)) {
        return Some(4);
    }
    None
}

pub(crate) fn matched_entries(
    words: &[String],
    selected: Option<&BTreeSet<String>>,
) -> Vec<&'static control_context::Tool> {
    let candidates = control_context::TOOLS
        .iter()
        .enumerate()
        .filter(|(_, tool)| tool.available && selected.is_none_or(|ids| ids.contains(tool.name)));
    if words.is_empty() {
        let mut entries = candidates.collect::<Vec<_>>();
        entries.sort_by_key(|(idx, entry)| (entry.href.is_none(), *idx));
        return entries.into_iter().map(|(_, entry)| entry).collect();
    }
    let mut ranked = candidates
        .filter_map(|(idx, entry)| {
            let mut sum = 0usize;
            let mut worst = 0u8;
            for word in words {
                let tier = word_tier(entry, word)?;
                sum += usize::from(tier);
                worst = worst.max(tier);
            }
            Some(((sum, worst, entry.href.is_none(), idx), entry))
        })
        .collect::<Vec<_>>();
    ranked.sort_by_key(|(key, _)| *key);
    ranked.into_iter().map(|(_, entry)| entry).collect()
}

pub fn render(query: &str, words: &[String], lens: &LensFilter) -> String {
    let clear = if query.trim().is_empty() {
        ""
    } else {
        "<a class='tool-search-clear' href='/?view=tools' aria-label='Clear search' title='Clear search'>×</a>"
    };
    let mut html = format!(
        "<h2>Tools</h2><form class='tool-search' method='get' action='/' role='search'><input type='hidden' name='view' value='tools'><input type='search' name='q' value='{}' placeholder='Search tools · lens:engineering' aria-label='Search tools' maxlength='500'>{clear}<button class='primary'>Search</button></form>",
        escape(query)
    );
    let selected = match lens {
        LensFilter::Any => None,
        LensFilter::Tools(tools) => Some(tools),
        LensFilter::Unknown => {
            html.push_str("<p role='status'>Unknown or unresolved lens.</p>");
            return html;
        }
    };
    let entries = matched_entries(words, selected);
    html.push_str("<div class='tool-cards'>");
    for entry in &entries {
        html.push_str("<article class='record'><h3>");
        if let Some(href) = entry.href {
            html.push_str(&format!("<a href='{}'>{} ↗</a>", escape(href), escape(entry.title)));
        } else {
            html.push_str(&escape(entry.title));
        }
        html.push_str(&format!(
            "</h3><p class='muted'>{}</p></article>",
            escape(entry.description)
        ));
    }
    html.push_str("</div>");
    if entries.is_empty() {
        html.push_str("<p class='muted' role='status'>No tools found.</p>");
    }
    html
}

#[cfg(test)]
mod tests;
