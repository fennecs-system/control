//! Borrowed application transition. No global State, JSON, clock, locks or I/O.
//! The host authorizes, plans and applies under one exclusive state borrow; it
//! interprets the returned effects before releasing that borrow. Plans must not
//! be carried across an await or another writer (see STATE-BOUNDARIES.md).
use super::{
    AttemptRef,
    conversations::{Message, Session},
    runs::{Run, Submission},
};
use crate::rooms::claims::{Claim, ClaimState, Status as ClaimStatus};
use crate::runtime::RunStatus;
use crate::{
    bots::Bots,
    identity::Actor,
    services::{Grant, Service},
};
use control_context::agent_policy::RunKind;
use control_core::resources::Phase;
use control_core::resources::ResourceId;
use control_journal::snapshot::Part;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

pub(crate) const MAX_SENT: usize = 256;
pub(crate) const MAX_SERVICES: usize = 8;
pub struct MessageCall {
    pub chat_id: String,
    pub text: String,
    pub services: Vec<ResourceId>,
    /// Wake the recipient now. Otherwise the message is retained for its next
    /// wake, which an unattended recipient gets within the digest bound.
    pub urgent: bool,
}
/// Application output; protocol adapters choose the wire representation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MessageResult {
    pub chat_id: String,
    pub run_id: String,
    pub queued: bool,
    pub services: Vec<ResourceId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retained: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub urgent: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipient_waiting_on: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}
/// Existing persisted receipt format is unchanged.
#[derive(Clone, Serialize, Deserialize)]
pub struct Sent {
    pub(crate) key: String,
    pub(crate) origin: String,
    pub(crate) chat: String,
    pub(crate) run: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) services: Vec<ResourceId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) peer_cursor: Option<u64>,
    /// An advisor's evidence note. Older receipts deserialize as ordinary messages.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) note: bool,
    /// Sent with urgent=true: it wakes the recipient now.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) urgent: bool,
    /// A non-urgent message that would once have queued its non-bot
    /// recipient's turn; it is delivered as a digest after the bound instead
    /// (an observer's note to a non-bot lead, at once).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) digest: bool,
    /// When it was sent (Unix ms), for the digest bound.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) at_ms: u64,
    /// Wait topics that held this non-urgent message from waking an idle
    /// recipient at delivery time, persisted so idempotent retries return the
    /// exact same feedback even if the recipient later wakes or changes waits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) recipient_waiting_on: Option<Vec<String>>,
    /// True when this retained non-urgent message reached an idle non-bot
    /// recipient (no active run and no bot wait topics).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) recipient_idle: bool,
}
fn is_zero(value: &u64) -> bool {
    *value == 0
}
fn waiting_hint(topics: &[String]) -> String {
    if topics.is_empty() {
        "Recipient is sleeping in an open wait and will NOT wake immediately for this non-urgent message; resend with urgent: true to wake it now.".to_owned()
    } else {
        format!(
            "Recipient is waiting on [{}] and will NOT wake for this non-urgent message until those topics resolve or you resend with urgent: true.",
            topics.join(", ")
        )
    }
}
impl From<&Sent> for MessageResult {
    fn from(sent: &Sent) -> Self {
        let peer = sent.peer_cursor.is_some();
        let hint = sent.recipient_waiting_on.as_deref().map(waiting_hint).or_else(|| {
            sent.recipient_idle.then(|| {
                if sent.digest {
                    "Recipient is idle and not a persistent bot; this non-urgent message will wait for a delayed digest instead of waking it immediately. Resend with urgent: true to wake it now.".to_owned()
                } else {
                    "Recipient is idle and not a persistent bot, so this retained peer message will NOT wake it on its own; coordinate via your lead or wait for the operator if it needs another turn.".to_owned()
                }
            })
        });
        Self {
            chat_id: sent.chat.clone(),
            run_id: sent.run.clone(),
            queued: !peer,
            services: sent.services.clone(),
            retained: peer.then_some(true),
            urgent: sent.urgent.then_some(true),
            recipient_waiting_on: sent.recipient_waiting_on.clone(),
            hint,
        }
    }
}
/// Wait topics that prevent a retained non-urgent message from waking an idle
/// recipient currently asleep in `Wait { topics }`.
fn recipient_waiting_on(
    state: &View<'_>,
    session: &Session,
    retained_only: bool,
    urgent: bool,
    note: bool,
) -> Option<Vec<String>> {
    if !retained_only || urgent || note {
        return None;
    }
    let active = state
        .runs
        .iter()
        .any(|run| run.chat_id.as_deref() == Some(session.id.as_str()) && run.status.is_active());
    if active {
        return None;
    }
    let topics = state.bots.waiting_topics(session, state.runs, state.observations)?;
    let conversation = format!("conversation:{}", session.id);
    if topics.iter().any(|topic| topic == &conversation) {
        return None;
    }
    Some(topics)
}

