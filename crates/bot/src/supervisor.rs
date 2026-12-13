use crate::cron::{CronExpr, Timezone};
use control_effect::machine::{Durability, Machine, Now, Planned, Stamp};
use std::collections::{BTreeMap, VecDeque};
use std::fmt::Debug;

/// Maximum skipped occurrences remembered per bot for operator inspection.
const SKIPPED_HISTORY: usize = 16;

/// Coalesced reasons a sleeping bot keeps before its next turn.
const PENDING: usize = 16;
/// Charged turns remembered for budget accounting, independent of the window,
/// so editing a budget never erases turns it already charged.
const HISTORY: usize = 256;
/// Milliseconds in one UTC day (24 * 60 * 60 * 1000).
pub const DAY_MS: u64 = 86_400_000;
/// Minutes in one UTC day (24 * 60).
pub const MINUTES_PER_DAY: u16 = 1_440;

/// Next UTC wall-clock timestamp (milliseconds since the Unix epoch) strictly
/// after `now_ms` whose UTC minute of day equals `minute_of_day_utc`.
pub fn next_daily_at(now_ms: u64, minute_of_day_utc: u16) -> Option<u64> {
    if minute_of_day_utc >= MINUTES_PER_DAY {
        return None;
    }
    let day_start = (now_ms / DAY_MS) * DAY_MS;
    let candidate = day_start.checked_add(u64::from(minute_of_day_utc) * 60_000)?;
    if candidate <= now_ms {
        candidate.checked_add(DAY_MS)
    } else {
        Some(candidate)
    }
}

macro_rules! id {
    ($name:ident, $inner:ty) => {
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        #[cfg_attr(
            feature = "serde",
            derive(serde::Serialize, serde::Deserialize),
            serde(transparent)
        )]
        pub struct $name(pub $inner);
    };
}
id!(BotId, String);
id!(ChatId, String);
id!(TurnId, u64);
impl Copy for TurnId {}

/// A subscribable source of messages, named by the application: a room, a
/// watch, a service. The supervisor only compares topics.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Topic {
    pub kind: String,
    pub name: String,
}
impl Topic {
    pub fn new(kind: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            name: name.into(),
        }
    }
    /// Cursor key; the length prefix keeps `("a:b", "c")` and `("a", "b:c")` apart.
    fn key(&self) -> String {
        format!("{}:{}:{}", self.kind.len(), self.kind, self.name)
    }
}

/// CronJob concurrency policy (Kubernetes CronJob model; Replace deferred).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum ConcurrencyPolicy {
    /// Skip a new scheduled occurrence if a prior turn is still running (default).
    #[default]
    Forbid,
    /// Queue a single pending trigger while a prior turn is in progress (never
    /// restarts or interrupts the progressing attempt).
    Allow,
}
impl ConcurrencyPolicy {
    pub fn is_forbid(&self) -> bool {
        *self == Self::Forbid
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Forbid => "forbid",
            Self::Allow => "allow",
        }
    }
    pub fn parse(s: &str) -> Result<Self, &'static str> {
        match s.trim().to_ascii_lowercase().as_str() {
            "forbid" => Ok(Self::Forbid),
            "allow" => Ok(Self::Allow),
            _ => Err("Concurrency policy must be 'forbid' or 'allow'."),
        }
    }
}

/// Stable identifier for one scheduled occurrence. Persisted so restarts
/// never submit the same occurrence twice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct OccurrenceId {
    pub definition_revision: u64,
    pub scheduled_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum SkipReason {
    ConcurrencyForbid,
    MissedDeadline,
    CoalescedOlder,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SkippedOccurrence {
    pub scheduled_ms: u64,
    pub skipped_at_ms: u64,
    pub reason: SkipReason,
}

/// What a bot listens to: application topics, an interval timer, a daily UTC wall-clock wake,
/// or a timezone-aware calendar cron schedule.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Source {
    Topic(Topic),
    Timer {
        every_ms: u64,
    },
    DailyAt {
        minute_of_day_utc: u16,
    },
    Cron {
        expr: CronExpr,
        #[cfg_attr(feature = "serde", serde(default))]
        timezone: Timezone,
        #[cfg_attr(feature = "serde", serde(default))]
        concurrency: ConcurrencyPolicy,
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        starting_deadline_seconds: Option<u64>,
    },
}

/// An application message, like a GenServer's `handle_info` input. The
/// supervisor never inspects it; it only asks whether a newer message on the
/// same topic folds into one already pending.
pub trait Info: Clone + Debug + PartialEq {
    /// Folds `newer` into `self` and returns true, or returns false to keep
    /// both as distinct reasons.
    fn merge(&mut self, newer: &Self) -> bool;
    /// Failures may interrupt an idle wait; ordinary telemetry does not.
    fn urgent(&self) -> bool {
        false
    }
    /// Input addressed to this bot releases a wait that selected no topics. A
    /// wait that selected topics keeps it pending for the next turn instead.
    fn direct(&self) -> bool {
        false
    }
    /// Retained input that wakes nobody on its own: it rides with the next
    /// turn another reason starts, or starts one after the definition's
    /// `defer_ms`. Only a wait that selected its topic is released by it.
    fn deferred(&self) -> bool {
        false
    }
}

/// Bounds automatic turns: a minimum gap between turns and a cap per window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Budget {
    pub cooldown_ms: u64,
    pub window_ms: u64,
    pub turns_per_window: u32,
}

