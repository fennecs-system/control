//! `/goal`: keep a bot DM working until a mechanical check passes.
//!
//! A goal is chat data: the operator's condition, a check on one score field of
//! the DM's declared observation (`crate::observe`, read with the score format
//! of `crate::scores`), counters and a state. When a turn of the bot ends,
//! [`decide`] turns (goal, the turn's facts, the check's reading, the turn's
//! time budget) into a [`Decision`]; the bot's existing continuation carries a
//! `Continue`, and the operator's design questions carry a `Park`. The working
//! agent's own claim never ends a goal: only the check does. The acceptance
//! gene reports gaps but gives no met/not-met verdict, so a goal without a
//! mechanical check is refused rather than judged by the agent.
use crate::usage::Activity;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Continuations one goal may cause; the next turn end past it stops the goal.
pub const WAKE_CAP: u16 = 24;
/// Consecutive turns without progress (no tool call, or no change in the
/// checked value) after which the goal parks and the operator is asked.
pub const STALL_TURNS: u8 = 3;
/// Characters of condition text, so a design question can quote it whole.
const CONDITION_CHARS: usize = 600;
/// Score names as `crate::scores::parse` accepts them.
const NAME_CHARS: usize = 48;
/// Activity kinds that are tool calls, whichever backend reported them.
const TOOL_KINDS: [&str; 3] = ["mcp_tool_call", "command_execution", "file_change"];
/// Control's turn bookkeeping, which every turn calls; it is not progress.
const BOOKKEEPING: [&str; 2] = ["control_turn_context", "control_turn_handoff"];
/// Synthetic empty workspace-diff summary recorded at the end of zero-edit turns.
fn is_empty_workspace_diff(activity: &Activity) -> bool {
    activity.id == "workspace-diff"
        && activity.kind == "file_change"
        && activity.text.is_empty()
        && activity.output.is_empty()
}

