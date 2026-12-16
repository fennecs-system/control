//! The Bots page graveyard: bots that were stopped and spawned agent chats
//! whose work has ended, newest first. One pass over runs and chats per
//! request projects every dead chat, so a search covers the whole history;
//! only one page of rows is formatted. `GET /bots/graveyard` returns the next
//! page as an HTML fragment the client appends on Load more; without the
//! client the same cursor is a link.
use crate::State;
use crate::runtime::RunStatus;
use control_web::graveyard as view;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

/// Rows rendered per page, server-side and per Load more.
pub const PAGE: usize = view::PAGE;
/// Longest accepted search text, in characters.
pub const QUERY_CHARS: usize = 100;

/// The visitor's Bots page query: the page search, which filters live task
/// trees and the graveyard alike, and the dead chat after which the graveyard
/// page starts. Unknown cursors start at the newest row.
#[derive(Default)]
pub struct Query {
    pub search: String,
    pub older: Option<String>,
}
impl Query {
    pub fn from(fields: &HashMap<String, String>) -> Self {
        Self {
            search: fields
                .get("q")
                .map(|q| q.trim().chars().take(QUERY_CHARS).collect())
                .unwrap_or_default(),
            older: fields.get("older").filter(|id| crate::chat::valid_id(id)).cloned(),
        }
    }
}

/// Why a dead chat stopped, from its latest run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Stopped,
    Finished,
    Cancelled,
    Failed,
    Timeout,
    StepLimit,
    Interrupted,
}
impl Reason {
    pub fn label(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Finished => "finished",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
            Self::Timeout => "timeout",
            Self::StepLimit => "step limit",
            Self::Interrupted => "interrupted",
        }
    }
    fn of(run: Option<&crate::runtime::Run>, bot: bool) -> Self {
        use crate::attempt_control::Termination;
        let Some(run) = run else { return Self::Stopped };
        match &run.status {
            RunStatus::Cancelled => Self::Cancelled,
            RunStatus::Interrupted => Self::Interrupted,
            RunStatus::Failed | RunStatus::Blocked => match run.attempts.last().and_then(|attempt| attempt.termination)
            {
                Some(Termination::TimedOut) => Self::Timeout,
                Some(Termination::StepLimit) => Self::StepLimit,
                Some(Termination::Cancelled) => Self::Cancelled,
                _ => Self::Failed,
            },
            _ if bot => Self::Stopped,
            _ => Self::Finished,
        }
    }
}

/// One dead bot or agent chat.
pub struct Grave<'a> {
    pub chat: &'a crate::chat::Session,
    pub name: Cow<'a, str>,
    pub bot: bool,
    pub reason: Reason,
    /// Unix seconds its latest turn ended, when it ran one.
    pub stopped: Option<u64>,
    /// Position of its latest run: orders chats that stopped in the same second.
    order: usize,
}

/// Every dead chat matching `search`, newest first. A chat is dead when it ran
/// a bot turn or was spawned by another chat, is not a defined bot and has no
/// active run. Costs one pass over runs, one over chats, and a sort.
pub fn dead<'a>(state: &'a State, search: &str) -> Vec<Grave<'a>> {
    let mut latest: HashMap<&str, (usize, &crate::runtime::Run)> = HashMap::new();
    let mut bots: HashSet<&str> = HashSet::new();
    for (index, run) in state.runtime.runs.iter().enumerate() {
        if let Some(chat) = run.chat_id.as_deref() {
            latest.insert(chat, (index, run));
            if run.bot_turn.is_some() {
                bots.insert(chat);
            }
        }
    }
    let needle = search.to_lowercase();
    let callsigns = crate::callsigns::all(&state.chats);
    let mut graves: Vec<_> = state
        .chats
        .iter()
        .zip(callsigns)
        .filter_map(|(chat, callsign)| {
            let bot = bots.contains(chat.id.as_str());
            let run = latest.get(chat.id.as_str()).copied();
            // Ephemeral one-shot subagents do not enter the suspended bots yard,
            // and an agent chat that never ran has nothing to remember.
            if chat.is_ephemeral()
                || !(bot || (chat.parent_chat.is_some() && run.is_some()))
                || crate::bots::defined(state, &chat.id)
                || run.is_some_and(|(_, run)| run.status.is_active())
            {
                return None;
            }
            let name = crate::callsigns::label(chat, callsign);
            if !needle.is_empty()
                && !name.to_lowercase().contains(&needle)
                && !chat.title.to_lowercase().contains(&needle)
            {
                return None;
            }
            let stopped = run
                .and_then(|(_, run)| run.attempts.last())
                .map(|attempt| attempt.started_unix.saturating_add(attempt.elapsed_ms / 1000));
            Some(Grave {
                chat,
                name,
                bot,
                reason: Reason::of(run.map(|(_, run)| run), bot),
                stopped,
                order: run.map_or(0, |(index, _)| index + 1),
            })
        })
        .collect();
    graves.sort_unstable_by_key(|grave| std::cmp::Reverse((grave.stopped, grave.order)));
    graves
}