pub(crate) struct View<'a> {
    pub runs: &'a crate::runtime::Runs,
    pub chats: &'a [Part<Session>],
    pub services: &'a [Service],
    pub sent: &'a [Sent],
    pub bots: &'a Bots,
    pub observations: &'a crate::observe::Observations,
    pub claims: &'a [Part<Claim>],
}
pub(crate) struct Edit<'a> {
    pub runs: &'a mut crate::application::runs::Runs,
    pub notice: &'a mut String,
    pub chats: &'a mut [Part<Session>],
    pub sent: &'a mut Vec<Sent>,
}
/// Effects are application instructions, not domain-specific supervisor states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    ArchiveEvidence,
    Checkpoint,
    WakeDispatcher,
}
pub(crate) enum Decision {
    Existing(MessageResult),
    Deliver(Box<Delivery>),
}
pub(crate) struct Delivery {
    pub run: Run,
    pub result: MessageResult,
    target: usize,
    message: Message,
    receipt: Sent,
    retained: Option<Vec<Sent>>,
}
pub(crate) struct Pending {
    pub result: MessageResult,
    next: Option<Effect>,
    undo: Undo,
}
struct Undo {
    runs: usize,
    notice: String,
    target: usize,
    messages: usize,
    revision: u64,
    sent: usize,
    pruned: Option<Vec<Sent>>,
}
impl Delivery {
    /// The driver owns the clock; the digest bound counts from here.
    pub fn sent_at(&mut self, at_ms: u64) {
        self.receipt.at_ms = at_ms;
    }
    pub fn apply(self, state: Edit<'_>) -> Pending {
        let peer = self.receipt.peer_cursor.is_some();
        let chat = &mut state.chats[self.target];
        let undo = Undo {
            runs: state.runs.len(),
            notice: std::mem::replace(state.notice, "Run queued.".into()),
            target: self.target,
            messages: chat.messages.len(),
            revision: chat.revision,
            sent: state.sent.len(),
            pruned: self.retained.map(|retained| std::mem::replace(state.sent, retained)),
        };
        state.runs.push(self.run);
        chat.messages.push(self.message);
        chat.revision = chat.revision.saturating_add(1);
        state.sent.push(self.receipt);
        Pending {
            result: self.result,
            next: Some(if peer {
                Effect::ArchiveEvidence
            } else {
                Effect::Checkpoint
            }),
            undo,
        }
    }
}
impl Pending {
    pub fn next(&self) -> Option<Effect> {
        self.next
    }
    /// Feed successful I/O back into the transition. A driver cannot obtain the
    /// dispatcher effect until it has confirmed the durable checkpoint.
    pub fn completed(&mut self, effect: Effect) {
        assert_eq!(self.next, Some(effect));
        self.next = match effect {
            Effect::ArchiveEvidence => Some(Effect::Checkpoint),
            Effect::Checkpoint => Some(Effect::WakeDispatcher),
            Effect::WakeDispatcher => None,
        };
    }
    /// Runs under the same exclusive borrow as apply: never rolls over a newer
    /// writer. Journal appends on failed checkpoints remain uncommitted evidence.
    pub fn rollback(self, state: Edit<'_>) {
        let undo = self.undo;
        state.runs.truncate(undo.runs);
        *state.notice = undo.notice;
        let chat = &mut state.chats[undo.target];
        chat.messages.truncate(undo.messages);
        chat.revision = undo.revision;
        if let Some(sent) = undo.pruned {
            *state.sent = sent;
        } else {
            state.sent.truncate(undo.sent);
        }
    }
}
/// Whether a run only records a retained message: it never executes.
pub(crate) fn record(run: &Run) -> bool {
    run.kind == RunKind::AgentMessage && run.status == RunStatus::Completed && run.attempts.is_empty()
}
/// A digest receipt its recipient has not taken yet: no later turn of that
/// chat exists and no published handoff processed it.
pub(crate) fn awaiting(runs: &crate::runtime::Runs, chats: &[Part<Session>], sent: &Sent) -> bool {
    let (Some(cursor), true) = (sent.peer_cursor, sent.digest) else {
        return false;
    };
    let Some(index) = runs.position(&sent.run) else {
        return false;
    };
    !delivered(runs, chats, &sent.chat, cursor)
        && !runs
            .iter()
            .skip(index + 1)
            .any(|run| run.chat_id.as_deref() == Some(sent.chat.as_str()) && !record(run))
}
/// Whether conversation position `cursor` of `chat` already reached a turn:
/// a published handoff processed it, or an attempt was delivered it (its
/// inbox or a `control_turn_context` read). Saved state only, so a restart
/// decides the same way.
pub(crate) fn delivered(runs: &crate::runtime::Runs, chats: &[Part<Session>], chat: &str, cursor: u64) -> bool {
    use control_context::turn_mailbox::Range;
    let covers = |range: &Range, through_only: bool| match range {
        Range::Conversation {
            chat: id,
            after,
            through,
        } => id == chat && cursor <= *through && (through_only || *after < cursor),
        _ => false,
    };
    chats
        .iter()
        .find(|session| session.id == chat)
        .and_then(|session| session.continuity.as_ref()?.working.as_ref())
        .is_some_and(|working| working.processed.iter().any(|range| covers(range, true)))
        || runs
            .iter()
            .filter(|run| run.chat_id.as_deref() == Some(chat))
            .flat_map(|run| &run.attempts)
            .filter_map(|attempt| attempt.turn_mailbox.as_ref())
            .flat_map(|mailbox| mailbox.deliveries.values())
            .any(|delivery| delivery.ranges.iter().any(|range| covers(range, false)))
}
fn ancestry<'a>(chats: &'a [Part<Session>], mut session: &'a Session, ancestor: &str) -> Option<(&'a str, bool)> {
    let actor = &session.actor;
    let mut descendant = false;
    for _ in 0..64 {
        if &session.actor != actor {
            return None;
        }
        descendant |= session.id == ancestor;
        match session.parent_chat.as_deref() {
            Some(parent) => session = chats.iter().find(|session| session.id == parent)?,
            None => return Some((&session.id, descendant)),
        }
    }
    None
}
pub(crate) fn active<'a>(runs: &'a crate::runtime::Runs, attempt: &AttemptRef<'_>) -> Result<&'a Run, &'static str> {
    runs.get(attempt.run)
        .filter(|run| {
            run.status == RunStatus::Running
                && run.attempts.last().and_then(|a| a.workspace_id.as_deref()) == Some(attempt.generation)
        })
        .ok_or("Attempt is not active")
}
fn latest<'a>(runs: &'a crate::runtime::Runs, chat: &str, actor: &Actor) -> Option<&'a Run> {
    super::runs::latest(runs, chat, actor).map(|index| &runs[index])
}
struct SenderContext<'a> {
    sender: &'a str,
    run: &'a Run,
    advisor: bool,
    antibody: bool,
    advised: Option<&'a str>,
}
struct AuthorizedTarget<'a> {
    root: &'a str,
    descendant: bool,
    from: &'a Run,
    asked: bool,
}
enum TargetRefusal<'a> {
    Lineage,
    AdvisedOtherTeam,
    Lead(&'a str),
    OutOfScope,
    NoTask,
    Judge,
    StoppedOrScope,
}
/// Pure recipient-authorization check shared by `plan` and `contactable_peers`
/// so peer discovery can never drift from message authorization rules.
fn authorize_target<'a>(
    state: &'a View<'a>,
    ctx: &SenderContext<'_>,
    session: &'a Session,
    has_services: bool,
) -> Result<AuthorizedTarget<'a>, TargetRefusal<'a>> {
    let (root, descendant) = ancestry(state.chats, session, ctx.sender).ok_or(TargetRefusal::Lineage)?;
    if ctx.advised.is_some_and(|lead| lead != root) {
        return Err(TargetRefusal::AdvisedOtherTeam);
    }
    let peer = !descendant
        && session.parent_chat.is_some()
        && state
            .chats
            .iter()
            .find(|chat| chat.id == ctx.sender)
            .filter(|chat| chat.parent_chat.is_some())
            .and_then(|chat| ancestry(state.chats, chat, ctx.sender))
            .is_some_and(|(sender_root, _)| sender_root == root);
    if session.id == ctx.sender
        || (session.actor != ctx.run.actor && !ctx.antibody)
        || !(descendant || peer || ctx.advisor)
    {
        let lead = session.parent_chat.is_none()
            && state
                .chats
                .iter()
                .find(|chat| chat.id == ctx.sender)
                .and_then(|chat| ancestry(state.chats, chat, &session.id))
                .is_some_and(|(sender_root, _)| sender_root == root);
        return Err(if lead {
            TargetRefusal::Lead(root)
        } else {
            TargetRefusal::OutOfScope
        });
    }
    let from = latest(state.runs, &session.id, &ctx.run.actor).ok_or(TargetRefusal::NoTask)?;
    // A team's approved advisor takes questions from its own team: members
    // ask it instead of spawning a reviewer, and it answers with a note.
    let asked =
        !ctx.advisor && crate::delegation::is_judge(from) && state.bots.team_advisor(root) == Some(session.id.as_str());
    if crate::delegation::is_judge(from) && !(asked && !has_services) {
        return Err(TargetRefusal::Judge);
    }
    // A note is retained evidence in the lead's own scope, so the advisor's
    // read-only review scope does not have to match the lead's action.
    // A live persistent bot's failed or interrupted turn (e.g. a provider
    // error) is not stopped work: the message is retained for the wake its
    // supervisor already owns and never starts a run itself.
    let open = from.status.is_unstopped()
        || (matches!(from.status, RunStatus::Interrupted | RunStatus::Failed) && state.bots.persists(&session.id));
    if !descendant && ((from.action != ctx.run.action && !ctx.advisor && !asked) || !open) {
        return Err(TargetRefusal::StoppedOrScope);
    }
    Ok(AuthorizedTarget {
        root,
        descendant,
        from,
        asked,
    })
}
/// Peers in the same team and actor scope that `sender` is allowed to message.
fn contactable_peers(state: &View<'_>, sender: &str, root: &str, run: &Run) -> Vec<String> {
    const MAX_LISTED: usize = 8;
    const MAX_TOPIC_CHARS: usize = 40;
    let callsigns = crate::callsigns::all(state.chats);
    let team_room = crate::rooms::default_room(state.chats, sender);
    let peer_ctx = SenderContext {
        sender,
        run,
        advisor: false,
        antibody: false,
        advised: None,
    };
    let mut peers = Vec::new();
    for (candidate, callsign) in state.chats.iter().zip(callsigns) {
        let Ok(authorized) = authorize_target(state, &peer_ctx, candidate, false) else {
            continue;
        };
        if authorized.root != root {
            continue;
        }
        let is_advisor = authorized.asked;
        let active = authorized.from.status.is_active() || state.bots.persists(&candidate.id);
        let same_room = team_room
            .as_deref()
            .is_some_and(|room| candidate.room.as_deref() == Some(room));
        let label = crate::callsigns::label(candidate, callsign);
        let topic = candidate.title.trim();
        let topic = if topic.is_empty() || topic == "New chat" || topic == label.as_ref() {
            ""
        } else {
            &topic[..topic
                .char_indices()
                .nth(MAX_TOPIC_CHARS)
                .map_or(topic.len(), |(end, _)| end)]
        };
        let entry = if is_advisor {
            format!("{} ({label}, advisor)", candidate.id)
        } else if !topic.is_empty() {
            format!("{} ({label} — {topic})", candidate.id)
        } else {
            format!("{} ({label})", candidate.id)
        };
        peers.push((!same_room, is_advisor, !active, candidate.id.as_str(), entry));
    }
    peers.sort_unstable_by(|a, b| (a.0, a.1, a.2, a.3).cmp(&(b.0, b.1, b.2, b.3)));
    let total = peers.len();
    let mut listed: Vec<String> = peers
        .into_iter()
        .take(MAX_LISTED)
        .map(|(_, _, _, _, entry)| entry)
        .collect();
    if total > MAX_LISTED {
        listed.push(format!("+{} more", total - MAX_LISTED));
    }
    listed
}
struct LeadClaim {
    room: String,
    key: String,
    tag: &'static str,
}
/// Open claims currently owned by the team's lead in the team room or task thread.
fn lead_open_claims(state: &View<'_>, sender: &str, root: &str) -> Vec<LeadClaim> {
    const MAX_CLAIMS: usize = 6;
    let team_room = crate::rooms::default_room(state.chats, sender);
    let thread_suffix = format!("/{root}");
    let mut claims = Vec::new();
    for claim in state.claims {
        if claim.owner != root || !matches!(claim.status, ClaimStatus::Working | ClaimStatus::Blocked) {
            continue;
        }
        let in_default = team_room.as_deref() == Some(claim.room.as_str());
        if !in_default && !claim.room.ends_with(&thread_suffix) {
            continue;
        }
        let blocking_others = state.claims.iter().any(|other| {
            other.room == claim.room
                && other.owner != root
                && matches!(other.state(), ClaimState::Blocked { on: Some(key) } if key == claim.key)
        });
        let tag = if blocking_others {
            "blocking"
        } else if claim.abandoned {
            "abandoned"
        } else {
            ""
        };
        claims.push((
            !blocking_others,
            !in_default,
            claim.room.clone(),
            claim.key.clone(),
            tag,
        ));
    }
    claims.sort_unstable_by(|a, b| (a.0, a.1, &a.2, &a.3).cmp(&(b.0, b.1, &b.2, &b.3)));
    claims
        .into_iter()
        .take(MAX_CLAIMS)
        .map(|(_, _, room, key, tag)| LeadClaim { room, key, tag })
        .collect()
}
/// Actionable refusal when a worker tries to DM its task-root steering chat.
fn lead_refusal(state: &View<'_>, sender: &str, root: &str, run: &Run) -> String {
    let peers = contactable_peers(state, sender, root, run);
    let lead_claims = lead_open_claims(state, sender, root);
    let mut out = String::from("Your lead is not a relay: do not DM the lead chat.");
    if peers.is_empty() {
        out.push_str(" No other active peers are currently available in this task.");
    } else {
        out.push_str(" Message a peer directly with control_agent_message {\"chat_id\":\"<peer>\",\"text\":\"<message>\"}. Active peers: ");
        out.push_str(&peers.join(", "));
        out.push('.');
    }
    if let Some(first) = lead_claims.first() {
        let listed = lead_claims
            .iter()
            .map(|claim| {
                if claim.tag.is_empty() {
                    format!("{} in {}", claim.key, claim.room)
                } else {
                    format!("{} in {} ({})", claim.key, claim.room, claim.tag)
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!(
            " Your lead currently owns open room claim(s): {listed}. Do not DM the lead about them — mark your own claim blocked in that room with control_room_claim {{\"room\":\"{}\",\"key\":\"<your-key>\",\"action\":\"update\",\"status\":\"blocked\",\"blocked_on\":\"{}\",\"revision\":<current-revision>}} (using your claim's current revision from control_room_read, or action=acquire without revision) and wait on the claim; observers escalate unresolved blockers to the lead.",
            first.room, first.key
        ));
    } else {
        out.push_str(
            " Only for a blocker you and your peers cannot resolve, mark your claim blocked with control_room_claim {\"key\":\"<your-key>\",\"action\":\"update\",\"status\":\"blocked\",\"blocked_on\":\"<claim>\",\"revision\":<current-revision>} (using your claim's current revision from control_room_read, or action=acquire without revision); observers escalate it to the lead.",
        );
    }
    out.push_str(" Post shared outcomes to the task room with control_room_post {\"delivery\":\"record\",\"message\":\"<update>\"}.");
    out
}
/// `id` is allocated by the driver. Everything else is decided from the borrowed
/// ledger. Authorization is deliberately interpreted by the host before apply.
pub(crate) fn plan(
    state: View<'_>,
    attempt: &AttemptRef<'_>,
    call: MessageCall,
    id: String,
) -> Result<Decision, Cow<'static, str>> {
    let run = active(state.runs, attempt)?;
    let sender = run.chat_id.as_deref().ok_or("A chat is required")?;
    // Whom a run may steer is its standing (`crate::personas`). A read-only
    // observer speaks only once approved, and only in evidence notes with no
    // services. A team observer notes its own team: the member concerned, or
    // the steering chat for what members cannot settle; never judges or other
    // advisors. Issues rise through the tree instead of through the lead.
    let standing = crate::personas::of(state.bots, run);
    let advisor = standing.read_only();
    // An antibody notes any other team's steering chat: a top-level chat with
    // spawned members, outside the antibody's own tree.
    let antibody = standing.antibody() && state.bots.antibody(sender);
    let advised = if standing.advisor() {
        state.bots.advised_team(sender)
    } else {
        None
    };
    if (advisor && advised.is_none() && !antibody) || crate::delegation::pausing(run) {
        return Err("Read-only or pausing attempts cannot message agents".into());
    }
    if standing.standing.steers == control_context::persona::Steers::None {
        return Err("This persona's standing steers no one; report through your result".into());
    }
    if antibody {
        let lead = state
            .chats
            .iter()
            .find(|session| session.id == call.chat_id && session.parent_chat.is_none())
            .filter(|lead| {
                state
                    .chats
                    .iter()
                    .any(|member| member.parent_chat.as_deref() == Some(lead.id.as_str()))
            });
        let own = state
            .chats
            .iter()
            .find(|session| session.id == sender)
            .and_then(|session| ancestry(state.chats, session, sender))
            .map(|(root, _)| root);
        if lead.is_none() || own == Some(call.chat_id.as_str()) {
            return Err(
                "An antibody notes only another team's steering chat (a top-level chat with members); the lead decides what reaches members"
                    .into(),
            );
        }
    }
    if advisor && !call.services.is_empty() {
        return Err("Observer notes are evidence only; they cannot share services".into());
    }
    if !super::valid_id(attempt.nonce) || attempt.nonce.len() > 128 {
        return Err("Invalid request identity".into());
    }
    let key = format!("{}/{}/{}", attempt.run, attempt.generation, attempt.nonce);
    if let Some(sent) = state.sent.iter().find(|sent| sent.key == key) {
        return if sent.chat == call.chat_id && sent.services == call.services {
            Ok(Decision::Existing(MessageResult::from(sent)))
        } else {
            Err("Request identity reused for another chat or service grant".into())
        };
    }
    let text = call.text.trim();
    if text.is_empty() || text.chars().count() > 2000 {
        return Err("text must be 1–2000 characters".into());
    }
    if call.services.len() > MAX_SERVICES
        || call.services.iter().collect::<std::collections::HashSet<_>>().len() != call.services.len()
    {
        return Err("Select at most 8 distinct services to share".into());
    }
    let grants = call
        .services
        .iter()
        .map(|id| {
            let service = state
                .services
                .iter()
                .find(|service| &service.resource.id == id)
                .filter(|service| {
                    run.attempts.last().and_then(|attempt| attempt.node_id.as_deref())
                        == Some(service.resource.owner.node.as_str())
                })
                .filter(|service| crate::services::direct(service, &service.resource.owner.node, run))
                .ok_or("Share only services this attempt can access")?;
            if matches!(
                service.resource.phase,
                Phase::Stopping { .. } | Phase::Stopped(_) | Phase::Fenced { .. }
            ) {
                return Err("Cannot share a stopping, stopped or fenced service");
            }
            Ok(service.grant())
        })
        .collect::<Result<Vec<_>, _>>()?;
    let target = state
        .chats
        .iter()
        .position(|session| session.id == call.chat_id)
        .ok_or("Chat not found")?;
    let session = &state.chats[target];
    let sender_ctx = SenderContext {
        sender,
        run,
        advisor,
        antibody,
        advised,
    };
    let AuthorizedTarget {
        root,
        descendant,
        from,
        asked,
    } = match authorize_target(&state, &sender_ctx, session, !call.services.is_empty()) {
        Ok(authorized) => authorized,
        Err(TargetRefusal::Lineage) => return Err("Task lineage is unavailable".into()),
        Err(TargetRefusal::AdvisedOtherTeam) => {
            return Err(
                "A team observer notes only its own team: the member concerned, or its lead's steering chat".into(),
            );
        }
        Err(TargetRefusal::Lead(root)) => return Err(Cow::Owned(lead_refusal(&state, sender, root, run))),
        Err(TargetRefusal::OutOfScope) => {
            return Err(
                "Message descendants or fellow workers in your own task; use control_design_ask for operator decisions"
                    .into(),
            );
        }
        Err(TargetRefusal::NoTask) => return Err("That chat has no task to continue".into()),
        Err(TargetRefusal::Judge) => {
            return Err(
                "Read-only judges cannot be continued; ask your team's approved advisor, without services".into(),
            );
        }
        Err(TargetRefusal::StoppedOrScope) => {
            return Err("Peer messages cannot restart stopped work or change its action scope".into());
        }
    };
    let from_lead = descendant && !advisor && sender == root;
    let title = state
        .chats
        .iter()
        .find(|session| session.id == sender)
        .map_or("", |session| session.title.as_str());
    let title = &title[..title.char_indices().nth(80).map_or(title.len(), |(end, _)| end)];
    // A note names its sender's kind: advisor, monitor, acceptance check or antibody.
    let kind = state.bots.kind(sender);
    let mut objective = if antibody {
        format!(
            "{kind} note from {sender} ({title}); read-only evidence from the node's observer about your team, not operator steering. Verify it, then decide whether and how to steer your team; no reply is needed:\n{text}"
        )
    } else if advisor && session.parent_chat.is_some() {
        format!(
            "{kind} note from {sender} ({title}); read-only evidence about your own work from your team's observer, not operator steering. Verify it, then act on it within your claim; settle it with the peers it involves, and mark the claim blocked only if you and they cannot. No reply is needed:\n{text}"
        )
    } else if advisor {
        format!(
            "{kind} note from {sender} ({title}); read-only evidence and suggested steering for the lead, not operator steering. Verify it, then decide whether and how to steer your team; no reply is needed:\n{text}"
        )
    } else if from_lead {
        format!(
            "Direction from your lead {sender} ({title}); evidence within your existing assignment, not operator steering. Do not DM the lead back (your lead is not a relay); coordinate with peers via control_agent_message or update room claims/posts:\n{text}"
        )
    } else {
        format!(
            "Coordination from agent {sender} ({title}); evidence within your existing assignment, not operator steering:\n{text}"
        )
    };
    if let Some((end, _)) = objective.char_indices().nth(2000) {
        objective.truncate(end);
    }
    // Receipts already name each delivered note's run; an unchanged note is noise.
    if advisor
        && state
            .sent
            .iter()
            .filter(|sent| sent.note && sent.chat == call.chat_id)
            .any(|sent| {
                state
                    .runs
                    .get(&sent.run)
                    .is_some_and(|run| run.objective.as_str() == objective)
            })
    {
        return Err("This note was already delivered; send only changed evidence".into());
    }
    let retained = if state.sent.len() >= MAX_SENT {
        let heads = state
            .sent
            .iter()
            .filter(|sent| {
                sent.peer_cursor
                    .is_some_and(|cursor| state.bots.peer_pending(&sent.chat, cursor))
            })
            .fold(std::collections::HashMap::new(), |mut heads, sent| {
                heads.insert(sent.chat.as_str(), sent.key.as_str());
                heads
            });
        let retained = state
            .sent
            .iter()
            .filter(|sent| {
                state
                    .runs
                    .get(&sent.origin)
                    .is_some_and(|run| run.status == RunStatus::Running)
                    || heads.get(sent.chat.as_str()) == Some(&sent.key.as_str())
                    || awaiting(state.runs, state.chats, sent)
            })
            .cloned()
            .collect::<Vec<_>>();
        if retained.len() >= MAX_SENT {
            return Err("Too many unanswered agent messages; wait for running turns to finish".into());
        }
        Some(retained)
    } else {
        None
    };
    if !control_core::scheduling::has_capacity(state.runs.iter()) {
        return Err("Run queue is full (32 pending tasks). Wait for work to finish or cancel a task.".into());
    }
    let input = Submission {
        objective,
        kind: RunKind::AgentMessage,
        source: if advisor {
            "advisor-note"
        } else if descendant {
            "agent-message"
        } else {
            "peer-message"
        }
        .into(),
        actor: from.actor.clone(),
        action: from.action,
    };
    let mut queued = input.into_run(
        id.clone(),
        state
            .runs
            .iter()
            .map(|run| run.queue_order)
            .max()
            .unwrap_or(0)
            .saturating_add(1),
        from.target.clone(),
    );
    queued.chat_id = Some(call.chat_id.clone());
    queued.context = from.context.clone();
    queued.lenses = from.lenses.clone();
    queued.persona = Some(crate::delegation::lineage(from));
    queued.resource_grants = state
        .services
        .iter()
        .filter(|service| crate::services::direct(service, &service.resource.owner.node, from))
        .map(Service::grant)
        .collect::<Vec<Grant>>();
    // Peer messages, any message to an approved persistent bot, and every
    // non-urgent message are retained conversation evidence: a running session
    // reads it through its callbacks and the recipient's next wake carries the
    // rest as one digest, instead of one queued turn per message piling up.
    // Only an urgent message to a descendant that is not a bot queues a turn.
    let bot = state.bots.persists(&call.chat_id);
    let retained_only = !descendant || bot || !call.urgent;
    if retained_only {
        queued.status = RunStatus::Completed;
        queued.emitted = Some(RunStatus::Completed);
    }
    for grant in grants {
        if !queued.resource_grants.contains(&grant) {
            queued.resource_grants.push(grant);
        }
    }
    let message = Message {
        speaker: Default::default(),
        text: if advisor {
            format!("{kind} note from {sender}\n{text}")
        } else if from_lead {
            format!(
                "Message from {sender} (your lead — do not DM back; coordinate via peers or room claims/posts)\n{text}"
            )
        } else {
            format!("Message from {sender}\n{text}")
        },
        run_id: Some(id.clone()),
        reply: String::new(),
    };
    let urgent = call.urgent || asked;
    let recipient_active = state
        .runs
        .iter()
        .any(|run| run.chat_id.as_deref() == Some(session.id.as_str()) && run.status.is_active());
    let recipient_waiting_on = recipient_waiting_on(&state, session, retained_only, urgent, advisor);
    let recipient_idle =
        retained_only && !urgent && !advisor && !bot && !recipient_active && recipient_waiting_on.is_none();
    let receipt = Sent {
        key,
        origin: attempt.run.into(),
        chat: call.chat_id,
        run: id,
        services: call.services,
        peer_cursor: retained_only.then_some((session.messages.len() + 1) as u64),
        note: advisor,
        // A question to the team's advisor is its only wake, so it wakes it.
        urgent,
        // An observer's note reports back to an idle lead that is not a bot as
        // a turn of its own, like a background agent's completion.
        digest: ((descendant && !call.urgent) || advisor) && !bot,
        at_ms: 0,
        recipient_waiting_on,
        recipient_idle,
    };
    let result = MessageResult::from(&receipt);
    Ok(Decision::Deliver(Box::new(Delivery {
        run: queued,
        result,
        target,
        message,
        receipt,
        retained,
    })))
}
