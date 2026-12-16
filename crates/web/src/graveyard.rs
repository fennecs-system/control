//! Pure HTML/SVG renderer for the Bots page graveyard and Load more fragments.
use crate::html::escape;
use crate::usage::day_label;

/// Rows rendered per page, server-side and per Load more.
pub const PAGE: usize = 100;

/// One shared abstract marker, also reused by dynamically loaded rows.
const MARKER: &str = "grave-hexagon";
pub const MARKER_SYMBOL: &str = "<svg class='svg-defs' aria-hidden='true' focusable='false'><symbol id='grave-hexagon' viewBox='0 0 64 64'><path d='M32 8L52.785 20L52.785 44L32 56L11.215 44L11.215 20Z' fill='none' stroke='currentColor' stroke-width='2' stroke-linejoin='miter'/></symbol></svg>";

pub const REVIVE: &str = "Open its DM. Typing there resumes it: your message starts a new turn with its full history (/bot on keeps it running).";

/// What one headstone shows.
pub struct Stone {
    pub id: String,
    pub name: String,
    pub objective: String,
    pub bot: bool,
    pub reason: &'static str,
    pub stopped: Option<u64>,
}

/// What ends a page of headstones.
pub enum Next {
    /// The last dead chat is on this page.
    End,
    /// A Load more slot: the last row's chat and how many rows follow it.
    More { cursor: String, remaining: usize },
    /// The load-more cursor is no longer in the graveyard, so appending from
    /// the newest row would repeat stones: offer a reload instead.
    Changed,
}

/// One page of headstones and what follows it.
pub struct Stones {
    pub rows: Vec<Stone>,
    pub next: Next,
    pub search: String,
}

/// What the graveyard section shows.
pub struct Yard {
    pub total: usize,
    pub stones: Stones,
    /// Total persistent child subagents matching the query.
    pub subagents_total: usize,
    /// Bounded first page of persistent child subagents folded beneath top-level bots.
    pub subagents: Vec<Stone>,
}

pub fn when(seconds: u64) -> String {
    let day = seconds % 86_400;
    format!("{} {:02}:{:02} UTC", day_label(seconds), day / 3600, day % 3600 / 60)
}

fn encode_query_component(value: &str, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in value.as_bytes() {
        match b {
            b'*' | b'-' | b'.' | b'0'..=b'9' | b'A'..=b'Z' | b'_' | b'a'..=b'z' => out.push(b as char),
            b' ' => out.push('+'),
            _ => {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0f) as usize] as char);
            }
        }
    }
}

fn link(base: &str, query: &[(&str, &str)]) -> String {
    let mut out = String::from(base);
    let mut sep = '?';
    for (key, value) in query.iter().filter(|(_, value)| !value.is_empty()) {
        out.push(sep);
        sep = '&';
        encode_query_component(key, &mut out);
        out.push('=');
        encode_query_component(value, &mut out);
    }
    out
}

fn row(stone: &Stone) -> String {
    let id = escape(&stone.id);
    let name = escape(&stone.name);
    let objective = &stone.objective;
    let kind = if stone.bot { "bot" } else { "agent" };
    let about = if objective.is_empty() {
        format!("{name} ({kind}) · no objective recorded")
    } else {
        format!("{name} ({kind}) · {}", escape(objective))
    };
    let date = stone.stopped.map_or_else(
        || "<span class='grave-when'>never ran</span>".to_owned(),
        |seconds| {
            format!(
                "<time class='grave-when' datetime='{seconds}' title='{}'>{}</time>",
                when(seconds),
                day_label(seconds)
            )
        },
    );
    let reason = stone.reason;
    format!(
        "<li class='grave' data-reason='{reason}'><svg class='grave-marker' viewBox='0 0 64 64' aria-hidden='true'><use href='#{MARKER}'/></svg><a class='grave-name' href='/dm/{id}' title='{about}'>{name}</a><span class='grave-reason'>{reason}</span>{date}<a class='grave-revive' href='/dm/{id}' title='{REVIVE}'>resume ↗</a></li>"
    )
}

impl Stones {
    pub fn render(&self) -> String {
        let mut html = String::with_capacity(self.rows.len() * 420 + 200);
        for stone in &self.rows {
            html.push_str(&row(stone));
        }
        let search = self.search.as_str();
        match &self.next {
            Next::End => {}
            Next::More { cursor, remaining } => {
                let fetch = link("/bots/graveyard", &[("older", cursor), ("q", search)]);
                let page = link("/", &[("view", "agents"), ("older", cursor), ("q", search)]);
                html.push_str(&format!(
                    "<li class='graveyard-more' data-more='{}'><a href='{}#graveyard' title='{remaining} older'>Load {} more ↓</a></li>",
                    escape(&fetch),
                    escape(&page),
                    PAGE.min(*remaining)
                ));
            }
            Next::Changed => html.push_str(&format!(
                "<li class='graveyard-more'><a href='{}#graveyard'>The suspended list changed · reload ↻</a></li>",
                escape(&link("/", &[("view", "agents"), ("q", search)]))
            )),
        }
        html
    }
}

impl Yard {
    pub fn render(&self) -> String {
        let (total, search) = (self.total, &self.stones.search);
        let found = if search.is_empty() {
            format!(
                "{total} suspended {} · newest first",
                if total == 1 { "bot" } else { "bots" }
            )
        } else {
            format!(
                "{total} suspended {} for “{}”",
                if total == 1 { "match" } else { "matches" },
                escape(search)
            )
        };
        let list = if total == 0 {
            if self.subagents.is_empty() {
                format!(
                    "<p class='graveyard-empty'>{}</p>",
                    if search.is_empty() {
                        "No suspended bots. Stopped bots and finished agents appear here."
                    } else {
                        "No suspended bots match that search."
                    }
                )
            } else {
                String::new()
            }
        } else {
            format!("<ol class='graveyard-grid'>{}</ol>", self.stones.render())
        };
        let subagents = if self.subagents.is_empty() {
            String::new()
        } else {
            let count = self.subagents_total.max(self.subagents.len());
            let noun = if count == 1 { "subagent" } else { "subagents" };
            let open = if search.is_empty() { "" } else { " open" };
            let mut items = String::with_capacity(self.subagents.len() * 420 + 160);
            for stone in &self.subagents {
                items.push_str(&row(stone));
            }
            if let Some(remaining) = count.checked_sub(self.subagents.len()).filter(|&n| n > 0) {
                items.push_str(&format!(
                    "<li class='graveyard-more'><a href='/bots/history'>{remaining} older in History ↗</a></li>"
                ));
            }
            format!(
                "<details class='graveyard-subagents'{open}><summary>Subagents · {count} suspended {noun}</summary><ol class='graveyard-grid'>{items}</ol></details>"
            )
        };
        format!(
            "<section class='graveyard' id='graveyard' aria-labelledby='graveyard-title'>{MARKER_SYMBOL}<div class='graveyard-ground'><h2 id='graveyard-title'>Suspended</h2><span>{found}. <span title='{REVIVE}'>Typing in a suspended bot's DM resumes it.</span></span></div>{list}{subagents}</section>"
        )
    }
}
