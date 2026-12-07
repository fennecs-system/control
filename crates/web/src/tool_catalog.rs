//! Pure HTML renderer for the Tools catalogue search page.
use crate::html::escape;
use std::collections::BTreeSet;

/// What `lens:` terms in a tool catalogue search allow.
pub enum LensFilter {
    Any,
    Tools(BTreeSet<String>),
    Unknown,
}

pub fn render(query: &str, words: &[String], lens: &LensFilter) -> String {
    let mut html = format!(
        "<h2>Tools</h2><form class='tool-search' method='get' action='/' role='search'><input type='hidden' name='view' value='tools'><input name='q' value='{}' placeholder='Search tools · lens:engineering' aria-label='Search tools' maxlength='500'><button class='primary'>Search</button></form>",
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
    html.push_str("<div class='tool-cards'>");
    let mut count = 0;
    for entry in control_context::TOOLS.iter().filter(|tool| tool.available) {
        let haystack = format!(
            "{} {} {} {} {}",
            entry.name,
            entry.title,
            entry.description,
            entry.aliases,
            entry.mcp_names.iter().map(|m| m.name).collect::<Vec<_>>().join(" ")
        )
        .to_lowercase();
        if !words.iter().all(|word| haystack.contains(word))
            || selected.is_some_and(|ids| !ids.contains(entry.name))
        {
            continue;
        }
        count += 1;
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
    if count == 0 {
        html.push_str("<p class='muted' role='status'>No tools found.</p>");
    }
    html
}