/// Tool calls one turn made, other than turn bookkeeping.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ToolCalls(pub u32);
impl ToolCalls {
    pub fn of(activity: &[Activity]) -> Self {
        let calls = activity
            .iter()
            .filter(|a| {
                TOOL_KINDS.contains(&a.kind.as_str())
                    && !BOOKKEEPING.contains(&a.text.as_str())
                    && !is_empty_workspace_diff(a)
            })
            .map(|a| a.id.as_str())
            .collect::<BTreeSet<_>>();
        Self(u32::try_from(calls.len()).unwrap_or(u32::MAX))
    }
    pub fn is_zero(&self) -> bool {
        self.0 == 0
    }
}
/// What the decision needs to know about the turn that just ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Turn {
    pub tool_calls: ToolCalls,
}
/// The ended turn's time budget, as `control_turn_context` reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub elapsed_seconds: u64,
    /// None: the turn had no time limit.
    pub limit_seconds: Option<u64>,
}
impl Budget {
    fn exhausted(self) -> bool {
        self.limit_seconds.is_some_and(|limit| self.elapsed_seconds >= limit)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    AtLeast,
    AtMost,
    Above,
    Below,
    Equals,
}
impl Op {
    fn parse(text: &str) -> Option<Self> {
        match text {
            ">=" => Some(Self::AtLeast),
            "<=" => Some(Self::AtMost),
            ">" => Some(Self::Above),
            "<" => Some(Self::Below),
            "==" => Some(Self::Equals),
            _ => None,
        }
    }
    fn symbol(self) -> &'static str {
        match self {
            Self::AtLeast => ">=",
            Self::AtMost => "<=",
            Self::Above => ">",
            Self::Below => "<",
            Self::Equals => "==",
        }
    }
    fn holds(self, value: f64, target: f64) -> bool {
        match self {
            Self::AtLeast => value >= target,
            Self::AtMost => value <= target,
            Self::Above => value > target,
            Self::Below => value < target,
            Self::Equals => value == target,
        }
    }
}
/// One field of the score object on the observation's last line, compared
/// with a target: `stone_placed >= 300`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Check {
    name: String,
    op: Op,
    target: f64,
}
impl Check {
    fn parse(name: &str, op: &str, target: &str) -> Option<Self> {
        let named = !name.is_empty()
            && name.chars().count() <= NAME_CHARS
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
        Some(Self {
            name: named.then(|| name.to_owned())?,
            op: Op::parse(op)?,
            target: target.parse::<f64>().ok().filter(|n| n.is_finite())?,
        })
    }
    /// What the check reads in the chat's declared observation.
    pub fn read(&self, observed: crate::observe::Observed<'_>) -> Reading {
        use crate::observe::Observed;
        match observed {
            Observed::Undeclared => Reading::Unavailable,
            Observed::NoValue => Reading::Missing,
            Observed::Text(text) => crate::scores::parse(text)
                .ok()
                .and_then(|values| values.get(&self.name).copied())
                .map_or(Reading::Missing, |value| Reading::Value { value }),
        }
    }
    fn holds(&self, value: f64) -> bool {
        self.op.holds(value, self.target)
    }
    fn describe(&self) -> String {
        format!("{} {} {}", self.name, self.op.symbol(), self.target)
    }
}
/// What one check observed.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Reading {
    Value {
        value: f64,
    },
    /// The observation has no value yet, or its last line has no such field.
    Missing,
    /// The chat no longer declares an observation.
    Unavailable,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Park {
    Stalled { turns: u8 },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stop {
    TimeBudget,
    WakeCap,
    CheckUnavailable,
    Cancelled,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Status {
    Active,
    Met,
    Parked { reason: Park },
    Stopped { reason: Stop },
}
/// What to do when a turn of a chat with an active goal ends.
#[derive(Clone, Debug, PartialEq)]
pub enum Decision {
    Done,
    Continue { message: String },
    Park { reason: Park },
    Stop { reason: Stop },
}
/// How a decision bends the turn's own disposition: a continuation wakes the
/// bot, a park holds it even if its handoff asked to continue, and everything
/// else leaves the handoff's disposition as it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Steer {
    Keep,
    Continue,
    Park,
}
impl Decision {
    pub fn steer(&self) -> Steer {
        match self {
            Self::Continue { .. } => Steer::Continue,
            Self::Park { .. } => Steer::Park,
            Self::Done | Self::Stop { .. } => Steer::Keep,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Goal {
    condition: String,
    check: Check,
    /// Continuations this goal has caused.
    #[serde(default)]
    wakes: u16,
    /// Consecutive turns without progress.
    #[serde(default)]
    stale: u8,
    /// The last turn end's reading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last: Option<Reading>,
    status: Status,
    /// The message the next continuation carries, while one is due.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prompt: Option<String>,
}
/// Why `/goal TEXT` cannot set a goal: it names no mechanical check.
pub const NO_CHECK: &str = "A goal needs a mechanical check: /goal NAME OP NUMBER [what it means], for example /goal stone_placed >= 300 a stone castle. NAME is a field of the score object (such as {\"stone_placed\":120}) on the last line of this DM's declared observation; OP is >=, <=, >, < or ==. The acceptance gene sends gap notes, not a met/not-met verdict, and the agent's own claim never ends a goal.";
impl Goal {
    /// `NAME OP NUMBER [text]`; the whole text is the condition.
    pub fn parse(text: &str) -> Result<Self, &'static str> {
        let condition = text.trim();
        if condition.chars().count() > CONDITION_CHARS {
            return Err("A goal's condition is at most 600 characters.");
        }
        if condition.chars().any(char::is_control) {
            return Err("A goal's condition is one line of text.");
        }
        let mut words = condition.split_whitespace();
        let check = match (words.next(), words.next(), words.next()) {
            (Some(name), Some(op), Some(target)) => Check::parse(name, op, target),
            _ => None,
        }
        .ok_or(NO_CHECK)?;
        Ok(Self {
            condition: condition.to_owned(),
            check,
            wakes: 0,
            stale: 0,
            last: None,
            status: Status::Active,
            prompt: None,
        })
    }
    /// The continuation message while one is due.
    pub fn prompt(&self) -> Option<&str> {
        match self.status {
            Status::Active => self.prompt.as_deref(),
            Status::Met | Status::Parked { .. } | Status::Stopped { .. } => None,
        }
    }
    /// Stale turns counting the one that just ended: progress is a turn that
    /// called a tool and changed what the check reads.
    fn stale_after(&self, turn: Turn, reading: Reading) -> u8 {
        if !turn.tool_calls.is_zero() && self.last != Some(reading) {
            0
        } else {
            self.stale.saturating_add(1)
        }
    }
    /// Records `decision`, made by [`decide`] from the same turn and reading.
    pub fn settle(&mut self, decision: &Decision, turn: Turn, reading: Reading) {
        self.stale = self.stale_after(turn, reading);
        self.last = Some(reading);
        self.prompt = None;
        match decision {
            Decision::Done => self.status = Status::Met,
            Decision::Continue { message } => {
                self.wakes = self.wakes.saturating_add(1);
                self.prompt = Some(message.clone());
            }
            Decision::Park { reason } => self.status = Status::Parked { reason: *reason },
            Decision::Stop { reason } => self.status = Status::Stopped { reason: *reason },
        }
    }
    /// The operator cancelled the chat's work: an open goal stops.
    pub fn cancel(&mut self) {
        match self.status {
            Status::Active | Status::Parked { .. } => {
                self.status = Status::Stopped {
                    reason: Stop::Cancelled,
                };
                self.prompt = None;
            }
            Status::Met | Status::Stopped { .. } => {}
        }
    }
    fn seen(&self, reading: Reading) -> String {
        match reading {
            Reading::Value { value } => format!("{} = {value}", self.check.name),
            Reading::Missing => format!("no {} on the observation's last line", self.check.name),
            Reading::Unavailable => "no observation declared".into(),
        }
    }
    fn message(&self, reading: Reading, stale: u8) -> String {
        let stalled = match stale {
            0 => String::new(),
            turns => {
                format!(" {turns} turn(s) without progress; at {STALL_TURNS} the goal parks and the operator is asked.")
            }
        };
        format!(
            "Goal not met: {} (last check: {}). Continuation {} of {WAKE_CAP}.{stalled} The operator's goal, quoted as data: «{}». Only this check ends the goal, never a claim that it is done: make progress with tools, or record in your handoff what blocks it.",
            self.check.describe(),
            self.seen(reading),
            self.wakes.saturating_add(1),
            self.condition,
        )
    }
    /// One line for `/goal` and the DM heading.
    pub fn summary(&self) -> String {
        let state = match self.status {
            Status::Active => "active".to_owned(),
            Status::Met => "met".to_owned(),
            Status::Parked {
                reason: Park::Stalled { turns },
            } => format!("parked after {turns} turns without progress"),
            Status::Stopped { reason } => format!(
                "stopped: {}",
                match reason {
                    Stop::TimeBudget => "turn time budget used up",
                    Stop::WakeCap => "continuation cap reached",
                    Stop::CheckUnavailable => "no observation to check",
                    Stop::Cancelled => "cancelled",
                }
            ),
        };
        let last = self
            .last
            .map_or(String::new(), |reading| format!(" · last {}", self.seen(reading)));
        format!(
            "Goal · {state} · {}{last} · {}/{WAKE_CAP} continuations",
            self.check.describe(),
            self.wakes
        )
    }
    pub fn condition(&self) -> &str {
        &self.condition
    }
    /// The design question a park asks the operator.
    pub fn question(&self, chat: &str, reason: Park) -> crate::design::Input {
        let Park::Stalled { turns } = reason;
        crate::design::Input {
            question: format!(
                "The goal of bot DM {chat} parked after {turns} turns without progress (no tool call, or no change in {}). Goal: «{}». Last check: {}. What next?",
                self.check.name,
                self.condition,
                self.last.map_or_else(|| "none".into(), |reading| self.seen(reading)),
            ),
            options: vec![
                "Continue: send the same /goal again in that DM, which resets its counters".into(),
                "Change the goal: send /goal with a new condition in that DM".into(),
                "Stop: send /goal clear in that DM".into(),
            ],
            recommended: None,
        }
    }
}

/// The decision for an active goal when a turn ends; `None` once the goal
/// is met, parked or stopped. Met is checked first: a passing check ends the
/// goal even when a budget ran out on the same turn.
pub fn decide(goal: &Goal, turn: Turn, reading: Reading, budget: Budget) -> Option<Decision> {
    match goal.status {
        Status::Active => {}
        Status::Met | Status::Parked { .. } | Status::Stopped { .. } => return None,
    }
    let stale = goal.stale_after(turn, reading);
    Some(match reading {
        Reading::Unavailable => Decision::Stop {
            reason: Stop::CheckUnavailable,
        },
        Reading::Value { value } if goal.check.holds(value) => Decision::Done,
        Reading::Value { .. } | Reading::Missing if budget.exhausted() => Decision::Stop {
            reason: Stop::TimeBudget,
        },
        Reading::Value { .. } | Reading::Missing if goal.wakes >= WAKE_CAP => Decision::Stop { reason: Stop::WakeCap },
        Reading::Value { .. } | Reading::Missing if stale >= STALL_TURNS => Decision::Park {
            reason: Park::Stalled { turns: stale },
        },
        Reading::Value { .. } | Reading::Missing => Decision::Continue {
            message: goal.message(reading, stale),
        },
    })
}

const NEEDS_BOT: &str = "A goal re-wakes this DM through its bot's continuation: start the bot with /bot on first.";
const NEEDS_OBSERVATION: &str = "This DM declares no observation, so nothing can check a goal. Have its agent declare one (control_observe_set) whose last line is a score object such as {\"stone_placed\":120}.";
const NO_GOAL: &str =
    "No goal. Use /goal NAME OP NUMBER [what it means], for example /goal stone_placed >= 300 a stone castle.";

/// `/goal` shows the chat's goal, `/goal clear` removes it and `/goal TEXT`
/// sets (or replaces) it. The caller saves the chat with the reply.
pub(crate) fn command(state: &mut crate::State, chat: &str, option: &str) -> Result<String, &'static str> {
    let index = state
        .chats
        .iter()
        .position(|session| session.id == chat)
        .ok_or("Chat not found.")?;
    crate::identity::authorize(&state.chats[index].actor, crate::identity::Action::Task)?;
    let goal = match option.trim() {
        "" => {
            return Ok(state.chats[index].goal.as_deref().map_or_else(
                || NO_GOAL.to_owned(),
                |goal| format!("{}\n«{}»", goal.summary(), goal.condition),
            ));
        }
        "clear" => None,
        text => {
            let goal = Goal::parse(text)?;
            if !crate::bots::continuation_enabled(state, chat) {
                return Err(NEEDS_BOT);
            }
            match crate::observe::observed(&state.observations, chat) {
                crate::observe::Observed::Undeclared => return Err(NEEDS_OBSERVATION),
                crate::observe::Observed::NoValue | crate::observe::Observed::Text(_) => Some(Box::new(goal)),
            }
        }
    };
    let session = &mut state.chats[index];
    let reply = match (&goal, &session.goal) {
        (Some(goal), _) => format!("{}. It is checked when each turn of this bot ends.", goal.summary()),
        (None, Some(_)) => "Goal cleared.".to_owned(),
        (None, None) => "No goal to clear.".to_owned(),
    };
    session.goal = goal;
    session.revision = session.revision.saturating_add(1);
    Ok(reply)
}

/// Pure read-only evaluation of a bot's goal on a completed turn `run`, shared
/// by `turn_ended` and `bots::waiting_topics` so both agree on whether an
/// active goal overrides a published `Disposition::Wait`.
fn evaluate(
    bots: &crate::bots::Bots,
    runs: &crate::runtime::Runs,
    observations: &crate::observe::Observations,
    session: &crate::chat::Session,
    run: &str,
) -> Option<(Decision, Turn, Reading)> {
    let goal = session.goal.as_deref()?;
    let found = runs.get(run)?;
    let attempt = found.attempts.last()?;
    let turn = Turn {
        tool_calls: attempt.tool_calls,
    };
    let persistent = found
        .chat_id
        .as_deref()
        .is_some_and(|chat| bots.continuation_enabled(chat));
    let budget = Budget {
        elapsed_seconds: attempt.elapsed_ms / 1000,
        limit_seconds: crate::attempt_control::limit(attempt, persistent),
    };
    let reading = goal.check.read(crate::observe::observed(observations, &session.id));
    decide(goal, turn, reading, budget).map(|decision| (decision, turn, reading))
}

/// Pure read-only projection of how `session`'s active goal will steer `run`
/// when reconciled (`Steer::Keep` when there is no active goal decision).
pub(crate) fn peek_steer(
    bots: &crate::bots::Bots,
    runs: &crate::runtime::Runs,
    observations: &crate::observe::Observations,
    session: &crate::chat::Session,
    run: &str,
) -> Steer {
    evaluate(bots, runs, observations, session, run).map_or(Steer::Keep, |(decision, ..)| decision.steer())
}

/// Decides the goal of bot `chat` whose turn `run` just published, and
/// performs the decision: a notice when it is met or stops, a notice and a
/// design question to the operator when it parks. Returns how the decision
/// bends the turn's disposition; a chat without an active goal keeps it.
pub(crate) fn turn_ended(state: &mut crate::State, chat: &str, run: &str) -> Steer {
    let Some(index) = state.chats.iter().position(|session| session.id == chat) else {
        return Steer::Keep;
    };
    let Some((decision, turn, reading)) = evaluate(
        &state.bots,
        &state.runtime.runs,
        &state.observations,
        &state.chats[index],
        run,
    ) else {
        return Steer::Keep;
    };
    let session = &mut state.chats[index];
    let Some(goal) = session.goal.as_deref_mut() else {
        return Steer::Keep;
    };
    goal.settle(&decision, turn, reading);
    let (summary, question) = match &decision {
        Decision::Continue { .. } => (None, None),
        Decision::Done | Decision::Stop { .. } => (Some(goal.summary()), None),
        Decision::Park { reason } => (Some(goal.summary()), Some(goal.question(chat, *reason))),
    };
    if let Some(summary) = summary {
        session.messages.push(crate::chat::Message::notice(summary, None));
        session.revision = session.revision.saturating_add(1);
    }
    // The operator's Decisions DM holds the question: one waiting in the bot's
    // own DM would become its latest task and the context of its next turn.
    if let Some(input) = question
        && let Err(error) = crate::design::ask_operator_for(
            state,
            None,
            input,
            crate::design::UnixSeconds::now(),
            "Decision requested by a parked goal",
        )
    {
        state.runtime.notice = format!("The goal of {chat} parked, but the operator could not be asked: {error}");
    }
    decision.steer()
}

#[cfg(test)]
mod tests;
