//! A note's name, its front matter (Obsidian properties) and its `[[links]]`.

/// A note's name as links and lookups match it: trimmed, lowercase, without
/// a trailing `.md`. Never empty.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Name(String);
impl Name {
    pub fn of(text: &str) -> Option<Self> {
        let lower = text.trim().to_lowercase();
        let key = lower.strip_suffix(".md").unwrap_or(&lower).trim();
        (!key.is_empty()).then(|| Self(key.to_owned()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What a note records, as the `type` property names it. A note without one
/// (or with another value) has no kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    /// About the operator: role, preferences, standing directions.
    User,
    /// Guidance the operator gave on how to work.
    Feedback,
    /// Facts about the work in progress.
    Project,
    /// Where things are: links, paths, references.
    Reference,
}
impl Kind {
    pub const ALL: [Self; 4] = [Self::User, Self::Feedback, Self::Project, Self::Reference];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Feedback => "feedback",
            Self::Project => "project",
            Self::Reference => "reference",
        }
    }
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == text.trim())
    }
}

/// A note's body read once: its front matter's description and kind, and the
/// Markdown after the front matter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Note<'a> {
    pub description: Option<&'a str>,
    pub kind: Option<Kind>,
    /// Whether the body starts with front matter.
    pub front_matter: bool,
    pub content: &'a str,
}
impl<'a> Note<'a> {
    /// Front matter is a leading `---` line up to the next `---` line. Its
    /// `description` and `type` keys are read at any indentation (the first
    /// of each wins), so nested metadata blocks are understood too.
    pub fn parse(body: &'a str) -> Self {
        let Some((matter, content)) = split(body) else {
            return Self {
                description: None,
                kind: None,
                front_matter: false,
                content: body,
            };
        };
        let value = |key: &str| {
            matter
                .lines()
                .filter_map(|line| line.trim().split_once(':'))
                .find(|(k, _)| k.trim() == key)
                .map(|(_, v)| unquote(v.trim()))
                .filter(|v| !v.is_empty())
        };
        Self {
            description: value("description"),
            kind: value("type").and_then(Kind::parse),
            front_matter: true,
            content,
        }
    }
}
fn split(body: &str) -> Option<(&str, &str)> {
    let rest = body.strip_prefix("---\n").or_else(|| body.strip_prefix("---\r\n"))?;
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            let content = &rest[offset + line.len()..];
            return Some((&rest[..offset], content.trim_start_matches(['\n', '\r'])));
        }
        offset += line.len();
    }
    None
}
fn unquote(value: &str) -> &str {
    ['"', '\'']
        .into_iter()
        .find_map(|q| value.strip_prefix(q).and_then(|v| v.strip_suffix(q)))
        .unwrap_or(value)
}
/// A body with front matter holding `description` and `type`, then `content`.
/// Without either, the content alone.
pub fn compose(description: Option<&str>, kind: Option<Kind>, content: &str) -> String {
    let description = description.map(str::trim).filter(|d| !d.is_empty());
    if description.is_none() && kind.is_none() {
        return content.to_owned();
    }
    let lines: String = description
        .map(|d| format!("description: {}\n", quote(d)))
        .into_iter()
        .chain(kind.map(|k| format!("type: {}\n", k.as_str())))
        .collect();
    format!("---\n{lines}---\n\n{content}")
}
fn quote(text: &str) -> String {
    let line = text.replace(['\n', '\r'], " ");
    format!("\"{}\"", line.replace('"', "'"))
}

/// One `[[target]]`, `[[target|label]]` or `[[target#heading]]` link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub target: Name,
}
/// The distinct links in `content`, in the order they first appear.
pub fn links(content: &str) -> Vec<Link> {
    content
        .split("[[")
        .skip(1)
        .filter_map(|part| part.split_once("]]"))
        .filter_map(|(inner, _)| inner.split(['|', '#']).next().and_then(Name::of))
        .fold(Vec::new(), crate::distinct)
        .into_iter()
        .map(|target| Link { target })
        .collect()
}
