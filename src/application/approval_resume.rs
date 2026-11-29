//! Approval eligibility and publication over borrowed records; no I/O or policy.
//! The host admits candidates and checkpoints publication with request receipts.
use super::conversations::{Message, Session};
use super::runs::{Run, Runs};
use crate::runtime::RunStatus;
use control_context::agent_policy::{MessageSpeaker, RunKind};
use control_journal::snapshot::Part;

/// Chat note headings for operator decisions. Notes stored before messages
/// recorded a speaker are recognised by these exact headings.
pub(crate) const PORT_DECISIONS: &str = "Port decisions";
pub(crate) const BOT_DECISIONS: &str = "Bot decisions";
pub(crate) const HEADINGS: [&str; 2] = [PORT_DECISIONS, BOT_DECISIONS];
/// Newer than speaker records, so never needed for legacy recognition.
pub(crate) const FOLDER_DECISIONS: &str = "Folder decisions";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The chat is busy or there is no capacity; try again later.
    Wait,
    Resumed(String),
    /// Only record the decisions; a newer human turn or failed authorization
    /// or completion check prevents starting another turn.
    Noted,
}

pub(crate) struct Edit<'a> {
    pub runs: &'a mut crate::application::runs::Runs,
    pub notice: &'a mut String,
    pub chats: &'a mut [Part<Session>],
}

/// Publish an already-admitted continuation and its note over borrowed records.
/// No I/O, IDs, clock, policy lookup or dispatcher notification. The driver must
/// checkpoint these edits with its request receipts before waking a dispatcher.
/// Keep exclusive ownership through acknowledgement; this is not an async plan.
#[inline]
pub(crate) fn record(edit: Edit<'_>, chat: &str, run: Option<Run>, text: String) -> Outcome {
    let run_id = run.as_ref().map(|run| run.id().as_str().to_owned());
    if let Some(run) = run {
        edit.runs.push(run);
        *edit.notice = "Run queued.".into();
    }
    if let Some(session) = edit.chats.iter_mut().find(|session| session.id == chat) {
        // A Control notice, never operator input, with or without a continuation.
        session.messages.push(Message::notice(text, run_id.clone()));
        session.revision = session.revision.saturating_add(1);
    }
    run_id.map_or(Outcome::Noted, Outcome::Resumed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Eligibility {
    Wait,
    Note,
    Candidate(usize),
}

/// Request IDs name the originating turns. Later design answers continue their
/// task; later human turns steer it. A queued human turn that a requesting turn
/// absorbed (delivered and processed while it ran) was seen by that turn, so it
/// neither steers nor stands in as the latest turn. Any live turn in this chat
/// defers decisions.
/// `cancelled_through` is the chat's operator-cancellation mark (the highest run
/// `queue_order` at its latest cancellation): a request made by a run queued
/// before it belongs to cancelled work and is only noted.
/// Candidate indices are valid only under the caller's existing exclusive state
/// ownership; they are not plans to retain across another writer or an await.
pub(crate) fn decide(runs: &Runs, chat: &str, origins: &[&str], cancelled_through: Option<u64>) -> Eligibility {
    // Scans test the inline status and kind before the chat id, whose text
    // lives on the heap: most retained runs are finished or host-queued.
    let in_chat = |run: &Run| run.chat_id.as_deref() == Some(chat);
    if runs.iter().any(|run| run.status.is_active() && in_chat(run)) {
        return Eligibility::Wait;
    }
    let requested = runs.iter().rposition(|run| origins.contains(&run.id().as_str()));
    let counts = |run: &Run| !run.absorbed_by().is_some_and(|active| origins.contains(&active));
    let latest = runs.iter().rposition(|run| in_chat(run) && counts(run));
    let steered = requested.is_some_and(|at| {
        runs.iter().skip(at + 1).any(|run| {
            run.kind.speaker() == MessageSpeaker::User
                && run.kind != RunKind::DesignAnswer
                && in_chat(run)
                && counts(run)
        })
    });
    let cancelled = requested
        .zip(cancelled_through)
        .is_some_and(|(at, through)| runs[at].queue_order <= through);
    match (requested, latest) {
        // A turn cut off before its handoff resumes from its host checkpoint.
        (Some(_), Some(at))
            if !steered
                && !cancelled
                && (runs[at].status == RunStatus::Completed || crate::attempt_control::cut_off(&runs[at])) =>
        {
            Eligibility::Candidate(at)
        }
        _ => Eligibility::Note,
    }
}

#[cfg(test)]
mod tests;
