//! The one cancel operation behind every interface: `/cancel` typed in a chat
//! from any client (web DM, TUI, Discord, the MCP `chat_cancel` tool) and the
//! Cancel button on the web's run rows. Adapters parse their input into a
//! [`Cancel`]; [`plan`] decides from the runs and chats what stops and what is
//! recorded; `chat::cancel` applies the plan.
use super::conversations::Session;
use super::runs::{Run, RunId, Runs};
use crate::identity::Actor;
use crate::runtime::RunStatus;
use control_journal::snapshot::Part;
use std::fmt;

/// What to cancel within a chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    /// `/cancel`: the chat's current run, else its next queued one.
    Current,
    /// `/cancel RUN`: one active run of the chat.
    Run(RunId),
    /// `/cancel all`: every proceeding run in the chat and the chats spawned
    /// from it, and their bots.
    All,
}
impl Scope {
    /// The argument of `/cancel`.
    pub(crate) fn parse(argument: &str) -> Self {
        match argument.trim() {
            "" => Self::Current,
            "all" => Self::All,
            run => Self::Run(run.into()),
        }
    }
    /// The command as a chat records it, whichever client sent it.
    pub(crate) fn command(&self) -> String {
        match self {
            Self::Current => "/cancel".into(),
            Self::Run(run) => format!("/cancel {run}"),
            Self::All => "/cancel all".into(),
        }
    }
}

/// One cancel request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Cancel {
    /// A command sent to `chat`, from any client: it acts as the chat's actor
    /// and reaches only that chat's runs (`All`: and its spawned chats').
    Chat { chat: String, scope: Scope },
    /// A run row's Cancel button: the local operator, on that run wherever it
    /// lives. A run in a chat is cancelled exactly as `/cancel RUN` there.
    Run(RunId),
}

/// What the caller is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reply {
    /// The run was executing; its worker is being stopped.
    Stopping,
    /// The run had not started, or was waiting for an answer.
    Cancelled,
    All {
        runs: usize,
        bots: usize,
        chats: usize,
    },
}
impl fmt::Display for Reply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stopping => f.write_str("Stopping the current run…"),
            Self::Cancelled => f.write_str("Pending run cancelled."),
            Self::All { runs, bots, chats } => write!(
                f,
                "Cancelled {runs} run(s) and stopped {bots} bot(s) across {chats} chat(s). Services keep running; /services lists them and /services stop all stops them."
            ),
        }
    }
}

/// The command and its reply, recorded in `chat`'s transcript; that chat's
/// goal stops.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Record {
    pub chat: String,
    pub command: String,
}

/// What one cancel does. Containers are not named: a run marked cancelling is
/// stopped by the worker that owns it, and services keep running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    /// Who cancels: authorized again per run, persona children included.
    pub actor: Actor,
    /// Runs to stop (`lifecycle::request_cancel`), with their persona children.
    pub runs: Vec<RunId>,
    /// Chats whose cancellation mark moves to `through`: decisions on requests
    /// their runs made so far never resume that work.
    pub marked: Vec<String>,
    pub through: u64,
    /// Chats whose bots stop.
    pub bots: Vec<String>,
    /// Absent for a run outside any chat.
    pub record: Option<Record>,
    pub reply: Reply,
}

/// Decides `cancel` over the runs and chats; `has_bot` says whether a chat
/// runs a bot. A refusal changes nothing.
pub(crate) fn plan(
    cancel: Cancel,
    runs: &Runs,
    chats: &[Part<Session>],
    has_bot: impl Fn(&str) -> bool,
) -> Result<Plan, &'static str> {
    let through = runs.iter().map(|run| run.queue_order).max().unwrap_or(0);
    let one = |run: &Run, actor: Actor, record: Option<Record>| Plan {
        actor,
        runs: vec![run.id().clone()],
        marked: record.iter().map(|record| record.chat.clone()).collect(),
        through,
        bots: Vec::new(),
        record,
        reply: match run.status {
            RunStatus::Running | RunStatus::Cancelling => Reply::Stopping,
            _ => Reply::Cancelled,
        },
    };
    let (chat, scope) = match cancel {
        Cancel::Run(id) => {
            let run = runs.get(&id).ok_or("Run not found.")?;
            if !run.status.is_active() {
                return Err("Run is already finished.");
            }
            let record = run
                .chat_id
                .clone()
                .filter(|chat| chats.iter().any(|session| session.id == *chat))
                .map(|chat| Record {
                    chat,
                    command: Scope::Run(id).command(),
                });
            return Ok(one(run, Actor::LocalOperator, record));
        }
        Cancel::Chat { chat, scope } => (chat, scope),
    };
    let actor = chats
        .iter()
        .find(|session| session.id == chat)
        .map(|session| session.actor.clone())
        .ok_or("Chat not found.")?;
    let command = scope.command();
    // The chat's current run, else its next queued one, among `named`.
    let pending = |named: Option<&RunId>| {
        runs.iter()
            .filter(|run| run.chat_id.as_deref() == Some(chat.as_str()))
            .filter(|run| run.status.is_active())
            .filter(|run| named.is_none_or(|id| run.id() == id))
            .min_by_key(|run| (run.status == RunStatus::Queued, run.queue_order))
            .ok_or("No matching pending run in this chat.")
    };
    let run = match &scope {
        Scope::Current => pending(None)?,
        Scope::Run(id) => pending(Some(id))?,
        Scope::All => {
            let tree = crate::chat::Lineage::of(chats).subtree([chat.as_str()]);
            let marked = chats
                .iter()
                .map(|session| session.id.clone())
                .filter(|id| tree.contains(id.as_str()))
                .collect::<Vec<_>>();
            let stopped = runs
                .iter()
                .filter(|run| run.chat_id.as_deref().is_some_and(|chat| tree.contains(chat)))
                .filter(|run| run.status.is_proceeding())
                .filter(|run| actor == Actor::LocalOperator || run.actor == actor)
                .map(|run| run.id().clone())
                .collect::<Vec<_>>();
            let bots = marked.iter().filter(|chat| has_bot(chat)).cloned().collect::<Vec<_>>();
            return Ok(Plan {
                reply: Reply::All {
                    runs: stopped.len(),
                    bots: bots.len(),
                    chats: marked.len(),
                },
                actor,
                runs: stopped,
                marked,
                through,
                bots,
                record: Some(Record { chat, command }),
            });
        }
    };
    Ok(one(run, actor, Some(Record { chat, command })))
}

#[cfg(test)]
mod tests;