/// Like an OTP child spec: a permanent bot keeps waking; a temporary one ends
/// after its first turn completes, a one-shot wake.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum Restart {
    #[default]
    Permanent,
    Temporary,
}

/// Dispatch priority, ordered from background work to immediate work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum Priority {
    Opportunistic,
    #[default]
    Normal,
    Immediate,
}
impl Priority {
    pub fn is_normal(&self) -> bool {
        *self == Self::Normal
    }
}

#[cfg(feature = "serde")]
fn is_zero_u8(value: &u8) -> bool {
    *value == 0
}

/// A bot's identity, the conversation its turns run in, its subscriptions and
/// budget. Configuration, not a grant: authority is checked by the application.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Definition {
    pub bot: BotId,
    pub chat: ChatId,
    pub sources: Vec<Source>,
    pub budget: Budget,
    #[cfg_attr(feature = "serde", serde(default))]
    pub restart: Restart,
    /// How long deferred input may wait for another wake before it starts a
    /// turn itself. `None` keeps it until something else wakes the bot.
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub defer_ms: Option<u64>,
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Priority::is_normal"))]
    pub priority: Priority,
    /// Minimum confidence to surface output; zero always surfaces.
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "is_zero_u8"))]
    pub surface_threshold: u8,
}
impl Definition {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.surface_threshold > 100 {
            return Err("Surface threshold must be between 0 and 100");
        }
        if self.sources.is_empty() {
            return Err("A bot needs at least one event source");
        }
        if self.budget.window_ms == 0 || !(1..=HISTORY as u32).contains(&self.budget.turns_per_window) {
            return Err("A budget needs a positive window and 1–256 turns per window");
        }
        if self
            .sources
            .iter()
            .any(|source| matches!(source, Source::Timer { every_ms: 0 }))
        {
            return Err("Timers need a positive interval");
        }
        if self.sources.iter().any(|source| {
            matches!(
                source,
                Source::DailyAt { minute_of_day_utc } if *minute_of_day_utc >= MINUTES_PER_DAY
            )
        }) {
            return Err("Daily schedules need a UTC minute of day from 0 to 1439");
        }
        if self.sources.iter().any(|source| {
            matches!(
                source,
                Source::Cron {
                    starting_deadline_seconds: Some(0),
                    ..
                }
            )
        }) {
            return Err("Cron starting_deadline_seconds must be positive when set");
        }
        Ok(())
    }
    fn has_timer(&self) -> bool {
        self.sources.iter().any(|source| {
            matches!(
                source,
                Source::Timer { .. } | Source::DailyAt { .. } | Source::Cron { .. }
            )
        })
    }
    fn cron_source(&self) -> Option<(&CronExpr, &Timezone, ConcurrencyPolicy, Option<u64>)> {
        self.sources.iter().find_map(|source| match source {
            Source::Cron {
                expr,
                timezone,
                concurrency,
                starting_deadline_seconds,
            } => Some((expr, timezone, *concurrency, *starting_deadline_seconds)),
            _ => None,
        })
    }
    fn schedule_key(&self) -> ScheduleKey {
        let every = self
            .sources
            .iter()
            .filter_map(|source| match source {
                Source::Timer { every_ms } => Some(*every_ms),
                Source::Topic(_) | Source::DailyAt { .. } | Source::Cron { .. } => None,
            })
            .min();
        let mut daily: Vec<u16> = self
            .sources
            .iter()
            .filter_map(|source| match source {
                Source::DailyAt { minute_of_day_utc } => Some(*minute_of_day_utc),
                Source::Topic(_) | Source::Timer { .. } | Source::Cron { .. } => None,
            })
            .collect();
        daily.sort_unstable();
        daily.dedup();
        let crons: Vec<_> = self
            .sources
            .iter()
            .filter_map(|source| match source {
                Source::Cron {
                    expr,
                    timezone,
                    concurrency,
                    starting_deadline_seconds,
                } => Some(CronScheduleKey {
                    expr: expr.as_str().to_owned(),
                    timezone: timezone.name(),
                    concurrency: *concurrency,
                    starting_deadline_seconds: *starting_deadline_seconds,
                }),
                _ => None,
            })
            .collect();
        ScheduleKey { every, daily, crons }
    }
    fn next_timer(&self, now: u64) -> Option<u64> {
        self.sources
            .iter()
            .filter_map(|source| match source {
                Source::Timer { every_ms } => now.checked_add(*every_ms),
                Source::DailyAt { minute_of_day_utc } => next_daily_at(now, *minute_of_day_utc),
                Source::Cron { expr, timezone, .. } => expr.next_after(timezone, now),
                Source::Topic(_) => None,
            })
            .min()
    }
    /// Preview the next `count` scheduled UTC timestamps strictly after `now`.
    pub fn next_runs(&self, now: u64, count: usize) -> Vec<u64> {
        self.preview(now, count, None)
    }
    fn preview(&self, now: u64, count: usize, mut first: Option<u64>) -> Vec<u64> {
        if let Some((expr, tz, _, _)) = self.cron_source() {
            return expr.next_runs(tz, now, count);
        }
        let mut out = Vec::with_capacity(count);
        let mut cursor = now;
        for _ in 0..count {
            let Some(next) = first.take().or_else(|| self.next_timer(cursor)) else {
                break;
            };
            out.push(next);
            cursor = next;
        }
        out
    }
    fn subscribes(&self, topic: &Topic) -> bool {
        self.sources
            .iter()
            .any(|source| matches!(source, Source::Topic(t) if t == topic))
    }
}