/// Where a page of graves starts. A cursor that no longer names a dead chat
/// (it was revived, or never was one) is `Gone`.
enum Start {
    Newest,
    After(usize),
    Gone,
}
impl Start {
    fn of(graves: &[Grave<'_>], older: Option<&str>) -> Self {
        older.map_or(Self::Newest, |id| {
            graves
                .iter()
                .position(|grave| grave.chat.id == id)
                .map_or(Self::Gone, Self::After)
        })
    }
}

/// The rows after the row at `after`, at most [`PAGE`], and the next page's
/// cursor with the number of rows after this page.
fn page<'g, 'a>(graves: &'g [Grave<'a>], after: Option<usize>) -> (&'g [Grave<'a>], Option<(&'g str, usize)>) {
    let range = crate::pagination::following(graves.len(), after, PAGE);
    let rows = &graves[range.clone()];
    let next = rows
        .last()
        .filter(|_| range.end < graves.len())
        .map(|grave| (grave.chat.id.as_str(), graves.len() - range.end));
    (rows, next)
}

pub(crate) fn when(seconds: u64) -> String {
    view::when(seconds)
}

fn clip(text: &str, limit: usize) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    if line.chars().count() <= limit {
        line.to_owned()
    } else {
        format!("{}…", line.chars().take(limit - 1).collect::<String>())
    }
}

/// The page's stones followed by the next-page slot, if any: the fragment the
/// Load more click swaps in for the previous slot.
#[cfg(test)]
pub fn rows(graves: &[Grave<'_>], query: &Query) -> String {
    Stones::of(graves, query).render()
}
/// One page of headstones and what follows it, copied out of state so the
/// rows can be rendered by `control_web::graveyard` after the state lock is released.
pub struct Stones(view::Stones);
impl Stones {
    /// The page `query` selects for a full Bots page: a stale cursor shows the
    /// newest rows.
    pub fn of(graves: &[Grave<'_>], query: &Query) -> Self {
        match Start::of(graves, query.older.as_deref()) {
            Start::After(index) => Self::after(graves, Some(index), &query.search),
            Start::Newest | Start::Gone => Self::after(graves, None, &query.search),
        }
    }
    /// The page a Load more click appends: a stale cursor appends no rows.
    pub fn more(graves: &[Grave<'_>], query: &Query) -> Self {
        match Start::of(graves, query.older.as_deref()) {
            Start::Newest => Self::after(graves, None, &query.search),
            Start::After(index) => Self::after(graves, Some(index), &query.search),
            Start::Gone => Self(view::Stones {
                rows: Vec::new(),
                next: view::Next::Changed,
                search: query.search.clone(),
            }),
        }
    }
    fn stone(grave: &Grave<'_>) -> view::Stone {
        view::Stone {
            id: grave.chat.id.clone(),
            name: grave.name.clone().into_owned(),
            objective: clip(&grave.chat.title, 120),
            bot: grave.bot,
            reason: grave.reason.label(),
            stopped: grave.stopped,
        }
    }
    fn after(graves: &[Grave<'_>], after: Option<usize>, search: &str) -> Self {
        let (rows, next) = page(graves, after);
        Self(view::Stones {
            rows: rows.iter().map(Self::stone).collect(),
            next: next.map_or(view::Next::End, |(id, remaining)| view::Next::More {
                cursor: id.to_owned(),
                remaining,
            }),
            search: search.to_owned(),
        })
    }
    pub fn render(&self) -> String {
        self.0.render()
    }
}

/// The graveyard: the ground beneath the live task trees on the Bots page,
/// with the dead bots' headstones (the page selected by `query`, whose search
/// the page's one search box sets).
#[cfg(test)]
pub fn render(state: &State, query: &Query) -> String {
    Yard::of(state, query).render()
}
/// What the graveyard shows: how many dead chats match, and one page of them.
pub struct Yard(view::Yard);
impl Yard {
    pub fn of(state: &State, query: &Query) -> Self {
        let (bots, subagents): (Vec<_>, Vec<_>) = dead(state, &query.search).into_iter().partition(|grave| grave.bot);
        Self(view::Yard {
            total: bots.len(),
            stones: Stones::of(&bots, query).0,
            subagents_total: subagents.len(),
            subagents: subagents.iter().take(PAGE).map(Stones::stone).collect(),
        })
    }
    pub fn render(&self) -> String {
        self.0.render()
    }
}

/// `GET /bots/graveyard`: the page a Load more click appends, rows only.
pub(crate) const NEXT_PAGE: crate::Read<Query, Stones> = crate::Read {
    view: |state, query| {
        let bots: Vec<_> = dead(state, &query.search).into_iter().filter(|g| g.bot).collect();
        Stones::more(&bots, &query)
    },
    render: |stones| crate::Reply {
        status: "200 OK",
        mime: "text/html; charset=utf-8",
        body: stones.render(),
        extra: String::new(),
        policy: control_http::Policy::Embedded,
    },
};

#[cfg(test)]
use view::{MARKER_SYMBOL, REVIVE};

#[cfg(test)]
mod tests;
