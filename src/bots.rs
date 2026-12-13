//! Persistent bots: chats that sleep until events wake them. The pure
//! `control_bot::Supervisor` decides; this adapter feeds it room messages, turn
//! completions and time, and interprets its turn requests as ordinary queued
//! turns. Supervisor state, requested turns and queued runs share one checkpoint.
mod approvals;
pub(crate) mod connections;
mod control;
pub(crate) mod flows;
pub(crate) mod lifecycle;
mod page;
mod pathology;
mod reconciler;
pub(crate) mod scheduled;
mod tools;
pub(crate) mod tz;
mod wakes;
use crate::application::{effects::Effects, runs::Tx};
use crate::permissions::{AutoApproval, Mode};
use crate::runtime::RunKind;
use crate::runtime::RunStatus;
use crate::store::Store;
use crate::{State, identity, tool_registry::AttemptRef};
#[cfg(test)]
pub(crate) use approvals::{ACCEPTANCE_OFF, MONITOR_OFF, team_observer_offered};
pub(crate) use approvals::{
    ACCEPTANCE_TOOL, ADVISOR_OFF, ANTIBODY_OFF, ANTIBODY_TOOL, MONITOR_TOOL, Pending, TIMER_TOOL, active,
    antibodies_active, antibody_offered, antibody_offered_for, conditions, decide_operator, decision_revision,
    digest_id, execute, http, offered, offered_for, pending, pending_all, pending_chats, pending_count, pending_json,
    pending_panel, persona_request, team_gate, team_gene, team_observer_offered_for,
};
use approvals::{Approval, ApprovalState, Decision, advance, decide, root};
#[cfg(test)]
use approvals::{handle, handle_with, http_with_save};
pub(crate) use control::{Control, apply_control, arm, command, link_room, set_priority_at, set_surface_threshold_at};
#[cfg(test)]
use control::{arm_at, command_at};
use control::{define, start};
use control_bot::{BotId, Budget, ChatId, Definition, Event, Priority, Restart, Source, Status, Topic, TurnId};
use control_effect::machine::{Machine, Now, Planned};
pub use lifecycle::Facts;
use page::kind;
#[cfg(test)]
pub(crate) use page::overview;
pub(crate) use page::{Page, background_allowed, page, schedule_summary, status};
#[cfg(test)]
pub use reconciler::reconcile;
pub(crate) use reconciler::reconcile_staged;
#[cfg(test)]
use reconciler::{needs_recovery, queue, reconcile_at, reconcile_with_wake_at};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io;
pub use tools::{BotCall, BotOps, Tools};
#[cfg(test)]
pub(crate) use wakes::{PROVIDER_NOTE, STEP_LIMIT_NOTE, TIMEOUT_NOTE, UNSEEN_RANGE};
pub(crate) use wakes::{acceptance, advice, answer, patrol};
use wakes::{
    active_since, describe, digest_ms, drifted, objective, pending_watch_events, posts, recovery_note, stopped_by,
    timed_out, timeout_note, watch_events, watch_sources,
};

const COOLDOWN_MS: u64 = 30_000;
const WINDOW_MS: u64 = 3_600_000;
const TURNS_PER_WINDOW: u32 = 60;
const MAX_INTERVAL_MINUTES: u64 = 1_440;
/// Room posts offered per pass, bounding work under the state lock.
const POSTS_PER_PASS: usize = 256;

