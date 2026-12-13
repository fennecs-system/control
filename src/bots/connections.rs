//! The Bots page's Connections section: an adapter over [`super::flows`]. It
//! reads the flows' facts out of state through bounded windows (the read
//! snapshot), derives the view model with the pure [`derive`], and renders
//! it. Only this module sees `State`; the model and derivation never do.
//!
//! Cost: every source is read through a bound, so a page view does the same
//! work however long the node has run. Agent message receipts are capped where
//! they are admitted (`MAX_SENT`), ports and web grants are capped, and room
//! posts and turns are read from their newest [`POSTS`] and [`TURNS`] only;
//! the page says counts cover those windows. Running totals kept where each
//! message is admitted would count all history, but would add persisted state
//! and a rollback path to every source for a view that only needs recent work.
use super::flows::{Bot, BotFlows, Endpoint, Fact, FlowKind, Host, PortName, RoomName, Tokens, derive};
use crate::State;
use crate::application::messages::MAX_SENT;
use crate::design::UnixSeconds;
use control_bot::{ChatId, Source, Topic};
use std::collections::{HashMap, HashSet};

/// Room posts read, newest first.
pub(crate) const POSTS: usize = 1024;
/// Turns read, newest first: the runs the archive keeps hot.
pub(crate) const TURNS: usize = crate::storage::archive::RECENT;

