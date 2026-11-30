//! A note's Markdown read into typed blocks, for a page to render. A small
//! subset: headings, paragraphs, bullet and numbered items, quotes, fenced code
//! and rules, with inline code, strong text and `[[links]]`. Anything else is
//! plain text, so no input can produce markup.
use crate::Name;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    /// Level 1–6.
    Heading(u8, Vec<Inline>),
    Paragraph(Vec<Inline>),
    /// A bullet or numbered item, with its nesting depth.
    Item(usize, Vec<Inline>),
    Quote(Vec<Inline>),
    Code(String),
    Rule,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inline {
    Text(String),
    Code(String),
    Strong(String),
    /// `[[target|label]]`: the label as written, or the target.
    Link(Name, String),
}

/// The blocks of `content` (a note body after its front matter).
pub fn blocks(content: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut paragraph: Vec<&str> = Vec::new();
    let mut code: Option<Vec<&str>> = None;
    let flush = |paragraph: &mut Vec<&str>, out: &mut Vec<Block>| {
        if !paragraph.is_empty() {
            out.push(Block::Paragraph(inline(&paragraph.join(" "))));
            paragraph.clear();
        }
    };
    for line in content.lines() {
        if let Some(lines) = code.as_mut() {
            if line.trim_start().starts_with("```") {
                out.push(Block::Code(lines.join("\n")));
                code = None;
            } else {
                lines.push(line);
            }
            continue;
        }
        let trimmed = line.trim();
        let depth = (line.len() - line.trim_start().len()) / 2;
        let block = if trimmed.starts_with("```") {
            flush(&mut paragraph, &mut out);
            code = Some(Vec::new());
            continue;
        } else if trimmed.is_empty() {
            None
        } else if let Some(heading) = heading(trimmed) {
            Some(heading)
        } else if ["---", "***", "___"].contains(&trimmed) {
            Some(Block::Rule)
        } else if let Some(item) = item(trimmed) {
            Some(Block::Item(depth, inline(item)))
        } else if let Some(quote) = trimmed.strip_prefix('>') {
            Some(Block::Quote(inline(quote.trim())))
        } else {
            paragraph.push(trimmed);
            continue;
        };
        flush(&mut paragraph, &mut out);
        out.extend(block);
    }
    flush(&mut paragraph, &mut out);
    if let Some(lines) = code {
        out.push(Block::Code(lines.join("\n")));
    }
    out
}
fn heading(line: &str) -> Option<Block> {
    let level = line.chars().take_while(|c| *c == '#').count();
    let text = line[level..].strip_prefix(' ')?;
    (1..=6)
        .contains(&level)
        .then(|| Block::Heading(level as u8, inline(text.trim())))
}
fn item(line: &str) -> Option<&str> {
    ["- ", "* ", "+ "]
        .iter()
        .find_map(|bullet| line.strip_prefix(bullet))
        .or_else(|| {
            let digits = line.chars().take_while(char::is_ascii_digit).count();
            (digits > 0).then(|| line[digits..].strip_prefix(". ")).flatten()
        })
}
/// Inline spans: `code`, **strong** and [[links]]; the rest is text.
pub fn inline(text: &str) -> Vec<Inline> {
    let mut out = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let next = [("`", "`"), ("**", "**"), ("[[", "]]")]
            .into_iter()
            .filter_map(|(open, close)| {
                let start = rest.find(open)?;
                let end = rest[start + open.len()..].find(close)? + start + open.len();
                Some((start, open, end, close))
            })
            .min_by_key(|(start, ..)| *start);
        let Some((start, open, end, close)) = next else {
            out.push(Inline::Text(rest.to_owned()));
            break;
        };
        if start > 0 {
            out.push(Inline::Text(rest[..start].to_owned()));
        }
        let inner = &rest[start + open.len()..end];
        out.push(match open {
            "`" => Inline::Code(inner.to_owned()),
            "**" => Inline::Strong(inner.to_owned()),
            _ => match inner.split(['|', '#']).next().and_then(Name::of) {
                Some(name) => {
                    let label = inner.split_once('|').map_or(inner, |(_, label)| label);
                    Inline::Link(name, label.trim().to_owned())
                }
                None => Inline::Text(format!("[[{inner}]]")),
            },
        });
        rest = &rest[end + close.len()..];
    }
    out
}