/// What wakes a bot, lifted in from Control's event sources. Coalescing is
/// decided here; the supervisor never inspects messages.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Message {
    Post,
    /// Urgent targeted coordination (`urgent=true`). Releases any wait
    /// (including selective waits on specific topics) and wakes the bot under
    /// its budget and pause/stop intent.
    Peer,
    /// Retained for earlier persisted reasons; claims now wake only on resolution.
    Claim,
    /// The awaited claim incarnation resolved; only waits naming it select it.
    Resolved(crate::rooms::claims::Outcome),
    /// New output lines from a watch.
    Lines(u64),
    /// Explicit application notifications from a watch's separate descriptor.
    Notifications(u64),
    /// The watched process exited: the latest exit, and how many since the last turn.
    Exit {
        code: Option<i32>,
        signal: Option<i32>,
        exits: u32,
        gave_up: bool,
    },
    Gap {
        after: u64,
        through: u64,
    },
    /// Host facts about the advised task tree, for its advisor only.
    Lifecycle(Box<Facts>),
    /// Pathological host facts about teams on the node, by root chat, for
    /// antibodies only.
    Node(std::collections::BTreeMap<String, Facts>),
    /// An advisor's evidence note. Releases waits like `Peer`; a turn woken
    /// only by notes is not team activity, so it cannot re-trigger lifecycle
    /// facts.
    Note,
    /// Non-urgent peer messages. They wake nobody: the next wake carries them
    /// as an unread digest, or they start one after the node's digest bound.
    Retained,
}
impl control_bot::Info for Message {
    fn urgent(&self) -> bool {
        matches!(self, Self::Exit { .. } | Self::Gap { .. } | Self::Peer | Self::Note)
    }
    fn direct(&self) -> bool {
        matches!(self, Self::Peer | Self::Note)
    }
    fn deferred(&self) -> bool {
        matches!(self, Self::Retained)
    }
    fn merge(&mut self, newer: &Self) -> bool {
        match (self, newer) {
            (Message::Post, Message::Post)
            | (Message::Peer, Message::Peer)
            | (Message::Note, Message::Note)
            | (Message::Retained, Message::Retained)
            | (Message::Claim, Message::Claim) => true,
            (Message::Lifecycle(held), Message::Lifecycle(newer)) => {
                held.merge(newer);
                true
            }
            (Message::Node(held), Message::Node(newer)) => {
                for (root, facts) in newer {
                    let room = held.len() < lifecycle::NODE_TEAMS;
                    match held.get_mut(root) {
                        Some(known) => known.merge(facts),
                        None if room => {
                            held.insert(root.clone(), facts.clone());
                        }
                        None => {}
                    }
                }
                true
            }
            (Message::Resolved(held), Message::Resolved(outcome)) => {
                *held = *outcome;
                true
            }
            (Message::Lines(held), Message::Lines(more)) => {
                *held = held.saturating_add(*more);
                true
            }
            (Message::Notifications(held), Message::Notifications(more)) => {
                *held = held.saturating_add(*more);
                true
            }
            (
                Message::Exit {
                    code,
                    signal,
                    exits,
                    gave_up,
                },
                Message::Exit {
                    code: c,
                    signal: s,
                    exits: more,
                    gave_up: g,
                },
            ) => {
                (*code, *signal, *gave_up) = (*c, *s, *g);
                *exits = exits.saturating_add(*more);
                true
            }
            (Message::Gap { through, .. }, Message::Gap { through: newer, .. }) => {
                *through = (*through).max(*newer);
                true
            }
            _ => false,
        }
    }
}
type Supervisor = control_bot::Supervisor<Message>;
type Reason = control_bot::Reason<Message>;
type Effect = control_bot::Effect<Message>;
fn room(name: &str) -> Topic {
    Topic::new("room", name)
}
fn watch(id: &str) -> Topic {
    Topic::new("watch", id)
}
fn claim(name: &str) -> Topic {
    Topic::new("claim", name)
}
/// Offers a claim incarnation's resolution to bots waiting on it. Progress
/// updates are never offered. Revisions are the cursor; whoever caused the
/// resolution is not woken by it.
pub(crate) fn claim_resolved(state: &mut State, resolved: &crate::rooms::claims::Resolved) {
    claim_resolved_at(state, resolved, Now(now_ms()));
}
fn claim_resolved_at(state: &mut State, resolved: &crate::rooms::claims::Resolved, now: Now) {
    let topic = claim(&crate::rooms::claims::topic_name(
        &resolved.room,
        &resolved.key,
        resolved.incarnation,
    ));
    let from = resolved.by.clone().map(ChatId);
    let effects = state.bots.supervisor.step(
        Event::Info {
            topic,
            cursor: resolved.revision,
            from,
            info: Message::Resolved(resolved.outcome),
        },
        now,
    );
    record(state, effects);
}
/// Claim and conversation subscriptions are host-owned for exactly as long as
/// the wait that selected them. A claim incarnation that resolved before the
/// wait was admitted releases it at once.
fn select_wait(
    state: &mut State,
    chat: &str,
    selected: &[String],
    now: Now,
    effects: &mut Vec<Planned<BotId, Effect>>,
) -> Vec<Topic> {
    let Some(mut definition) = state.bots.supervisor.definitions().find(|d| d.chat.0 == chat).cloned() else {
        return Vec::new();
    };
    let topics: Vec<Topic> = selected
        .iter()
        .filter_map(|source| source.split_once(':'))
        .filter(|(kind, name)| *kind != "claim" || crate::rooms::claims::parse_topic(name).is_some())
        .map(|(kind, name)| Topic::new(kind, name))
        .collect();
    let conversation = Topic::new("conversation", chat);
    let before = definition.sources.clone();
    definition
        .sources
        .retain(|source| !matches!(source, Source::Topic(topic) if topic.kind == "claim"));
    for topic in topics
        .iter()
        .filter(|topic| topic.kind == "claim" || **topic == conversation)
    {
        if !definition.sources.contains(&Source::Topic(topic.clone())) {
            definition.sources.push(Source::Topic(topic.clone()));
        }
    }
    let bot = definition.bot.clone();
    if definition.sources != before {
        effects.extend(state.bots.supervisor.step(Event::Define(definition), now));
    }
    for topic in topics.iter().filter(|topic| topic.kind == "claim") {
        let Some((room, key, incarnation)) = crate::rooms::claims::parse_topic(&topic.name) else {
            continue;
        };
        effects.extend(state.bots.supervisor.step(
            Event::StartAt {
                bot: bot.clone(),
                topic: topic.clone(),
                after: incarnation,
            },
            now,
        ));
        if let Some((outcome, cursor, owner)) = crate::rooms::claims::resolution(state, room, key, incarnation) {
            let from = (outcome != crate::rooms::claims::Outcome::Abandoned).then_some(ChatId(owner));
            effects.extend(state.bots.supervisor.step(
                Event::Info {
                    topic: topic.clone(),
                    cursor,
                    from,
                    info: Message::Resolved(outcome),
                },
                now,
            ));
        }
    }
    topics
}