/// The Connections section of the Bots page, copied out of state.
pub(crate) struct Flows {
    bots: Vec<BotFlows>,
    /// Shown names of the chats the flows name.
    names: HashMap<ChatId, String>,
}
impl Flows {
    /// The bots the page `search` matches by shown name or objective, as the
    /// live trees match them (all bots without a search).
    pub(crate) fn of(state: &State, search: &str) -> Self {
        let empty = || Self {
            bots: Vec::new(),
            names: HashMap::new(),
        };
        if state.bots.supervisor.definitions().next().is_none() {
            return empty();
        }
        let labels: HashMap<&str, (std::borrow::Cow<'_, str>, &str)> = state
            .chats
            .iter()
            .zip(crate::callsigns::all(&state.chats))
            .map(|(chat, callsign)| {
                (
                    chat.id.as_str(),
                    (crate::callsigns::label(chat, callsign), chat.title.as_str()),
                )
            })
            .collect();
        let needle = search.to_lowercase();
        let bots = state
            .bots
            .supervisor
            .definitions()
            .filter(|definition| {
                needle.is_empty()
                    || labels.get(definition.chat.0.as_str()).is_some_and(|(name, title)| {
                        name.to_lowercase().contains(&needle) || title.to_lowercase().contains(&needle)
                    })
            })
            .map(|definition| Bot {
                chat: definition.chat.clone(),
                hears: definition
                    .sources
                    .iter()
                    .filter_map(|source| match source {
                        Source::Topic(Topic { kind, name }) if kind == "room" => Some(RoomName(name.clone())),
                        Source::Topic(_) | Source::Timer { .. } | Source::DailyAt { .. } | Source::Cron { .. } => None,
                    })
                    .collect(),
            })
            .collect::<Vec<_>>();
        if bots.is_empty() {
            return empty();
        }
        let bots = derive(&bots, facts(state, &bots));
        let names = bots
            .iter()
            .flat_map(|bot| {
                std::iter::once(&bot.bot).chain(bot.flows.iter().flat_map(|flow| {
                    [&flow.from, &flow.to].into_iter().filter_map(|end| match end {
                        Endpoint::Chat(chat) => Some(chat),
                        Endpoint::Room(_) | Endpoint::External(_) | Endpoint::Operator => None,
                    })
                }))
            })
            .filter_map(|chat| Some((chat.clone(), labels.get(chat.0.as_str())?.0.as_ref().to_owned())))
            .collect();
        Self { bots, names }
    }
    pub(crate) fn bots(&self) -> &[BotFlows] {
        &self.bots
    }
    pub(crate) fn chat_name<'a>(&'a self, chat: &'a ChatId) -> &'a str {
        self.names.get(chat).map_or(chat.0.as_str(), String::as_str)
    }
    /// Nothing without bots.
    pub(crate) fn render(&self) -> String {
        if self.bots.is_empty() {
            return String::new();
        }
        let cards = self.bots.iter().map(|bot| self.card(bot)).collect::<String>();
        let bot_count = self.bots.len();
        let flow_count: usize = self.bots.iter().map(|bot| bot.flows.len()).sum();
        let bot_word = if bot_count == 1 { "bot" } else { "bots" };
        let flow_word = if flow_count == 1 { "flow" } else { "flows" };
        format!(
            "<details class='bot-flows-details'><summary>Connections table · {bot_count} {bot_word} · {flow_count} {flow_word}</summary><section class='bot-flows' aria-label='Bot connections'><h3 class='form-title'>Connections</h3><p class='muted tiny'>Who each bot messages and hears, its rooms, ports and web grants, and what its turns spent. Counts cover the latest {MAX_SENT} agent messages, {POSTS} room posts and {TURNS} turns on the node.</p>{cards}</section></details>"
        )
    }
    fn card(&self, bot: &BotFlows) -> String {
        let rows = bot
            .flows
            .iter()
            .map(|flow| {
                let (way, other) = if flow.from == Endpoint::Chat(bot.bot.clone()) {
                    ("→ to", &flow.to)
                } else {
                    ("← from", &flow.from)
                };
                format!(
                    "<tr><td class='flow-way'>{way}</td><td>{}</td><td>{}</td><td class='flow-count'>{}</td><td class='muted'>{}</td></tr>",
                    self.endpoint(other),
                    kind(&flow.kind),
                    flow.count.0,
                    flow.last_seen
                        .map_or_else(|| "—".into(), |at| crate::graveyard::when(at.0)),
                )
            })
            .collect::<String>();
        let table = if rows.is_empty() {
            "<p class='muted tiny'>No messages, rooms, ports or web grants yet.</p>".to_owned()
        } else {
            format!(
                "<table><thead><tr><th>Way</th><th>With</th><th>Through</th><th class='flow-count'>Count</th><th>Last</th></tr></thead><tbody>{rows}</tbody></table>"
            )
        };
        format!(
            "<article class='record'><h3>{}</h3><p class='muted tiny'>{} tokens over {} turn{}</p>{table}</article>",
            self.chat(&bot.bot),
            crate::history_view::compact(bot.spent.tokens.0),
            bot.spent.turns.0,
            if bot.spent.turns.0 == 1 { "" } else { "s" },
        )
    }
    fn chat(&self, chat: &ChatId) -> String {
        let name = crate::escape(self.names.get(chat).map_or(chat.0.as_str(), String::as_str));
        if crate::chat::valid_id(&chat.0) {
            format!("<a href='/dm/{}'>{name}</a>", chat.0)
        } else {
            name
        }
    }
    fn endpoint(&self, end: &Endpoint) -> String {
        match end {
            Endpoint::Chat(chat) => self.chat(chat),
            Endpoint::Room(RoomName(room)) => {
                let room = crate::escape(room);
                format!("<a href='/?view=rooms&amp;channel={room}'>#{room}</a>")
            }
            Endpoint::External(Host(host)) => format!("{} <span class='tag'>external</span>", crate::escape(host)),
            Endpoint::Operator => "operator machine".into(),
        }
    }
}
fn kind(kind: &FlowKind) -> String {
    match kind {
        FlowKind::Message => "message".into(),
        FlowKind::Note => "observer note".into(),
        FlowKind::Post => "room post".into(),
        FlowKind::Hears => "hears room".into(),
        FlowKind::Port(PortName(name)) => format!("port {}", crate::escape(name)),
        FlowKind::Web => "web grant".into(),
    }
}

/// Every fact the windows hold. Senders and post times come from the turns
/// that sent them, found by id.
pub(crate) fn facts(state: &State, bots: &[Bot]) -> Vec<Fact> {
    let runs = &state.runtime.runs;
    let at = |run: &crate::runtime::Run| run.created_ms().map(|ms| UnixSeconds(ms / 1000));
    let messages = state.agent_messages.iter().filter_map(|sent| {
        let origin = runs.get(&sent.origin)?;
        Some(Fact::Message {
            from: ChatId(origin.chat_id.clone()?),
            to: ChatId(sent.chat.clone()),
            note: sent.note,
            at: at(origin),
        })
    });
    let posts = state.collective.posts.iter().rev().take(POSTS).filter_map(|post| {
        Some(Fact::Post {
            from: ChatId(post.chat.clone()?),
            room: RoomName(post.room.clone()),
            at: post.run.as_deref().and_then(|run| runs.get(run)).and_then(at),
        })
    });
    let mut facts = messages
        .chain(posts)
        .chain(crate::ports::flow_facts(&state.ports))
        .chain(crate::web_access::flow_facts(&state.web_grants))
        .collect::<Vec<_>>();
    let chats: HashSet<&str> = bots.iter().map(|bot| bot.chat.0.as_str()).collect();
    // The ledger is fast only through `fold`/`for_each`.
    if let Some(recent) = runs.range(runs.len().saturating_sub(TURNS)..) {
        recent.for_each(|run| {
            if let Some(chat) = run.chat_id.as_deref().filter(|chat| chats.contains(chat)) {
                facts.push(Fact::Turn {
                    chat: ChatId(chat.to_owned()),
                    tokens: Tokens(crate::history_view::tokens(run).unwrap_or(0)),
                });
            }
        });
    }
    facts
}

#[cfg(test)]
mod tests;
