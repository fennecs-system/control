//! Bot status formatting, live forest overview, and Bots page projection.
use super::*;

fn format_daily_at(scheduled: Option<&scheduled::Task>, minute_of_day_utc: u16) -> String {
    if let Some(task) = scheduled
        && task.schedule().minute_of_day_utc() == Some(minute_of_day_utc)
    {
        return task.schedule().describe();
    }
    format!(
        "daily at {:02}:{:02} UTC",
        minute_of_day_utc / 60,
        minute_of_day_utc % 60
    )
}

pub(crate) fn schedule_summary(state: &State, chat: &str, definition: &Definition) -> Option<String> {
    let scheduled = state
        .chats
        .iter()
        .find(|c| c.id == chat)
        .and_then(|c| c.scheduled_task.as_deref());
    let parts = definition
        .sources
        .iter()
        .filter_map(|source| match source {
            Source::Timer { every_ms } => Some(format!("every {} min", every_ms / 60_000)),
            Source::DailyAt { minute_of_day_utc } => Some(format_daily_at(scheduled, *minute_of_day_utc)),
            Source::Cron { expr, timezone, .. } => Some(format!("cron {} ({})", expr.as_str(), timezone.name())),
            Source::Topic(_) => None,
        })
        .collect::<Vec<_>>();
    (!parts.is_empty()).then(|| parts.join(", "))
}

pub(crate) fn status(state: &State, chat: &str) -> Option<String> {
    let id = bot(chat);
    let status = state.bots.supervisor.status(&id)?;
    let definition = state
        .bots
        .supervisor
        .definitions()
        .find(|definition| definition.bot == id)?;
    let chat_session = state.chats.iter().find(|c| c.id == chat);
    let stuck = if chat_session
        .and_then(|c| c.continuity.as_ref())
        .is_some_and(|c| c.checkpointing.reported)
    {
        " · cannot checkpoint"
    } else {
        ""
    };
    let scheduled = chat_session.and_then(|c| c.scheduled_task.as_deref());
    let mut sources = definition
        .sources
        .iter()
        .map(|source| match source {
            Source::Topic(Topic { kind, name }) if kind == "room" => format!("room #{name}"),
            Source::Topic(Topic { kind, name }) if kind == lifecycle::KIND => format!("team facts for {name}"),
            Source::Topic(Topic { kind, name }) if kind == lifecycle::DONE_KIND => {
                format!("team completion for {name}")
            }
            Source::Topic(Topic { kind, name }) if kind == lifecycle::ASK_KIND => format!("questions from team {name}"),
            Source::Topic(Topic { kind, .. }) if kind == lifecycle::NODE_KIND => "node pathology facts".into(),
            Source::Topic(Topic { kind, name }) => format!("{kind} {name}"),
            Source::Timer { every_ms } => format!("every {} min", every_ms / 60_000),
            Source::DailyAt { minute_of_day_utc } => format_daily_at(scheduled, *minute_of_day_utc),
            Source::Cron { expr, timezone, .. } => format!("cron {} ({})", expr.as_str(), timezone.name()),
        })
        .collect::<Vec<_>>()
        .join(", ");
    if sources.is_empty() {
        sources = "no sources".into();
    }
    // An outstanding supervisor request may still be queued, or may continue
    // running after pause. Project intent and actual execution independently.
    let activity = if matches!(status, Status::WaitingTurn | Status::Paused) {
        state
            .runtime
            .runs
            .iter()
            .rev()
            .find(|run| run.chat_id.as_deref() == Some(chat) && run.status.is_active())
            .map(|run| &run.status)
    } else {
        None
    };
    let state = match status {
        _ if status != Status::Stopping && state.bots.supervisor.paused(&id) => match activity {
            Some(RunStatus::Running) => "paused · current turn running",
            Some(RunStatus::Cancelling) => "paused · current turn stopping",
            _ => "paused",
        },
        Status::Ready => "sleeping",
        Status::WaitingTurn => match activity {
            Some(RunStatus::Running) => "working",
            Some(RunStatus::Cancelling) => "stopping current turn",
            Some(RunStatus::Queued) => "queued",
            Some(RunStatus::Waiting) => "waiting for decision",
            _ => "waiting for turn result",
        },
        Status::Paused => "paused",
        Status::Stopping => "stopping",
    };
    let label = if definition.restart == Restart::Temporary {
        "Wake once"
    } else {
        kind(definition)
    };
    Some(format!("{label} · {state} · {sources}{stuck}"))
}

