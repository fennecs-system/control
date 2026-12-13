//! Watch source projections, wake descriptions, recovery notes, and observer prompts.
use super::*;

/// Every active watch a chat owns is a topic of its bot; `pending` also keeps
/// finished watches whose last output and exit are not yet offered.
pub(super) fn watch_sources(state: &State, chat: &str) -> Vec<Source> {
    watch_topics(state, chat, false)
}
pub(super) fn watch_topics(state: &State, chat: &str, pending: bool) -> Vec<Source> {
    state
        .watches
        .iter()
        .filter(|w| {
            w.chat == chat
                && (w.active()
                    || (pending
                        && (w.lines > 0
                            || w.pending_notifications() > 0
                            || w.held_notifications() > 0
                            || !w.exits.is_empty()
                            || w.gap.is_some())))
        })
        .map(|w| Source::Topic(watch(&w.id)))
        .collect()
}
/// Redefinitions that keep each bot subscribed to exactly its chat's watches.
pub(super) fn drifted(state: &State, pending: bool) -> Vec<Definition> {
    state
        .bots
        .supervisor
        .definitions()
        .filter_map(|definition| {
            let mut sources = definition
                .sources
                .iter()
                .filter(|s| !matches!(s, Source::Topic(t) if t.kind == "watch"))
                .cloned()
                .collect::<Vec<_>>();
            sources.extend(watch_topics(state, &definition.chat.0, pending));
            // Permanent bots follow the node's current digest bound.
            let defer_ms = (definition.restart == Restart::Permanent).then(|| digest_ms(state));
            ((sources != definition.sources || defer_ms != definition.defer_ms) && !sources.is_empty()).then(|| {
                Definition {
                    sources,
                    defer_ms,
                    ..definition.clone()
                }
            })
        })
        .collect()
}
/// How long a bot's non-urgent peer messages wait for another wake.
pub(super) fn digest_ms(state: &State) -> u64 {
    state.runtime.execution.peer_digest_seconds.saturating_mul(1000)
}
/// Spooled watch lines and exits not yet offered, ordered by cursor per topic.
pub(super) fn watch_events(state: &mut State) -> Vec<(Topic, u64, Message)> {
    let mut events = Vec::new();
    for w in &mut state.watches {
        if w.lines > 0 {
            events.push((
                watch(&w.id),
                w.wake_seq.unwrap_or(w.line_seq),
                Message::Lines(std::mem::take(&mut w.lines)),
            ));
        }
        if let Some(notifications) = &mut w.notifications
            && notifications.pending > 0
        {
            events.push((
                watch(&w.id),
                notifications.through,
                Message::Notifications(std::mem::take(&mut notifications.pending)),
            ));
        }
        if let Some(gap) = w.gap.take() {
            events.push((
                watch(&w.id),
                gap.through,
                Message::Gap {
                    after: gap.after,
                    through: gap.through,
                },
            ));
        }
        for exit in w.exits.drain(..) {
            events.push((
                watch(&w.id),
                exit.seq,
                Message::Exit {
                    code: exit.code,
                    signal: exit.signal,
                    exits: 1,
                    gave_up: exit.gave_up,
                },
            ));
        }
    }
    events.sort_by(|a, b| (&a.0.name, a.1).cmp(&(&b.0.name, b.1)));
    events
}
pub(super) fn pending_watch_events(state: &State) -> bool {
    state
        .watches
        .iter()
        .any(|w| w.lines > 0 || w.pending_notifications() > 0 || !w.exits.is_empty() || w.gap.is_some())
}