/// Admitted inputs. Commands come only from authorized routes; a message saying
/// "stop" is data. Cursors are per topic and increase; replays at or below a
/// bot's cursor are ignored. Every `RequestTurn` is answered by `TurnCompleted`
/// with its turn ID, including when the turn could not run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event<I> {
    Define(Definition),
    Pause(BotId),
    Resume(BotId),
    /// Explicitly request one more callback after a temporary bot's current turn.
    Rearm(BotId),
    /// Runnable work remains after a successfully published handoff. Coalesces
    /// with pending callbacks and obeys the existing budget; never rearms a
    /// temporary bot or resurrects a stopped one.
    Continue(BotId),
    /// Narrow an idle bot's wake conditions without changing its subscriptions.
    /// The host validates the deadline and topic authority before admission.
    Wait {
        bot: BotId,
        topics: Vec<Topic>,
        until: Option<u64>,
    },
    /// Processing is distinct from ingestion. Clear only reasons whose exact
    /// source watermark was committed with the agent's workspace.
    Processed {
        bot: BotId,
        topic: Topic,
        through: u64,
    },
    /// Host-selected origin of a new subscription. Earlier retained events
    /// were never subscribed to; this is not a processing acknowledgement.
    StartAt {
        bot: BotId,
        topic: Topic,
        after: u64,
    },
    Stop(BotId),
    /// A message on `topic`. `from` names the chat that caused it, so a bot is
    /// not woken by its own posts.
    Info {
        topic: Topic,
        cursor: u64,
        from: Option<ChatId>,
        info: I,
    },
    TurnCompleted {
        bot: BotId,
        turn: TurnId,
    },
    Tick,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Reason<I> {
    Info {
        topic: Topic,
        through: u64,
        info: I,
    },
    /// A wait deadline expired without a scheduled occurrence.
    Timer,
    Scheduled(OccurrenceId),
    Continue,
    /// More distinct messages arrived than a turn carries. Dropped messages are
    /// acknowledged, not replayed: the bot resynchronises from these topics.
    Overflow {
        dropped: u64,
        topics: Vec<Topic>,
    },
}