/// What a persistent bot's definition runs as, by what it hears: the name its
/// status and its notes carry.
pub(super) fn kind(definition: &Definition) -> &'static str {
    if lifecycle::immune(definition) {
        "Antibody"
    } else if lifecycle::accepts(definition) {
        "Acceptance check"
    } else if lifecycle::monitors(definition) {
        "Monitor"
    } else if lifecycle::advises(definition) {
        "Advisor"
    } else {
        "Bot"
    }
}

pub(crate) fn background_allowed(state: &State, chat: &str) -> bool {
    !state.bots.supervisor.paused(&bot(chat)) && state.bots.supervisor.status(&bot(chat)) != Some(Status::Stopping)
}

/// The live forest: task trees with their bots, agents, services and
/// processes that `search` matches (all of them without a search), or why
/// there are none. The page renders it via [`page`]; tests and benchmarks
/// call it alone.
#[cfg(test)]
pub(crate) fn overview(state: &State, search: &str) -> String {
    forest(crate::process_tree::render(state, search), search)
}
fn forest(tree: Option<String>, search: &str) -> String {
    match tree {
        Some(tree) => tree,
        None if search.is_empty() => "<p class='forest-empty'>No bots, services or active agents. Use /bot on in a DM or approve a bot request.</p>".into(),
        None => "<p class='forest-empty'>No live bots match that search.</p>".into(),
    }
}
/// The whole Bots page: one toolbar row (tabs, one search over live and
/// suspended bots, and the tree's zoom slot when there is a tree), then one
/// scene with the live task trees and their connections graph above, the
/// collapsible connections table directly beneath the graph, and the suspended
/// bots list below them, followed by queued turns.
pub(crate) fn page(state: &State, query: &crate::graveyard::Query) -> String {
    Page::of(state, query).render()
}
/// What the Bots page shows, copied out of state in one critical section so
/// the page renders after the state lock is released.
pub(crate) struct Page {
    search: String,
    forest: crate::process_tree::Forest,
    graveyard: crate::graveyard::Yard,
    flows: connections::Flows,
    queued: crate::runtime::Queued,
}
impl Page {
    pub(crate) fn of(state: &State, query: &crate::graveyard::Query) -> Self {
        let flows = connections::Flows::of(state, &query.search);
        Self {
            search: query.search.clone(),
            forest: crate::process_tree::Forest::of_with_flows(state, &query.search, &flows),
            graveyard: crate::graveyard::Yard::of(state, query),
            flows,
            queued: crate::runtime::Queued::of(&state.runtime),
        }
    }
    pub(crate) fn render(&self) -> String {
        let clear = if self.search.is_empty() {
            ""
        } else {
            "<a href='/?view=agents'>Clear</a>"
        };
        let search = format!(
            "<form class='bots-search' method='get' action='/' role='search'><input type='hidden' name='view' value='agents'><input type='search' name='q' value='{}' maxlength='{}' placeholder='Search live and suspended bots by name or objective' aria-label='Search live and suspended bots by name or objective'><button>Search</button>{clear}</form>",
            crate::escape(&self.search),
            crate::graveyard::QUERY_CHARS,
        );
        let tree = self.forest.render();
        let zoom = if tree.is_some() {
            crate::process_tree::ZOOM_SLOT
        } else {
            ""
        };
        let mut html = format!(
            "<div class='section-heading'><h2>Bots</h2></div>{}<div class='bots-scene'>{}<p class='muted tiny'>{}</p>{}{}</div>",
            crate::navigation::bots_toolbar(false, &search, zoom),
            forest(tree, &self.search),
            crate::process_tree::LEGEND,
            self.flows.render(),
            self.graveyard.render(),
        );
        html.push_str(&self.queued.render());
        html
    }
}