pub(super) fn describe(state: &State, reasons: &[Reason], occurrence: Option<&str>) -> String {
    let name = |id: &str| {
        state
            .watches
            .iter()
            .find(|w| w.id == id)
            .map_or(id.to_owned(), |w| format!("{} ({id})", w.name))
    };
    let events = reasons
        .iter()
        .filter(|r| occurrence.is_none() || !matches!(r, Reason::Scheduled(_)));
    let descriptions = events.map(|reason| match reason {
        Reason::Info { topic, info: Message::Post, .. } => format!("new messages in room #{}", topic.name),
        Reason::Info { info: Message::Peer, .. } => "urgent targeted peer coordination (in this conversation)".into(),
        Reason::Info { info: Message::Retained, .. } => "unread non-urgent peer messages".into(),
        Reason::Info { info: Message::Note, .. } => "an observer's note (read-only evidence, not steering; in this conversation)".into(),
        Reason::Info { topic, info: Message::Lifecycle(facts), .. } => facts.describe(&topic.name),
        Reason::Info { info: Message::Node(teams), .. } => teams.iter().map(|(root, facts)| facts.describe(root)).collect::<Vec<_>>().join("; "),
        Reason::Info { topic, info: Message::Claim, .. } => format!("claim {} changed; read the room's claims", topic.name),
        Reason::Info { topic, info: Message::Resolved(outcome), .. } => format!("awaited claim {} resolved as {}; read the room claims and act on the outcome", topic.name, crate::rooms::claims::outcome_name(*outcome)),
        Reason::Info { topic, info: Message::Lines(lines), .. } => {
            let recent = state.watches.iter().find(|w| w.id == topic.name).map(|w| w.recent.clone()).unwrap_or_default();
            format!("{lines} new lines from watch {}; latest (untrusted output): {}", name(&topic.name), recent.join(" | "))
        }
        Reason::Info { topic, info: Message::Notifications(count), .. } => {
            let recent = state.watches.iter().find(|w| w.id == topic.name).and_then(|w| w.notifications.as_ref());
            format!("{count} explicit notifications from watch {}; latest (untrusted program claims): {}", name(&topic.name), recent.map_or(String::new(), |notifications| notifications.recent.join(" | ")))
        }
        Reason::Info { topic, info: Message::Exit { code, signal, exits, gave_up }, .. } => format!(
            "watch {} exited{}{} ({exits} time(s)){}",
            name(&topic.name),
            code.map_or(String::new(), |code| format!(" with code {code}")),
            signal.map_or(String::new(), |signal| format!(" on signal {signal}")),
            if *gave_up { "; it restarted too often and was retired" } else { "" },
        ),
        Reason::Info { topic, info: Message::Gap { after, through }, .. } => format!("watch {} has missing source events after {after} through {through}; inspect the service and retained evidence before acting", name(&topic.name)),
        Reason::Timer | Reason::Scheduled(_) => "your scheduled check-in".into(),
        Reason::Continue => "unfinished runnable work from your committed checkpoint".into(),
        Reason::Overflow { dropped, topics } => format!("{dropped} more events than fit; re-read {} source(s) directly", topics.len()),
    });
    occurrence
        .map(str::to_owned)
        .into_iter()
        .chain(descriptions)
        .collect::<Vec<_>>()
        .join("; ")
}