impl<I> Reason<I> {
    pub fn is_timer(&self) -> bool {
        matches!(self, Self::Timer | Self::Scheduled(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect<I> {
    /// Queue one turn in the bot's conversation. The turn ID is the idempotency
    /// key: recovery re-queues only an outstanding turn, never a new one.
    RequestTurn {
        bot: BotId,
        chat: ChatId,
        turn: TurnId,
        reasons: Vec<Reason<I>>,
    },
    /// The budget is spent; reasons stay pending until `until`.
    BudgetExhausted { bot: BotId, until: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ready,
    WaitingTurn,
    Paused,
    Stopping,
}

#[derive(Clone, Debug)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(bound(serialize = "I: serde::Serialize", deserialize = "I: serde::Deserialize<'de>"))
)]
struct Bot<I> {
    definition: Definition,
    generation: u64,
    pending: Vec<Reason<I>>,
    turn: Option<(TurnId, ChatId)>,
    last_turn: Option<u64>,
    turns: VecDeque<u64>,
    timer_due: Option<u64>,
    cursors: BTreeMap<String, u64>,
    #[cfg_attr(feature = "serde", serde(default))]
    processed: BTreeMap<String, u64>,
    #[cfg_attr(feature = "serde", serde(default))]
    dropped: u64,
    #[cfg_attr(feature = "serde", serde(default))]
    overflowed: Vec<Topic>,
    exhausted: bool,
    paused: bool,
    stopping: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    rearm: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    held: Vec<Topic>,
    #[cfg_attr(feature = "serde", serde(default))]
    wait: Option<Wait>,
    /// Consecutive turns woken by nothing but a timer, up to three. The host
    /// reads it to back off a recheck that keeps finding no event.
    #[cfg_attr(feature = "serde", serde(default))]
    idle: u8,
    /// When the oldest pending deferred reason was admitted.
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    deferred_since: Option<u64>,
    /// A wait that selected deferred input was released by it: it wakes now.
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "std::ops::Not::not"))]
    selected: bool,
    /// Monotonic revision of this bot's schedule definition (captured in OccurrenceId).
    #[cfg_attr(feature = "serde", serde(default))]
    definition_revision: u64,
    /// Last cron occurrence admitted so restarts never fire the same occurrence twice.
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    last_occurrence: Option<OccurrenceId>,
    /// Bounded recent skipped cron occurrences with reasons.
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "VecDeque::is_empty"))]
    skipped: VecDeque<SkippedOccurrence>,
    /// Optional deadline `(scheduled_ms, deadline_ms)` for a queued cron occurrence
    /// waiting behind an active turn under `ConcurrencyPolicy::Allow`, rechecked at dispatch.
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pending_cron_deadline: Option<(u64, u64)>,
}
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
struct Wait {
    topics: Vec<Topic>,
    until: Option<u64>,
}
impl Wait {
    fn releases<I: Info>(&self, topic: &Topic, info: &I) -> bool {
        info.urgent() || self.topics.contains(topic) || (info.direct() && self.topics.is_empty())
    }
}
impl<I: Info> Bot<I> {
    /// Admits a reason. Replays at or below the topic cursor are ignored. When
    /// the pending set is full a new distinct reason is counted as dropped and
    /// its topic is reported for resynchronisation in the next turn.
    fn accept(&mut self, cursor: Option<(String, u64)>, reason: Reason<I>) {
        if let Some((key, cursor)) = &cursor
            && (self.cursors.get(key).is_some_and(|seen| cursor <= seen)
                || self.processed.get(key).is_some_and(|seen| cursor <= seen))
        {
            return;
        }
        if !self.merge(&reason) {
            if self.pending.len() == PENDING {
                self.dropped = self.dropped.saturating_add(1);
                if let Reason::Info { topic, .. } = &reason
                    && !self.overflowed.contains(topic)
                {
                    self.overflowed.push(topic.clone());
                }
            } else {
                self.pending.push(reason);
            }
        }
        if let Some((key, cursor)) = cursor {
            self.cursors.insert(key, cursor);
        }
    }
    fn merge(&mut self, reason: &Reason<I>) -> bool {
        match reason {
            Reason::Info { topic, through, info } => self.pending.iter_mut().any(|pending| match pending {
                Reason::Info {
                    topic: t,
                    through: existing,
                    info: held,
                } if t == topic => {
                    let merged = held.merge(info);
                    if merged {
                        *existing = (*existing).max(*through);
                    }
                    merged
                }
                _ => false,
            }),
            Reason::Timer => self.pending.iter().any(Reason::is_timer),
            Reason::Scheduled(occ) => {
                // A due schedule supersedes a simultaneous wait timeout or older pending tick.
                if let Some(timer) = self.pending.iter_mut().find(|r| r.is_timer()) {
                    *timer = Reason::Scheduled(*occ);
                    return true;
                }
                false
            }
            Reason::Continue => self.pending.contains(&Reason::Continue),
            Reason::Overflow { .. } => false,
        }
    }
    /// Whether a message came from this bot, through its current chat or the
    /// chat its outstanding turn runs in.
    fn own(&self, from: Option<&ChatId>) -> bool {
        from.is_some_and(|from| {
            *from == self.definition.chat || self.turn.as_ref().is_some_and(|(_, chat)| chat == from)
        })
    }
    fn recent(&self, now: u64) -> impl Iterator<Item = u64> + '_ {
        let window = self.definition.budget.window_ms;
        self.turns
            .iter()
            .copied()
            .filter(move |at| now.saturating_sub(*at) < window)
    }
    /// When pending reasons could next become a turn, if blocked only by time.
    /// `None` also covers deadlines beyond the representable range.
    fn ready_at(&self, now: u64) -> Option<u64> {
        if self.pending.is_empty()
            || self.turn.is_some()
            || self.paused
            || self.stopping
            || self.wait.is_some()
            || self.definition.validate().is_err()
        {
            return None;
        }
        let budget = self.definition.budget;
        let cooled = match self.last_turn {
            Some(at) => at.checked_add(budget.cooldown_ms)?,
            None => 0,
        };
        let reopened = if self.recent(now).count() >= budget.turns_per_window as usize {
            self.recent(now).next()?.checked_add(budget.window_ms)?
        } else {
            0
        };
        let due = if self.waking() { 0 } else { self.deferred_due()? };
        Some(cooled.max(reopened).max(due))
    }
    /// Whether a pending reason may start a turn now rather than ride along.
    fn waking(&self) -> bool {
        self.selected
            || self
                .pending
                .iter()
                .any(|reason| !matches!(reason, Reason::Info { info, .. } if info.deferred()))
    }
    /// When pending deferred input starts a turn by itself, if ever.
    fn deferred_due(&self) -> Option<u64> {
        self.deferred_since?.checked_add(self.definition.defer_ms?)
    }
    /// Keeps the deferral clock on the oldest deferred reason still pending.
    fn note_deferred(&mut self, now: u64) {
        let deferred = self
            .pending
            .iter()
            .any(|reason| matches!(reason, Reason::Info { info, .. } if info.deferred()));
        self.deferred_since = if deferred {
            Some(self.deferred_since.unwrap_or(now))
        } else {
            None
        };
        self.selected &= deferred;
    }
}