/// Marks a run as a bot turn so its completion releases the supervisor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turn {
    pub bot: String,
    pub turn: u64,
    /// Typed trigger provenance; text descriptions are presentation only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<Reason>,
    /// The queue-time occurrence label survives later schedule edits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occurrence: Option<String>,
    /// A successfully published report whose session omitted its handoff.
    /// This reference carries evidence, never additional authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<String>,
}

/// A requested turn not yet queued, retried until queued or no longer eligible.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Request {
    bot: BotId,
    chat: ChatId,
    turn: TurnId,
    reasons: Vec<Reason>,
}
impl Request {
    fn turn(&self, recovery: Option<String>, occurrence: Option<String>) -> Turn {
        Turn {
            bot: self.bot.0.clone(),
            turn: self.turn.0,
            reasons: self.reasons.clone(),
            occurrence,
            recovery,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Bots {
    supervisor: Supervisor,
    /// Room posts before this index were already offered to the supervisor.
    room_cursor: usize,
    requests: Vec<Request>,
    /// Bot requests from agents, decided by the operator.
    approvals: Vec<Approval>,
    /// Published working revisions already offered as runnable work. Recorded
    /// with the supervisor so a restart cannot request the successor twice.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    continuations: std::collections::BTreeMap<String, u64>,
    /// What the host last observed of each advised task tree.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    teams: std::collections::BTreeMap<String, lifecycle::Team>,
    /// Cursor of the node topic antibodies hear.
    #[serde(default, skip_serializing_if = "is_zero")]
    node_cursor: u64,
    /// Operator notices (`control_operator_notify`), newest last and bounded.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) notices: Vec<crate::intel::Notice>,
}
fn is_zero(value: &u64) -> bool {
    *value == 0
}
impl Bots {
    pub(crate) fn supervisor(&self) -> &Supervisor {
        &self.supervisor
    }
    pub(crate) fn requested_len(&self) -> usize {
        self.requests.len()
    }
    pub(crate) fn retains_watch(&self, id: &str) -> bool {
        self.supervisor.retains(&watch(id))
    }
    /// Whether `chat` runs as an approved observer: a persistent read-only
    /// judge (advisor, monitor, acceptance check or antibody). Only these may
    /// send notes.
    pub(crate) fn advises(&self, chat: &str) -> bool {
        self.advised_team(chat).is_some() || self.antibody(chat)
    }
    /// Whether `chat` runs as an approved antibody: a persistent read-only
    /// judge woken by pathological facts about any team on the node. It may
    /// note any team's lead and notify the operator.
    pub(crate) fn antibody(&self, chat: &str) -> bool {
        self.supervisor.definitions().any(|definition| {
            definition.chat.0 == chat && definition.restart == Restart::Permanent && lifecycle::immune(definition)
        })
    }
    /// The root (steering) chat whose team `chat` advises, if it is an approved
    /// advisor. That chat is the only recipient of its notes.
    pub(crate) fn advised_team(&self, chat: &str) -> Option<&str> {
        self.supervisor
            .definitions()
            .filter(|definition| definition.chat.0 == chat && definition.restart == Restart::Permanent)
            .find_map(lifecycle::team)
    }
    /// Whether `chat` runs as an approved acceptance check.
    pub(crate) fn accepts(&self, chat: &str) -> bool {
        self.supervisor.definitions().any(|definition| {
            definition.chat.0 == chat && definition.restart == Restart::Permanent && lifecycle::accepts(definition)
        })
    }
    /// What `chat`'s approved persistent bot runs as: "Advisor", "Monitor",
    /// "Acceptance check", "Antibody" or "Bot". A note names its sender by it.
    pub(crate) fn kind(&self, chat: &str) -> &'static str {
        self.supervisor
            .definitions()
            .find(|definition| definition.chat.0 == chat && definition.restart == Restart::Permanent)
            .map_or("Bot", kind)
    }
    /// Whether `chat` runs as an approved monitor, woken by its team's host facts.
    pub(crate) fn monitors(&self, chat: &str) -> bool {
        self.supervisor.definitions().any(|definition| {
            definition.chat.0 == chat && definition.restart == Restart::Permanent && lifecycle::monitors(definition)
        })
    }
    /// The approved advisor of the team rooted at `root`, if one runs: the
    /// chat its members may ask (see `application::messages`). Never a
    /// monitor or an acceptance check, which hear host facts instead.
    pub(crate) fn team_advisor(&self, root: &str) -> Option<&str> {
        self.supervisor
            .definitions()
            .find(|definition| {
                definition.restart == Restart::Permanent
                    && lifecycle::asks(definition)
                    && lifecycle::team(definition) == Some(root)
            })
            .map(|definition| definition.chat.0.as_str())
    }
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis().min(u64::MAX as u128) as u64)
}
/// Each chat runs at most one bot, named after the chat.
fn bot(chat: &str) -> BotId {
    BotId(chat.into())
}
/// Records every effect of a supervisor step: turn requests go to the outbox so
/// no step, including a command's, can drop one.
fn record(state: &mut State, effects: Vec<Planned<BotId, Effect>>) {
    for Planned { effect, .. } in effects {
        match effect {
            Effect::RequestTurn {
                bot,
                chat,
                turn,
                reasons,
            } => state.bots.requests.push(Request {
                bot,
                chat,
                turn,
                reasons,
            }),
            Effect::BudgetExhausted { bot, .. } => {
                state.runtime.notice = format!("Bot in chat {} reached its turn budget; events stay pending.", bot.0);
            }
        }
    }
}

pub(crate) fn defined(state: &State, chat: &str) -> bool {
    state.bots.defined(chat)
}
pub(crate) fn peer_pending(state: &State, chat: &str, through: u64) -> bool {
    state.bots.peer_pending(chat, through)
}
impl Bots {
    pub(crate) fn defined(&self, chat: &str) -> bool {
        self.supervisor.status(&bot(chat)).is_some()
    }
    /// Whether `chat` currently has a non-stopping ephemeral one-shot watch bot
    /// (`Restart::Temporary`), which `control_bot_request` may upgrade into an
    /// approved persistent bot.
    pub(super) fn temporary(&self, chat: &str) -> bool {
        self.supervisor
            .status(&bot(chat))
            .is_some_and(|status| status != Status::Stopping)
            && self
                .supervisor
                .definitions()
                .any(|definition| definition.chat.0 == chat && definition.restart == Restart::Temporary)
    }
    pub(crate) fn peer_pending(&self, chat: &str, through: u64) -> bool {
        self.supervisor
            .definitions()
            .any(|definition| definition.chat.0 == chat && definition.restart == Restart::Permanent)
            && self
                .supervisor
                .unseen(&bot(chat), &Topic::new("conversation", chat), through)
    }
    /// An approved persistent bot that has not been stopped. A failed or
    /// interrupted turn ends that turn, not the bot: its supervisor owns the
    /// next wake, so retained peer evidence waits for it without restarting work.
    pub(crate) fn persists(&self, chat: &str) -> bool {
        self.supervisor
            .status(&bot(chat))
            .is_some_and(|status| status != Status::Stopping)
            && self
                .supervisor
                .definitions()
                .any(|definition| definition.chat.0 == chat && definition.restart == Restart::Permanent)
    }
    /// Whether `chat` has permanent bot continuation enabled.
    pub(crate) fn continuation_enabled(&self, chat: &str) -> bool {
        self.supervisor
            .definitions()
            .any(|definition| definition.chat.0 == chat && definition.restart == Restart::Permanent)
    }
    /// Whether `chat`'s bot is paused by the operator.
    pub(crate) fn paused(&self, chat: &str) -> bool {
        self.supervisor.paused(&bot(chat))
    }
    /// Topics `chat`'s persistent bot is currently sleeping on in `Wait`,
    /// formatted as `"kind:name"` (`None` when not waiting, paused, or stopped;
    /// `Some(vec![])` for an open wait). Checks the supervisor's active wait
    /// first, falling back to an unreconciled published `Disposition::Wait`
    /// handoff that reconciliation will admit (including active-goal override
    /// checks) so messages sent before the next reconcile pass see the same
    /// wait state.
    pub(crate) fn waiting_topics(
        &self,
        session: &crate::application::conversations::Session,
        runs: &crate::runtime::Runs,
        observations: &crate::observe::Observations,
    ) -> Option<Vec<String>> {
        let chat = session.id.as_str();
        if !self.persists(chat) || self.paused(chat) {
            return None;
        }
        if let Some(topics) = self.supervisor.waiting_topics(&bot(chat)) {
            return Some(
                topics
                    .iter()
                    .map(|topic| format!("{}:{}", topic.kind, topic.name))
                    .collect(),
            );
        }
        let (working, resume) = reconciler::pending_publication(self, runs, session)?;
        if !resume {
            return None;
        }
        let steer = crate::goal::peek_steer(self, runs, observations, session, &working.run);
        match reconciler::effective_disposition(&working.disposition, steer) {
            reconciler::EffectiveDisposition::Wait { topics, .. } => Some(topics.to_vec()),
            reconciler::EffectiveDisposition::Continue | reconciler::EffectiveDisposition::Done => None,
        }
    }
}
/// The latest pending peer message and observer note per chat, in cursor order,
/// so a turn woken by both is never mistaken for an advisor echo.
fn peer_events(state: &State) -> Vec<(&str, u64, Message)> {
    let mut latest = std::collections::BTreeMap::new();
    for (chat, cursor, note, urgent) in crate::agent_message::peer_cursors(state) {
        // Observer notes keep waking: they are the host-facts escalation path.
        let kind = if note {
            2
        } else if urgent {
            1
        } else {
            0
        };
        latest
            .entry((chat, kind))
            .and_modify(|head: &mut u64| *head = (*head).max(cursor))
            .or_insert(cursor);
    }
    if latest.is_empty() {
        return Vec::new();
    }
    let busy = state
        .runtime
        .runs
        .iter()
        .filter(|run| run.status.is_active())
        .filter_map(|run| run.chat_id.as_deref())
        .collect::<std::collections::HashSet<_>>();
    // Active/queued workers already consume conversation evidence. Waiting for
    // their publication prevents admission between a read and its checkpoint.
    let mut events = latest
        .into_iter()
        .map(|((chat, kind), through)| {
            (
                chat,
                through,
                match kind {
                    2 => Message::Note,
                    1 => Message::Peer,
                    _ => Message::Retained,
                },
            )
        })
        .filter(|(chat, through, _)| !busy.contains(chat) && peer_pending(state, chat, *through))
        .collect::<Vec<_>>();
    events.sort_unstable_by_key(|(chat, through, _)| (*chat, *through));
    events
}
/// Agent messages a bot has not yet processed, as a count and bounded digest.
fn unread(state: &State, chat: &str) -> Option<(usize, String)> {
    let after = state
        .bots
        .supervisor
        .processed(&bot(chat), &Topic::new("conversation", chat));
    crate::agent_message::digest::digest(state, chat, after, |_| true)
}
/// Test drivers reconcile after the turn cooldown without sleeping.
#[cfg(test)]
pub(crate) fn reconcile_after_cooldown(state: &mut State) -> Result<(), &'static str> {
    reconcile_at(state, now_ms().saturating_add(COOLDOWN_MS + 1), |_| Ok(()))
}
/// Test drivers reconcile at an explicit time.
#[cfg(test)]
pub(crate) fn reconcile_at_ms(state: &mut State, now: u64) -> Result<(), &'static str> {
    reconcile_at(state, now, |_| Ok(()))
}
/// Lift evidence only after publication/processing has been reconciled.
#[cfg(test)]
fn peer_message_at(state: &mut State, chat: &str, through: u64, now: Now) {
    offer_at(state, chat, through, now, Message::Peer);
}
fn offer_at(state: &mut State, chat: &str, through: u64, now: Now, info: Message) {
    let Some(mut definition) = state
        .bots
        .supervisor
        .definitions()
        .find(|definition| definition.chat.0 == chat && definition.restart == Restart::Permanent)
        .cloned()
    else {
        return;
    };
    let topic = Topic::new("conversation", chat);
    let source = Source::Topic(topic.clone());
    if !definition.sources.contains(&source) {
        definition.sources.push(source);
        let effects = state.bots.supervisor.step(Event::Define(definition), now);
        record(state, effects);
    }
    let effects = state.bots.supervisor.step(
        Event::Info {
            topic,
            cursor: through,
            from: None,
            info,
        },
        now,
    );
    record(state, effects);
}
pub(crate) fn may_start(state: &State, run: &crate::runtime::Run) -> bool {
    run.bot_turn.as_ref().is_none_or(|turn| {
        state
            .bots
            .supervisor
            .may_start(&BotId(turn.bot.clone()), &TurnId(turn.turn))
    })
}
pub(crate) fn continuation_enabled(state: &State, chat: &str) -> bool {
    state.bots.continuation_enabled(chat)
}
/// Host-owned subscriptions a handoff may narrow while idle. Working notes
/// cannot create subscriptions, resource access or a new timer authority.
/// A persistent bot may also select its own conversation, so direct peer
/// messages release that wait; claim waits are validated separately.
pub(crate) fn wait_topics(state: &State, chat: &str) -> Vec<String> {
    let mut topics: Vec<String> = state
        .bots
        .supervisor
        .definitions()
        .find(|definition| definition.chat.0 == chat)
        .into_iter()
        .flat_map(|definition| &definition.sources)
        .filter_map(|source| match source {
            Source::Topic(topic) if topic.kind != "claim" => Some(format!("{}:{}", topic.kind, topic.name)),
            _ => None,
        })
        .collect();
    let conversation = format!("conversation:{chat}");
    if continuation_enabled(state, chat) && !topics.contains(&conversation) {
        topics.push(conversation);
    }
    topics
}
/// A stopped owner will not finish its claims; their dependents wake now.
fn abandon_claims(state: &mut State, chat: &str, now: Now) {
    for resolved in crate::rooms::claims::abandon_owned(state, chat) {
        claim_resolved_at(state, &resolved, now);
    }
}
/// Stops every bot running in `chats`; a running turn finishes first.
pub(crate) fn stop_all(state: &mut State, chats: &[String]) -> usize {
    let now = Now(now_ms());
    let mut stopped = 0;
    for chat in chats {
        if !defined(state, chat) {
            continue;
        }
        lifecycle::forget(state, chat);
        let effects = state.bots.supervisor.step(Event::Stop(bot(chat)), now);
        record(state, effects);
        cancel_queued_turns(state, chat);
        abandon_claims(state, chat, now);
        stopped += 1;
    }
    stopped
}
fn cancel_queued_turns(state: &mut State, chat: &str) {
    for run in state.runtime.runs.edit_where(|run| {
        run.chat_id.as_deref() == Some(chat) && run.bot_turn.is_some() && run.status == RunStatus::Queued
    }) {
        run.status = RunStatus::Cancelled;
        run.result = "Bot stopped before dispatch; retained conversation evidence is unchanged.".into();
    }
}

#[cfg(test)]
mod tests;