/// A bot wake's objective. Only a wake by room posts lists them, so only that
/// wake says not to re-read them.
pub(super) fn objective(woke: &str, recovery: Option<&str>, posts: bool, scheduled: bool) -> String {
    let woke = woke.chars().take(400).collect::<String>();
    let recovery = recovery.map_or(String::new(), |note| {
        format!(" {}", note.chars().take(RECOVERY_NOTE).collect::<String>())
    });
    let listed = if posts {
        " This wake lists the room posts that woke you; do not re-read them."
    } else {
        ""
    };
    if scheduled {
        format!("Bot wake: {woke}{listed}{recovery}")
    } else {
        format!("Bot wake: continue the original goal in this active session.{listed} Triggered by: {woke}.{recovery}")
    }
}
/// Whether new room posts are among the wake reasons.
pub(super) fn posts(reasons: &[Reason]) -> bool {
    reasons.iter().any(|reason| {
        matches!(
            reason,
            Reason::Info {
                info: Message::Post,
                ..
            }
        )
    })
}
/// Characters of recovery guidance in a wake objective; the host's rejection
/// is bounded separately when recorded.
const RECOVERY_NOTE: usize = 1_600;
/// Wake guidance after a turn of `chat` ended without an accepted handoff:
/// the host's last rejection for that attempt, so the agent repairs its
/// receipts instead of re-verifying a world its notes already describe.
/// Typed host records only; the model's prose is never parsed.
pub(super) fn recovery_note(state: &State, chat: &str, failed: &crate::runtime::Run) -> String {
    let generation = failed
        .attempts
        .last()
        .and_then(|attempt| attempt.workspace_id.as_deref());
    let rejected = state
        .chats
        .iter()
        .find(|c| c.id == chat)
        .and_then(|c| c.continuity.as_ref())
        .and_then(|c| c.checkpointing.rejected.as_ref())
        .filter(|r| Some(r.generation.as_str()) == generation);
    match rejected {
        Some(rejection) => format!("Checkpoint recovery: your previous turn's control_turn_handoff was rejected, so nothing it did was committed. Host error: \"{}\". Your workspace, services and watches are as that turn left them; do not re-verify them or start new watches. Fix the handoff itself: call control_turn_handoff {{\"disposition\":{{\"kind\":\"continue\"}}}} (or wait or done) and omit processed, so the host applies every receipt delivered in this session that follows the committed position.{}", if unseen_range(&rejection.error) { rejection.error.split(". ").next().unwrap_or_default() } else { &rejection.error }, if unseen_range(&rejection.error) { UNSEEN_RANGE } else { "" }),
        None => "Checkpoint recovery: your previous turn ended without calling control_turn_handoff, so nothing was committed and it is treated as waiting. Do not repeat its checks; act only on new evidence, and call control_turn_handoff (continue, wait or done) before you yield.".into(),
    }
}
/// Wake guidance after the chat's latest turn was cut off before its handoff
/// (time limit, model-step cap or provider failure): its unpublished work is a
/// recovery candidate and its claims are still its own.
pub(super) fn timeout_note(latest: &crate::runtime::Run) -> Option<String> {
    use crate::attempt_control::Termination;
    cut_off(latest).then(|| {
        match latest.attempts.last().and_then(|attempt| attempt.termination) {
            Some(Termination::TimedOut) => TIMEOUT_NOTE,
            Some(Termination::StepLimit) => STEP_LIMIT_NOTE,
            _ => PROVIDER_NOTE,
        }
        .to_owned()
    })
}
/// The run failed because the host stopped it at its attempt time limit.
pub(super) fn timed_out(run: &crate::runtime::Run) -> bool {
    stopped_by(run, crate::attempt_control::Termination::TimedOut)
}
pub(super) fn stopped_by(run: &crate::runtime::Run, cause: crate::attempt_control::Termination) -> bool {
    run.status == RunStatus::Failed
        && run
            .attempts
            .last()
            .is_some_and(|attempt| attempt.termination == Some(cause))
}
use crate::attempt_control::cut_off;
pub(crate) const TIMEOUT_NOTE: &str = "Your previous turn hit its time limit before checkpointing: resume from the host checkpoint in your working notes rather than redoing it, restoring files with the control_recovery call it names; keep your claims, delegate or run long work in a routine, and hand off before the limit.";
pub(crate) const STEP_LIMIT_NOTE: &str = "Your previous turn used all its model steps before checkpointing: resume from the host checkpoint in your working notes rather than redoing it, restoring files with the control_recovery call it names; do not retry a failing command in a loop, and hand off (waiting on what you depend on) before the step limit.";
pub(crate) const PROVIDER_NOTE: &str = "Your previous turn ended on a model provider failure before checkpointing: resume from the host checkpoint in your working notes rather than redoing it, restoring files with the control_recovery call it names, and hand off before you yield.";
/// The handoff named a receipt that starts after its source's committed
/// position: an earlier receipt of that source was left out. These are the
/// host's own mailbox errors, not model prose.
fn unseen_range(error: &str) -> bool {
    error.starts_with("Cannot process an unseen event range") || error.starts_with("First event range requires")
}
pub(crate) const UNSEEN_RANGE: &str = " That error means a listed receipt starts after the last committed position of its source, because an earlier receipt from the same source was left out. Receipts from the previous turn are not valid now. Omit processed from your handoff: the host then applies only receipts that follow each source's committed position and reports the rest as left_pending.";
/// An advisor turn is a fresh read-only review of its team, rebuilt from the
/// journal; its captured lenses carry the procedure. Notes to its team are its
/// only effect.
pub(crate) fn advice(woke: &str, lead: &str) -> String {
    let woke = woke.chars().take(1000).collect::<String>();
    format!(
        "You are this task tree's read-only monitor, woken by host facts: {woke}. Inspect the team with control_room_read and control_room_plan and, following the Team monitor guidance, send at most one concise note with control_agent_message: to the member the fact is about, or to the lead's steering chat {lead} only for what members cannot settle themselves; send nothing when evidence is unchanged. End the turn when done."
    )
}
/// An advisor's turn: answer the members who asked. It hears no host facts.
pub(crate) fn answer(woke: &str) -> String {
    let woke = woke.chars().take(400).collect::<String>();
    format!(
        "You are this task tree's read-only advisor, woken by: {woke}. Following the Team advisor guidance, answer each team member's question among your unread messages with one concise note to that member with control_agent_message: a concrete next step. Read control_room_read only as far as the question needs; send nothing unasked. End the turn when done."
    )
}
/// An acceptance check's turn: compare the finished result with the request.
pub(crate) fn acceptance(woke: &str, lead: &str) -> String {
    let woke = woke.chars().take(400).collect::<String>();
    format!(
        "You are this task tree's read-only acceptance check, woken by: {woke}. Following the Acceptance check guidance, compare the result (control_room_read: posts, claims and their evidence) with the request in your original objective. If it falls short, send one concise note with control_agent_message to the member who closed that claim, or to the lead's steering chat {lead} only if no member owns it; send nothing when the result is acceptable or evidence is unchanged. End the turn when done."
    )
}
/// An antibody turn: a fresh read-only review of the teams named in its facts,
/// or a patrol of the node on its timer.
pub(crate) fn patrol(woke: &str) -> String {
    let woke = woke.chars().take(2000).collect::<String>();
    format!(
        "You are this node's read-only antibody, woken by: {woke}. Following the Antibodies guidance, check the named teams (or the whole node on a patrol) with control_intel_brief. For a team working against its goal, send its lead's steering chat at most one concise note with control_agent_message; escalate with control_operator_notify only when the lead is not fixing it or the operator is needed. Send nothing when evidence is unchanged. End the turn when done."
    )
}
/// Whether any team outside `antibody`'s own tree has a queued or running turn,
/// or started one after `since` (unix ms).
pub(super) fn active_since(state: &State, antibody: &str, since: u64) -> bool {
    let own = root(state, antibody);
    let tree = state
        .chats
        .iter()
        .filter(|chat| root(state, &chat.id) == own)
        .map(|chat| chat.id.as_str())
        .collect::<std::collections::HashSet<_>>();
    state
        .runtime
        .runs
        .iter()
        .rev()
        .filter(|run| run.chat_id.as_deref().is_none_or(|chat| !tree.contains(chat)))
        .any(|run| {
            matches!(run.status, RunStatus::Queued | RunStatus::Running)
                || run.created_ms().is_some_and(|at| at > since)
        })
}