/// Persistable supervisor for every bot on a node: a mailbox per bot with
/// cursors, coalescing, budgets and turn identity, generic over the
/// application's messages. Deterministic for a given sequence of events and
/// times; per-bot transitions are serialized.
#[derive(Clone, Debug)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(bound(serialize = "I: serde::Serialize", deserialize = "I: serde::Deserialize<'de>"))
)]
pub struct Supervisor<I> {
    bots: BTreeMap<BotId, Bot<I>>,
    generation: u64,
    revision: u64,
    next_turn: u64,
}
impl<I> Default for Supervisor<I> {
    fn default() -> Self {
        Self {
            bots: BTreeMap::new(),
            generation: 0,
            revision: 0,
            next_turn: 0,
        }
    }
}
impl<I: Info> Supervisor<I> {
    /// Whether a defined bot's output meets its configured confidence threshold.
    pub fn should_surface(&self, id: &BotId, confidence: u8) -> bool {
        self.bots
            .get(id)
            .is_some_and(|bot| confidence >= bot.definition.surface_threshold)
    }
    /// Select the newest outstanding opportunistic turn for immediate work.
    /// Turn IDs break ties between turns started at the same logical time.
    pub fn preemptible_turn(&self, incoming: Priority) -> Option<(&BotId, &TurnId)> {
        if incoming != Priority::Immediate {
            return None;
        }
        self.bots
            .iter()
            .filter(|(_, bot)| bot.definition.priority == Priority::Opportunistic)
            .filter_map(|(id, bot)| bot.turn.as_ref().map(|(turn, _)| (id, turn)))
            .max_by_key(|(_, turn)| *turn)
    }
    /// Evidence referenced by a pending or outstanding callback must remain readable.
    pub fn retains(&self, topic: &Topic) -> bool {
        self.bots.values().any(|bot| {
            bot.held.contains(topic)
                || bot.overflowed.contains(topic)
                || bot.pending.iter().any(|reason| match reason {
                    Reason::Info { topic: pending, .. } => pending == topic,
                    Reason::Overflow { topics, .. } => topics.contains(topic),
                    Reason::Timer | Reason::Scheduled(_) | Reason::Continue => false,
                })
        })
    }
    pub fn definitions(&self) -> impl Iterator<Item = &Definition> {
        self.bots.values().map(|bot| &bot.definition)
    }
    pub fn status(&self, bot: &BotId) -> Option<Status> {
        self.bots.get(bot).map(|bot| match bot {
            Bot { stopping: true, .. } => Status::Stopping,
            Bot { turn: Some(_), .. } => Status::WaitingTurn,
            Bot { paused: true, .. } => Status::Paused,
            _ => Status::Ready,
        })
    }
    /// Pause intent is independent of an outstanding turn. Status retains that
    /// turn until its result arrives; a pause prevents starting retained work.
    pub fn paused(&self, bot: &BotId) -> bool {
        self.bots.get(bot).is_some_and(|bot| bot.paused)
    }
    /// Pending coalesced reasons waiting for this bot's next turn.
    pub fn pending_count(&self, bot: &BotId) -> usize {
        self.bots.get(bot).map_or(0, |bot| bot.pending.len())
    }
    /// Charged turns recorded within this bot's current budget window.
    pub fn turns_in_window(&self, bot: &BotId, now: Now) -> u32 {
        self.bots.get(bot).map_or(0, |bot| bot.recent(now.0).count() as u32)
    }
    /// Whether this bot has currently exhausted its turn budget.
    pub fn budget_exhausted(&self, bot: &BotId) -> bool {
        self.bots.get(bot).is_some_and(|bot| bot.exhausted)
    }
    /// When this bot's recurring timer is next due, regardless of a wait.
    pub fn timer_deadline(&self, bot: &BotId) -> Option<u64> {
        self.bots.get(bot).and_then(|bot| bot.timer_due)
    }
    /// Preview the next `count` scheduled UTC fire timestamps for `bot`.
    pub fn next_runs(&self, bot: &BotId, now: Now, count: usize) -> Vec<u64> {
        let Some(bot) = self.bots.get(bot) else {
            return Vec::new();
        };
        // Reading an armed interval must not restart it at the time of the query.
        let first = bot.timer_due.filter(|&due| due > now.0);
        bot.definition.preview(now.0, count, first)
    }
    /// Monotonic schedule definition revision for `bot`.
    pub fn definition_revision(&self, bot: &BotId) -> Option<u64> {
        self.bots.get(bot).map(|bot| bot.definition_revision)
    }
    /// Last cron occurrence admitted for `bot`.
    pub fn last_occurrence(&self, bot: &BotId) -> Option<OccurrenceId> {
        self.bots.get(bot).and_then(|bot| bot.last_occurrence)
    }
    /// Recent skipped cron occurrences for `bot` (bounded to the last 16).
    pub fn skipped_occurrences(&self, bot: &BotId) -> Vec<SkippedOccurrence> {
        self.bots
            .get(bot)
            .map_or_else(Vec::new, |bot| bot.skipped.iter().copied().collect())
    }
    /// Topics this bot's active wait is narrowed to (`None` when not waiting;
    /// `Some(&[])` for an open wait).
    pub fn waiting_topics(&self, bot: &BotId) -> Option<&[Topic]> {
        self.bots
            .get(bot)
            .and_then(|bot| bot.wait.as_ref())
            .map(|wait| wait.topics.as_slice())
    }
    /// Whether a planned or recovered turn may still be queued: it must be the
    /// bot's outstanding turn and the bot must not be stopping.
    pub fn eligible(&self, bot: &BotId, turn: &TurnId) -> bool {
        self.bots
            .get(bot)
            .is_some_and(|b| !b.stopping && b.turn.as_ref().is_some_and(|(id, _)| id == turn))
    }
    /// Dispatch rechecks pause separately from an already requested/running turn.
    /// Pausing retains the request; resuming does not allocate another turn.
    pub fn may_start(&self, bot: &BotId, turn: &TurnId) -> bool {
        self.eligible(bot, turn) && self.bots.get(bot).is_some_and(|b| !b.paused)
    }
    /// Whether retained source evidence is newer than both admission and
    /// published processing. The application can skip reoffering old records.
    pub fn unseen(&self, bot: &BotId, topic: &Topic, through: u64) -> bool {
        self.bots.get(bot).is_some_and(|b| {
            !b.stopping
                && b.cursors.get(&topic.key()).is_none_or(|seen| through > *seen)
                && b.processed.get(&topic.key()).is_none_or(|seen| through > *seen)
        })
    }
    /// The published processing watermark of a bot's topic (0 when none).
    /// Consecutive turns of `bot` woken by nothing but a timer (at most three).
    pub fn idle(&self, bot: &BotId) -> u8 {
        self.bots.get(bot).map_or(0, |bot| bot.idle)
    }
    pub fn processed(&self, bot: &BotId, topic: &Topic) -> u64 {
        self.bots
            .get(bot)
            .and_then(|b| b.processed.get(&topic.key()).copied())
            .unwrap_or(0)
    }
    /// Turns requested but not yet completed, for reconciliation after restart.
    pub fn outstanding(&self) -> impl Iterator<Item = (&BotId, &ChatId, &TurnId)> {
        self.bots
            .iter()
            .filter_map(|(id, bot)| bot.turn.as_ref().map(|(turn, chat)| (id, chat, turn)))
    }
    /// The earliest time a `Tick` could produce an effect; drivers wait until
    /// then or the next event instead of polling.
    pub fn next_deadline(&self, now: Now) -> Option<Now> {
        self.bots
            .values()
            .flat_map(|bot| {
                [
                    bot.timer_due.filter(|_| !bot.paused && bot.wait.is_none()),
                    bot.wait.as_ref().filter(|_| !bot.paused).and_then(|wait| wait.until),
                    bot.wait
                        .as_ref()
                        .filter(|wait| !bot.paused && wait.topics.is_empty())
                        .and_then(|_| bot.deferred_due()),
                    bot.ready_at(now.0),
                ]
            })
            .flatten()
            .min()
            .map(Now)
    }
    fn define(&mut self, definition: Definition, now: u64) {
        if definition.validate().is_err() {
            return;
        }
        self.generation += 1;
        let generation = self.generation;
        let schedule = definition.schedule_key();
        match self.bots.get_mut(&definition.bot) {
            Some(bot) if !bot.stopping => {
                if bot.definition.schedule_key() != schedule {
                    bot.timer_due = definition.next_timer(now);
                    bot.definition_revision = bot.definition_revision.saturating_add(1).max(1);
                }
                if bot.definition.restart == Restart::Temporary && definition.restart == Restart::Permanent {
                    bot.rearm = false;
                    bot.exhausted = false;
                }
                bot.definition = definition;
                bot.generation = generation;
            }
            Some(_) => {}
            None => {
                let bot = Bot {
                    timer_due: definition.next_timer(now),
                    definition,
                    generation,
                    pending: Vec::new(),
                    turn: None,
                    last_turn: None,
                    turns: VecDeque::new(),
                    cursors: BTreeMap::new(),
                    processed: BTreeMap::new(),
                    dropped: 0,
                    overflowed: Vec::new(),
                    exhausted: false,
                    paused: false,
                    stopping: false,
                    rearm: false,
                    held: Vec::new(),
                    wait: None,
                    idle: 0,
                    deferred_since: None,
                    selected: false,
                    definition_revision: 1,
                    last_occurrence: None,
                    skipped: VecDeque::new(),
                    pending_cron_deadline: None,
                };
                self.bots.insert(bot.definition.bot.clone(), bot);
            }
        }
    }
    fn deliver(&mut self, event: Event<I>, now: u64) {
        match event {
            Event::Define(definition) => self.define(definition, now),
            Event::StartAt { bot, topic, after } => {
                if let Some(bot) = self.bots.get_mut(&bot) {
                    let cursor = bot.cursors.entry(topic.key()).or_default();
                    *cursor = (*cursor).max(after);
                }
            }
            Event::Pause(bot) => {
                if let Some(bot) = self.bots.get_mut(&bot) {
                    bot.paused = true;
                }
            }
            Event::Resume(bot) => {
                if let Some(bot) = self.bots.get_mut(&bot) {
                    bot.paused = false;
                    bot.wait = None;
                }
            }
            Event::Rearm(id) => {
                if let Some(bot) = self.bots.get_mut(&id)
                    && bot.definition.restart == Restart::Temporary
                    && bot.turn.is_some()
                    && !bot.stopping
                    && !bot.paused
                {
                    bot.rearm = true;
                }
            }
            Event::Continue(id) => {
                if let Some(bot) = self.bots.get_mut(&id)
                    && bot.definition.restart == Restart::Permanent
                    && !bot.stopping
                {
                    bot.wait = None;
                    bot.accept(None, Reason::Continue);
                }
            }
            Event::Wait { bot: id, topics, until } => {
                if let Some(bot) = self.bots.get_mut(&id)
                    && !bot.stopping
                    && until.is_none_or(|until| until > now)
                    && topics.len() <= 16
                    && topics.iter().all(|topic| bot.definition.subscribes(topic))
                {
                    // An explicit dependency wait supersedes idle check-ins,
                    // including timers accumulated during the active turn.
                    bot.pending
                        .retain(|reason| !matches!(reason, Reason::Continue) && !reason.is_timer());
                    // Evidence admitted before the wait releases it at once,
                    // so registering a wait late never loses its wake.
                    let wait = Wait { topics, until };
                    let released = bot
                        .pending
                        .iter()
                        .filter_map(|reason| match reason {
                            Reason::Info { topic, info, .. } if wait.releases(topic, info) => Some(info.deferred()),
                            _ => None,
                        })
                        .collect::<Vec<_>>();
                    // Deferred input the wait selected wakes like any other.
                    bot.selected |= released.contains(&true);
                    bot.wait = released.is_empty().then_some(wait);
                }
            }
            Event::Processed {
                bot: id,
                topic,
                through,
            } => {
                if let Some(bot) = self.bots.get_mut(&id) {
                    let cursor = bot.processed.entry(topic.key()).or_default();
                    *cursor = (*cursor).max(through);
                    bot.pending.retain(|reason| {
                        !matches!(reason, Reason::Info { topic: t, through: pending, .. }
                            if t == &topic && *pending <= through)
                    });
                    bot.note_deferred(now);
                    // A later ingestion watermark keeps its gap visible.
                    if bot.cursors.get(&topic.key()).is_some_and(|seen| *seen <= through) {
                        bot.overflowed.retain(|t| t != &topic);
                        if bot.overflowed.is_empty() {
                            bot.dropped = 0;
                        }
                    }
                }
            }
            Event::Stop(id) => {
                if let Some(bot) = self.bots.get_mut(&id) {
                    bot.stopping = true;
                    bot.pending.clear();
                    bot.dropped = 0;
                    bot.overflowed.clear();
                    bot.timer_due = None;
                    bot.wait = None;
                    bot.deferred_since = None;
                    if bot.turn.is_none() {
                        self.bots.remove(&id);
                    }
                }
            }
            Event::Info {
                topic,
                cursor,
                from,
                info,
            } => {
                let key = topic.key();
                for bot in self.bots.values_mut().filter(|bot| !bot.stopping) {
                    if bot.definition.subscribes(&topic) && !bot.own(from.as_ref()) {
                        if bot.cursors.get(&key).is_none_or(|seen| cursor > *seen)
                            && bot.processed.get(&key).is_none_or(|seen| cursor > *seen)
                            && bot.wait.as_ref().is_some_and(|wait| wait.releases(&topic, &info))
                        {
                            bot.wait = None;
                            bot.selected |= info.deferred();
                        }
                        bot.accept(
                            Some((key.clone(), cursor)),
                            Reason::Info {
                                topic: topic.clone(),
                                through: cursor,
                                info: info.clone(),
                            },
                        );
                        bot.note_deferred(now);
                    }
                }
            }
            Event::TurnCompleted { bot: id, turn } => {
                if let Some(bot) = self.bots.get_mut(&id)
                    && bot.turn.as_ref().is_some_and(|(id, _)| *id == turn)
                {
                    bot.turn = None;
                    bot.held.clear();
                    if bot.stopping || (bot.definition.restart == Restart::Temporary && !bot.rearm && !bot.paused) {
                        self.bots.remove(&id);
                    } else if bot.rearm || (bot.paused && bot.definition.restart == Restart::Temporary) {
                        bot.rearm = false;
                        bot.turns.clear();
                        bot.last_turn = None;
                        bot.exhausted = false;
                    }
                }
            }
            Event::Tick => {}
        }
        for bot in self.bots.values_mut().filter(|bot| !bot.stopping && !bot.paused) {
            if bot
                .wait
                .as_ref()
                .is_some_and(|wait| wait.until.is_some_and(|until| until <= now))
            {
                bot.wait = None;
                bot.accept(None, Reason::Timer);
            }
            // Deferred input that waited its bound releases an open wait;
            // a wait that selected topics keeps it for the next turn.
            if bot.wait.as_ref().is_some_and(|wait| wait.topics.is_empty())
                && bot.deferred_due().is_some_and(|due| due <= now)
            {
                bot.wait = None;
            }
            if bot.definition.has_timer()
                && let Some(due) = bot.timer_due
                && due <= now
            {
                if let Some((expr, tz, concurrency, deadline_secs)) = bot
                    .definition
                    .cron_source()
                    .map(|(e, t, c, d)| (e.clone(), t.clone(), c, d))
                {
                    let (latest_opt, had_older_skipped) = expr.latest_due_in(&tz, due, now);
                    if had_older_skipped {
                        record_skip(&mut bot.skipped, due, now, SkipReason::CoalescedOlder);
                    }
                    if let Some(latest_due) = latest_opt {
                        let occ = OccurrenceId {
                            definition_revision: bot.definition_revision.max(1),
                            scheduled_ms: latest_due,
                        };
                        let deadline_ms =
                            deadline_secs.map(|secs| latest_due.saturating_add(secs.saturating_mul(1_000)));
                        let missed_deadline = deadline_ms.is_some_and(|dl| now > dl);
                        if missed_deadline {
                            record_skip(&mut bot.skipped, latest_due, now, SkipReason::MissedDeadline);
                        } else if bot.last_occurrence == Some(occ) {
                            // Restart idempotency: this exact (revision, scheduled_ms) already fired.
                        } else if concurrency == ConcurrencyPolicy::Forbid && bot.turn.is_some() {
                            record_skip(&mut bot.skipped, latest_due, now, SkipReason::ConcurrencyForbid);
                        } else if bot.wait.is_none() {
                            bot.last_occurrence = Some(occ);
                            bot.pending_cron_deadline = deadline_ms.map(|dl| (latest_due, dl));
                            bot.accept(None, Reason::Scheduled(occ));
                        }
                    }
                    bot.timer_due = bot.definition.next_timer(now);
                } else {
                    if bot.wait.is_none() {
                        let occ = OccurrenceId {
                            definition_revision: bot.definition_revision.max(1),
                            scheduled_ms: due,
                        };
                        bot.accept(None, Reason::Scheduled(occ));
                    }
                    bot.timer_due = bot.definition.next_timer(now);
                }
            }
        }
    }
    fn drain(&mut self, now: u64) -> Vec<Planned<BotId, Effect<I>>> {
        let mut planned = Vec::new();
        // Three-tier scan avoids heap allocation/sorting per tick while preserving BotId order within each priority.
        for tier in [Priority::Immediate, Priority::Normal, Priority::Opportunistic] {
            for (id, bot) in self.bots.iter_mut().filter(|(_, bot)| bot.definition.priority == tier) {
                // Drop any queued cron occurrence whose starting_deadline_seconds expired
                // while waiting behind an active turn or cooldown.
                if let Some((scheduled_ms, deadline_ms)) = bot.pending_cron_deadline
                    && now > deadline_ms
                    && bot.turn.is_none()
                {
                    bot.pending_cron_deadline = None;
                    let before_len = bot.pending.len();
                    bot.pending.retain(|r| !r.is_timer());
                    if bot.pending.len() < before_len {
                        record_skip(&mut bot.skipped, scheduled_ms, now, SkipReason::MissedDeadline);
                    }
                }
                let Some(ready) = bot.ready_at(now) else {
                    if bot.waking()
                        && bot.turn.is_none()
                        && bot.wait.is_none()
                        && !bot.paused
                        && !bot.stopping
                        && !bot.exhausted
                    {
                        bot.exhausted = true;
                        self.revision += 1;
                        planned.push(Planned {
                            stamp: Stamp {
                                resource: id.clone(),
                                generation: bot.generation,
                                revision: self.revision,
                            },
                            durability: Durability::None,
                            effect: Effect::BudgetExhausted {
                                bot: id.clone(),
                                until: u64::MAX,
                            },
                        });
                    }
                    continue;
                };
                while bot.turns.len() > HISTORY {
                    bot.turns.pop_front();
                }
                let effect = if ready <= now {
                    self.next_turn += 1;
                    let turn = TurnId(self.next_turn);
                    bot.turn = Some((turn, bot.definition.chat.clone()));
                    bot.last_turn = Some(now);
                    bot.turns.push_back(now);
                    bot.exhausted = false;
                    let mut reasons = std::mem::take(&mut bot.pending);
                    bot.pending_cron_deadline = None;
                    bot.idle = if reasons.iter().all(Reason::is_timer) {
                        bot.idle.saturating_add(1).min(3)
                    } else {
                        0
                    };
                    bot.deferred_since = None;
                    bot.selected = false;
                    if bot.dropped > 0 {
                        reasons.push(Reason::Overflow {
                            dropped: std::mem::take(&mut bot.dropped),
                            topics: std::mem::take(&mut bot.overflowed),
                        });
                    }
                    bot.held = reasons
                        .iter()
                        .flat_map(|reason| match reason {
                            Reason::Info { topic, .. } => std::slice::from_ref(topic),
                            Reason::Overflow { topics, .. } => topics.as_slice(),
                            Reason::Timer | Reason::Scheduled(_) | Reason::Continue => &[],
                        })
                        .cloned()
                        .collect();
                    Effect::RequestTurn {
                        bot: id.clone(),
                        chat: bot.definition.chat.clone(),
                        turn,
                        reasons,
                    }
                } else if bot.recent(now).count() >= bot.definition.budget.turns_per_window as usize
                    && !bot.exhausted
                    && (bot.waking() || bot.deferred_due().is_some_and(|due| due <= now))
                {
                    bot.exhausted = true;
                    Effect::BudgetExhausted {
                        bot: id.clone(),
                        until: ready,
                    }
                } else {
                    continue;
                };
                self.revision += 1;
                let durability = if matches!(effect, Effect::RequestTurn { .. }) {
                    Durability::Intent
                } else {
                    Durability::None
                };
                planned.push(Planned {
                    stamp: Stamp {
                        resource: id.clone(),
                        generation: bot.generation,
                        revision: self.revision,
                    },
                    durability,
                    effect,
                });
            }
        }
        planned
    }
}
impl<I: Info> Machine for Supervisor<I> {
    type Resource = BotId;
    type Event = Event<I>;
    type Effect = Effect<I>;
    fn step(&mut self, event: Event<I>, now: Now) -> Vec<Planned<BotId, Effect<I>>> {
        self.deliver(event, now.0);
        self.drain(now.0)
    }
}

#[derive(PartialEq, Eq)]
struct CronScheduleKey {
    expr: String,
    timezone: String,
    concurrency: ConcurrencyPolicy,
    starting_deadline_seconds: Option<u64>,
}

#[derive(PartialEq, Eq)]
struct ScheduleKey {
    every: Option<u64>,
    daily: Vec<u16>,
    crons: Vec<CronScheduleKey>,
}

fn record_skip(skipped: &mut VecDeque<SkippedOccurrence>, scheduled_ms: u64, skipped_at_ms: u64, reason: SkipReason) {
    if skipped.len() >= SKIPPED_HISTORY {
        skipped.pop_front();
    }
    skipped.push_back(SkippedOccurrence {
        scheduled_ms,
        skipped_at_ms,
        reason,
    });
}

#[cfg(test)]
mod tests;
