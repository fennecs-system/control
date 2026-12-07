//! Pure HTML renderers for `/tools/rust` (Rust playground) and `/tools/search`
//! (web search) pages. Zero `State` or I/O dependency.
use crate::html::escape;

pub struct SearchHit<'a> {
    pub url: &'a str,
    pub title: &'a str,
    pub snippet: &'a str,
}

pub enum ToolOutcome<'a> {
    None,
    Rust {
        status: &'a str,
        output: &'a str,
    },
    Search {
        provider: &'a str,
        hits: Vec<SearchHit<'a>>,
    },
    Error(&'a str),
}

pub fn render_tool_page(is_rust: bool, input: &str, outcome: ToolOutcome<'_>) -> String {
    let mut content = if is_rust {
        format!(
            "<h2>Rust playground</h2><p class='muted'>Rust 2024 · standard library · offline</p><form method='post' action='/tools/rust'><textarea class='rust-source' name='code' required maxlength='16384' rows='12' aria-label='Rust source'>{}</textarea><button class='primary'>Run</button></form>",
            escape(input)
        )
    } else {
        format!(
            "<h2>Search</h2><form method='post' action='/tools/search'><label>Search the web<input name='query' required maxlength='500' value='{}'></label><button class='primary'>Search</button></form>",
            escape(input)
        )
    };
    match outcome {
        ToolOutcome::None => {}
        ToolOutcome::Rust { status, output } => content.push_str(&format!(
            "<p role='status'>{}</p><pre class='tool-output'>{}</pre>",
            escape(status),
            escape(output)
        )),
        ToolOutcome::Search { provider, hits } => {
            content.push_str(&format!(
                "<p class='muted' role='status'>{} · {} results · best effort</p>",
                escape(provider),
                hits.len(),
            ));
            for hit in hits {
                content.push_str(&format!(
                    "<article class='record'><h3><a href='{}' rel='noreferrer'>{}</a></h3><p>{}</p></article>",
                    escape(hit.url),
                    escape(hit.title),
                    escape(hit.snippet)
                ));
            }
        }
        ToolOutcome::Error(error) => content.push_str(&format!("<p role='alert'>{}</p>", escape(error))),
    }
    content
}
