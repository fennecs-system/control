//! An operator's standing task in a dedicated DM. Timing, budgets and
//! dispatch stay with the existing bot supervisor and its durable outbox.
use super::tz;
use super::{
    Event, MAX_INTERVAL_MINUTES, Now, Priority, Source, bot, define, now_ms, record, set_priority_at,
    set_surface_threshold_at, status,
};
use crate::State;
use crate::application::effects::Effects;
use crate::application::runs::Tx;
use crate::identity::{self, Action, Actor};
use control_bot::{ConcurrencyPolicy, CronExpr, MINUTES_PER_DAY, Timezone};
use control_effect::machine::Machine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::sync::Arc;

pub(crate) const CREATE: &str = "control_chat_schedule";
pub(crate) const MANAGE: &str = "control_chat_schedule_manage";
pub(super) const SOURCE: &str = "scheduled";

const TEXT_CHARS: usize = 4_000;
const KEY_CHARS: usize = 128;
const GENES: usize = 32;
const MIN_UTC_OFFSET_MINUTES: i16 = -720;
const MAX_UTC_OFFSET_MINUTES: i16 = 840;
pub(crate) const MAX_STARTING_DEADLINE_SECONDS: u64 = 86_400;
const PREVIEW_RUNS: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ActiveWindow {
    pub(crate) start_minute: u16,
    pub(crate) end_minute: u16,
    pub(crate) utc_offset_minutes: i16,
}

impl ActiveWindow {
    pub(crate) fn parse(
        start: Option<&str>,
        end: Option<&str>,
        utc_offset_minutes: i16,
    ) -> Result<Option<Self>, &'static str> {
        match (start, end) {
            (None, None) => Ok(None),
            (Some(_), None) | (None, Some(_)) => Err("Specify both window_start and window_end (HH:MM)."),
            (Some(s), Some(e)) => {
                let (sh, sm) = parse_hhmm(s, "window_start must be a 24-hour HH:MM time (00:00 to 23:59).")?;
                let (eh, em) = parse_hhmm(e, "window_end must be a 24-hour HH:MM time (00:00 to 23:59).")?;
                let start_minute = u16::from(sh) * 60 + u16::from(sm);
                let end_minute = u16::from(eh) * 60 + u16::from(em);
                if start_minute == end_minute {
                    return Err("window_start and window_end must differ.");
                }
                if !(MIN_UTC_OFFSET_MINUTES..=MAX_UTC_OFFSET_MINUTES).contains(&utc_offset_minutes) {
                    return Err("utc_offset_minutes must be an integer from -720 to 840.");
                }
                Ok(Some(Self {
                    start_minute,
                    end_minute,
                    utc_offset_minutes,
                }))
            }
        }
    }

    pub(crate) fn contains(self, now_ms: u64) -> bool {
        let unix_minutes = (now_ms / 60_000) as i64;
        let local_minute =
            (unix_minutes + i64::from(self.utc_offset_minutes)).rem_euclid(i64::from(MINUTES_PER_DAY)) as u16;
        if self.start_minute < self.end_minute {
            local_minute >= self.start_minute && local_minute < self.end_minute
        } else {
            // Overnight window (e.g. 22:00–06:00).
            local_minute >= self.start_minute || local_minute < self.end_minute
        }
    }

    pub(crate) fn start_text(self) -> String {
        format!("{:02}:{:02}", self.start_minute / 60, self.start_minute % 60)
    }

    pub(crate) fn end_text(self) -> String {
        format!("{:02}:{:02}", self.end_minute / 60, self.end_minute % 60)
    }

    pub(crate) fn describe(self) -> String {
        format!(
            "{}–{} ({})",
            self.start_text(),
            self.end_text(),
            format_utc_offset(self.utc_offset_minutes)
        )
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ScheduleSpec<'a> {
    pub(crate) every_minutes: Option<u64>,
    pub(crate) daily_at: Option<&'a str>,
    pub(crate) cron: Option<&'a str>,
    pub(crate) timezone: Option<&'a str>,
    pub(crate) utc_offset_minutes: Option<i16>,
    pub(crate) concurrency_policy: Option<ConcurrencyPolicy>,
    pub(crate) starting_deadline_seconds: Option<u64>,
    pub(crate) window_start: Option<&'a str>,
    pub(crate) window_end: Option<&'a str>,
}

pub(crate) fn parse_schedule_spec(
    spec: ScheduleSpec<'_>,
    default_utc_offset_minutes: i16,
) -> Result<(Schedule, Option<ActiveWindow>, bool), &'static str> {
    let has_window = spec.window_start.is_some() || spec.window_end.is_some();
    let has_cron = spec.cron.is_some();
    if spec.every_minutes.is_some() && !has_window && spec.utc_offset_minutes.is_some() {
        return Err("utc_offset_minutes can only be used with daily_at, cron, or window_start/window_end.");
    }
    if !has_cron && (spec.concurrency_policy.is_some() || spec.starting_deadline_seconds.is_some()) {
        return Err("concurrency_policy and starting_deadline_seconds are only supported with cron schedules.");
    }
    if !has_cron && spec.timezone.is_some() {
        return Err("timezone is only supported with cron schedules (use utc_offset_minutes for daily_at/window).");
    }
    let schedule = Schedule::try_from_spec(spec, default_utc_offset_minutes)?;
    let window = ActiveWindow::parse(
        spec.window_start,
        spec.window_end,
        spec.utc_offset_minutes.unwrap_or(default_utc_offset_minutes),
    )?;
    Ok((
        schedule,
        window,
        spec.utc_offset_minutes.is_some() || spec.timezone.is_some(),
    ))
}

pub(crate) fn schedule_matches_spec(task: &Task, spec: ScheduleSpec<'_>) -> bool {
    let Ok((schedule, window, explicit_tz)) = parse_schedule_spec(spec, 0) else {
        return false;
    };
    let same_schedule = match (&task.schedule, &schedule) {
        (
            Schedule::DailyAt {
                hour: h1,
                minute: m1,
                utc_offset_minutes: o1,
            },
            Schedule::DailyAt {
                hour: h2,
                minute: m2,
                utc_offset_minutes: o2,
            },
        ) => h1 == h2 && m1 == m2 && (!explicit_tz || o1 == o2),
        (left, right) => left == right,
    };
    let same_window = match (task.window, window) {
        (Some(a), Some(b)) => {
            a.start_minute == b.start_minute
                && a.end_minute == b.end_minute
                && (!explicit_tz || a.utc_offset_minutes == b.utc_offset_minutes)
        }
        (None, None) => true,
        _ => false,
    };
    same_schedule && same_window
}

pub(crate) fn update_schedule_spec_at(
    state: &mut State,
    chat_id: &str,
    spec: ScheduleSpec<'_>,
    now: Now,
) -> Result<(), &'static str> {
    let existing_offset = state
        .chats
        .iter()
        .find(|c| c.id == chat_id)
        .and_then(|c| c.scheduled_task.as_deref())
        .and_then(|t| match &t.schedule {
            Schedule::DailyAt { utc_offset_minutes, .. } => Some(*utc_offset_minutes),
            Schedule::EveryMinutes(_) | Schedule::Cron { .. } => t.window.map(|w| w.utc_offset_minutes),
        })
        .unwrap_or(0);
    let (schedule, window, _) = parse_schedule_spec(spec, existing_offset)?;
    let Some(session) = state.chats.iter_mut().find(|c| c.id == chat_id) else {
        return Err("Scheduled bot chat not found.");
    };
    let Some(existing) = session.scheduled_task.as_deref().cloned() else {
        return Err("Chat does not have a scheduled task.");
    };
    let source = schedule.source();
    session.scheduled_task = Some(Arc::new(Task {
        schedule,
        window,
        ..existing
    }));
    let existing_def = state
        .bots
        .supervisor
        .definitions()
        .find(|d| d.chat.0 == chat_id)
        .cloned();
    if let Some(mut def) = existing_def {
        def.sources
            .retain(|s| !matches!(s, Source::Timer { .. } | Source::DailyAt { .. } | Source::Cron { .. }));
        def.sources.push(source);
        let effects = state.bots.supervisor.step(Event::Define(def), now);
        record(state, effects);
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Schedule {
    EveryMinutes(u64),
    DailyAt {
        hour: u8,
        minute: u8,
        utc_offset_minutes: i16,
    },
    Cron {
        expr: CronExpr,
        timezone: Timezone,
        timezone_name: String,
        concurrency: ConcurrencyPolicy,
        starting_deadline_seconds: Option<u64>,
    },
}

impl Schedule {
    fn try_from_spec(spec: ScheduleSpec<'_>, default_utc_offset_minutes: i16) -> Result<Self, &'static str> {
        let count = usize::from(spec.every_minutes.is_some())
            + usize::from(spec.daily_at.is_some())
            + usize::from(spec.cron.is_some());
        if count == 0 {
            return Err("Specify one of every_minutes, daily_at, or cron.");
        }
        if count > 1 {
            return Err("Specify only one of every_minutes, daily_at, or cron.");
        }
        if let Some(minutes) = spec.every_minutes {
            if !(1..=MAX_INTERVAL_MINUTES).contains(&minutes) {
                return Err("every_minutes must be an integer from 1 to 1440.");
            }
            return Ok(Self::EveryMinutes(minutes));
        }
        if let Some(daily_at) = spec.daily_at {
            let (hour, minute) = parse_daily_at(daily_at)?;
            let utc_offset_minutes = spec.utc_offset_minutes.unwrap_or(default_utc_offset_minutes);
            if !(MIN_UTC_OFFSET_MINUTES..=MAX_UTC_OFFSET_MINUTES).contains(&utc_offset_minutes) {
                return Err("utc_offset_minutes must be an integer from -720 to 840.");
            }
            return Ok(Self::DailyAt {
                hour,
                minute,
                utc_offset_minutes,
            });
        }
        let raw_cron = spec.cron.expect("count == 1");
        let expr = CronExpr::parse(raw_cron)?;
        let has_window = spec.window_start.is_some() || spec.window_end.is_some();
        // When both a cron `timezone` and an active window's `utc_offset_minutes` are set,
        // `timezone` governs the cron schedule and `utc_offset_minutes` governs the window.
        let cron_offset = if spec.timezone.is_some() && has_window {
            None
        } else {
            spec.utc_offset_minutes
        };
        let (timezone, timezone_name) = tz::load_timezone(spec.timezone, cron_offset, default_utc_offset_minutes)?;
        let concurrency = spec.concurrency_policy.unwrap_or_default();
        if let Some(deadline) = spec.starting_deadline_seconds
            && !(1..=MAX_STARTING_DEADLINE_SECONDS).contains(&deadline)
        {
            return Err("starting_deadline_seconds must be an integer from 1 to 86400.");
        }
        Ok(Self::Cron {
            expr,
            timezone,
            timezone_name,
            concurrency,
            starting_deadline_seconds: spec.starting_deadline_seconds,
        })
    }

    pub(super) fn source(&self) -> Source {
        match self {
            Self::EveryMinutes(minutes) => Source::Timer {
                every_ms: minutes * 60_000,
            },
            Self::DailyAt {
                hour,
                minute,
                utc_offset_minutes,
            } => Source::DailyAt {
                minute_of_day_utc: daily_at_minute_utc(*hour, *minute, *utc_offset_minutes),
            },
            Self::Cron {
                expr,
                timezone,
                concurrency,
                starting_deadline_seconds,
                ..
            } => Source::Cron {
                expr: expr.clone(),
                timezone: timezone.clone(),
                concurrency: *concurrency,
                starting_deadline_seconds: *starting_deadline_seconds,
            },
        }
    }

    pub(super) fn minute_of_day_utc(&self) -> Option<u16> {
        match self {
            Self::EveryMinutes(_) | Self::Cron { .. } => None,
            Self::DailyAt {
                hour,
                minute,
                utc_offset_minutes,
            } => Some(daily_at_minute_utc(*hour, *minute, *utc_offset_minutes)),
        }
    }

    pub(super) fn describe(&self) -> String {
        match self {
            Self::EveryMinutes(minutes) => format!("every {minutes} min"),
            Self::DailyAt {
                hour,
                minute,
                utc_offset_minutes,
            } => format!(
                "daily at {hour:02}:{minute:02} ({})",
                format_utc_offset(*utc_offset_minutes)
            ),
            Self::Cron {
                expr, timezone_name, ..
            } => format!("cron {} ({timezone_name})", expr.as_str()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "TaskRecord", into = "TaskRecord")]
pub(crate) struct Task {
    key: String,
    title: String,
    objective: String,
    context: String,
    schedule: Schedule,
    window: Option<ActiveWindow>,
    genes: Vec<String>,
    priority: Priority,
    surface_threshold: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct TaskRecord {
    key: String,
    title: String,
    objective: String,
    context: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    every_minutes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    daily_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cron: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timezone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    concurrency_policy: Option<ConcurrencyPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    starting_deadline_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    utc_offset_minutes: Option<i16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    window_start: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    window_end: Option<String>,
    genes: Vec<String>,
    #[serde(default, skip_serializing_if = "Priority::is_normal")]
    priority: Priority,
    #[serde(default, skip_serializing_if = "is_zero")]
    surface_threshold: u8,
}

impl From<Task> for TaskRecord {
    fn from(task: Task) -> Self {
        let (every_minutes, daily_at, cron, timezone, concurrency_policy, starting_deadline_seconds, schedule_offset) =
            match task.schedule {
                Schedule::EveryMinutes(minutes) => (Some(minutes), None, None, None, None, None, None),
                Schedule::DailyAt {
                    hour,
                    minute,
                    utc_offset_minutes,
                } => (
                    None,
                    Some(format!("{hour:02}:{minute:02}")),
                    None,
                    None,
                    None,
                    None,
                    Some(utc_offset_minutes),
                ),
                Schedule::Cron {
                    expr,
                    timezone_name,
                    concurrency,
                    starting_deadline_seconds,
                    ..
                } => (
                    None,
                    None,
                    Some(expr.as_str().to_owned()),
                    Some(timezone_name),
                    (!concurrency.is_forbid()).then_some(concurrency),
                    starting_deadline_seconds,
                    None,
                ),
            };
        let utc_offset_minutes = schedule_offset.or_else(|| task.window.map(|w| w.utc_offset_minutes));
        Self {
            key: task.key,
            title: task.title,
            objective: task.objective,
            context: task.context,
            every_minutes,
            daily_at,
            cron,
            timezone,
            concurrency_policy,
            starting_deadline_seconds,
            utc_offset_minutes,
            window_start: task.window.map(ActiveWindow::start_text),
            window_end: task.window.map(ActiveWindow::end_text),
            genes: task.genes,
            priority: task.priority,
            surface_threshold: task.surface_threshold,
        }
    }
}

impl TryFrom<TaskRecord> for Task {
    type Error = &'static str;

    fn try_from(record: TaskRecord) -> Result<Self, Self::Error> {
        let (schedule, window, _) = parse_schedule_spec(
            ScheduleSpec {
                every_minutes: record.every_minutes,
                daily_at: record.daily_at.as_deref(),
                cron: record.cron.as_deref(),
                timezone: record.timezone.as_deref(),
                utc_offset_minutes: record.utc_offset_minutes,
                concurrency_policy: record.concurrency_policy,
                starting_deadline_seconds: record.starting_deadline_seconds,
                window_start: record.window_start.as_deref(),
                window_end: record.window_end.as_deref(),
            },
            0,
        )?;
        Ok(Self {
            key: record.key,
            title: record.title,
            objective: record.objective,
            context: record.context,
            schedule,
            window,
            genes: record.genes,
            priority: record.priority,
            surface_threshold: record.surface_threshold,
        })
    }
}

fn is_zero(value: &u8) -> bool {
    *value == 0
}

fn parse_hhmm(raw: &str, err: &'static str) -> Result<(u8, u8), &'static str> {
    let bytes = raw.trim().as_bytes();
    if bytes.len() != 5
        || bytes[2] != b':'
        || !bytes[0].is_ascii_digit()
        || !bytes[1].is_ascii_digit()
        || !bytes[3].is_ascii_digit()
        || !bytes[4].is_ascii_digit()
    {
        return Err(err);
    }
    let hour = (bytes[0] - b'0') * 10 + (bytes[1] - b'0');
    let minute = (bytes[3] - b'0') * 10 + (bytes[4] - b'0');
    if hour >= 24 || minute >= 60 {
        return Err(err);
    }
    Ok((hour, minute))
}

fn parse_daily_at(raw: &str) -> Result<(u8, u8), &'static str> {
    parse_hhmm(raw, "daily_at must be a 24-hour HH:MM time (00:00 to 23:59).")
}

fn daily_at_minute_utc(hour: u8, minute: u8, utc_offset_minutes: i16) -> u16 {
    let local_minutes = i32::from(hour) * 60 + i32::from(minute);
    (local_minutes - i32::from(utc_offset_minutes)).rem_euclid(i32::from(MINUTES_PER_DAY)) as u16
}

pub(super) fn format_utc_offset(offset_minutes: i16) -> String {
    let sign = if offset_minutes < 0 { '-' } else { '+' };
    let abs = offset_minutes.unsigned_abs();
    format!("{sign}{:02}:{:02}", abs / 60, abs % 60)
}

impl Task {
    pub(crate) fn key(&self) -> &str {
        &self.key
    }
    pub(crate) fn title(&self) -> &str {
        &self.title
    }
    pub(crate) fn objective(&self) -> &str {
        &self.objective
    }
    pub(crate) fn context(&self) -> &str {
        &self.context
    }
    pub(crate) fn genes(&self) -> &[String] {
        &self.genes
    }
    pub(crate) fn priority(&self) -> Priority {
        self.priority
    }
    pub(crate) fn surface_threshold(&self) -> u8 {
        self.surface_threshold
    }
    pub(crate) fn export_schedule(&self) -> ExportedSchedule {
        match &self.schedule {
            Schedule::EveryMinutes(minutes) => ExportedSchedule {
                every_minutes: Some(*minutes),
                daily_at: None,
                cron: None,
                timezone: None,
                utc_offset_minutes: self.window.map(|w| w.utc_offset_minutes).filter(|offset| *offset != 0),
                concurrency_policy: None,
                starting_deadline_seconds: None,
            },
            Schedule::DailyAt {
                hour,
                minute,
                utc_offset_minutes,
            } => ExportedSchedule {
                every_minutes: None,
                daily_at: Some(format!("{hour:02}:{minute:02}")),
                cron: None,
                timezone: None,
                utc_offset_minutes: (*utc_offset_minutes != 0).then_some(*utc_offset_minutes),
                concurrency_policy: None,
                starting_deadline_seconds: None,
            },
            Schedule::Cron {
                expr,
                timezone_name,
                concurrency,
                starting_deadline_seconds,
                ..
            } => ExportedSchedule {
                every_minutes: None,
                daily_at: None,
                cron: Some(expr.as_str().to_owned()),
                timezone: (timezone_name != "UTC" || self.window.is_some_and(|w| w.utc_offset_minutes != 0))
                    .then(|| timezone_name.clone()),
                utc_offset_minutes: self.window.map(|w| w.utc_offset_minutes).filter(|offset| *offset != 0),
                concurrency_policy: (!concurrency.is_forbid()).then_some(*concurrency),
                starting_deadline_seconds: *starting_deadline_seconds,
            },
        }
    }
    pub(super) fn schedule(&self) -> &Schedule {
        &self.schedule
    }
    pub(crate) fn window(&self) -> Option<ActiveWindow> {
        self.window
    }
    pub(crate) fn in_window(&self, now_ms: u64) -> bool {
        self.window.is_none_or(|w| w.contains(now_ms))
    }
    fn matches_request(&self, candidate: &Self, explicit_utc_offset: bool) -> bool {
        let same_schedule = match (&self.schedule, &candidate.schedule) {
            (
                Schedule::DailyAt {
                    hour: h1,
                    minute: m1,
                    utc_offset_minutes: o1,
                },
                Schedule::DailyAt {
                    hour: h2,
                    minute: m2,
                    utc_offset_minutes: o2,
                },
            ) => h1 == h2 && m1 == m2 && (!explicit_utc_offset || o1 == o2),
            (left, right) => left == right,
        };
        let same_window = match (self.window, candidate.window) {
            (Some(a), Some(b)) => {
                a.start_minute == b.start_minute
                    && a.end_minute == b.end_minute
                    && (!explicit_utc_offset || a.utc_offset_minutes == b.utc_offset_minutes)
            }
            (None, None) => true,
            _ => false,
        };
        same_schedule
            && same_window
            && self.key == candidate.key
            && self.title == candidate.title
            && self.objective == candidate.objective
            && self.context == candidate.context
            && self.genes == candidate.genes
            && self.priority == candidate.priority
            && self.surface_threshold == candidate.surface_threshold
    }
    pub(super) fn occurrence(&self, reasons: &[super::Reason]) -> Option<String> {
        let occ = reasons.iter().find_map(|reason| match reason {
            super::Reason::Scheduled(occ) => Some(occ),
            _ => None,
        })?;
        let offset = match &self.schedule {
            Schedule::Cron { timezone, .. } => timezone.offset_at((occ.scheduled_ms / 1000) as i64),
            Schedule::DailyAt { utc_offset_minutes, .. } => i32::from(*utc_offset_minutes) * 60,
            Schedule::EveryMinutes(_) => self.window.map_or(0, |w| i32::from(w.utc_offset_minutes) * 60),
        };
        let at = control_bot::cron::occurrence_time(occ.scheduled_ms, offset);
        Some(format!(
            "New scheduled occurrence at {at} (occ {}:{}). Earlier handoffs and messages do not establish completion for this occurrence. Check for work already done for this same ID before repeating it.",
            occ.definition_revision, occ.scheduled_ms
        ))
    }
    pub(super) fn prompt(&self) -> String {
        let context = if self.context.is_empty() {
            String::new()
        } else {
            format!("\n\nStanding context\n{}", self.context)
        };
        format!(
            "Scheduled task\n{}{context}\n\nDo the work for this occurrence. Once it is handled, end the turn. Control schedules later occurrences.",
            self.objective
        )
    }
}

pub(crate) struct ExportedSchedule {
    pub(crate) every_minutes: Option<u64>,
    pub(crate) daily_at: Option<String>,
    pub(crate) cron: Option<String>,
    pub(crate) timezone: Option<String>,
    pub(crate) utc_offset_minutes: Option<i16>,
    pub(crate) concurrency_policy: Option<ConcurrencyPolicy>,
    pub(crate) starting_deadline_seconds: Option<u64>,
}

pub(crate) fn schema(name: &str) -> Value {
    if name == CREATE {
        json!({"type":"object","properties":{
            "key":{"type":"string","minLength":1,"maxLength":KEY_CHARS,"pattern":"^[a-zA-Z0-9_.-]+$","description":"Unique stable key for this job. Reuse it to safely retry creation."},
            "title":{"type":"string","minLength":1,"maxLength":crate::callsigns::MAX_NAME},
            "objective":{"type":"string","minLength":1,"maxLength":TEXT_CHARS,"description":"What the agent should do on each occurrence."},
            "context":{"type":"string","maxLength":TEXT_CHARS,"description":"Standing context for every occurrence, such as a document link or report format."},
            "every_minutes":{"type":"integer","minimum":1,"maximum":MAX_INTERVAL_MINUTES,"description":"Run on a fixed interval in minutes (mutually exclusive with daily_at and cron)."},
            "daily_at":{"type":"string","pattern":"^([01][0-9]|2[0-3]):[0-5][0-9]$","description":"Run once per day at this 24-hour wall-clock time HH:MM (mutually exclusive with every_minutes and cron)."},
            "cron":{"type":"string","minLength":1,"maxLength":128,"description":"5-field POSIX cron expression (min hour dom month dow) or @hourly/@daily/@weekly/@monthly (mutually exclusive with every_minutes and daily_at). Spring-forward DST gaps are skipped; fall-back repeats fire once on the first occurrence."},
            "timezone":{"type":"string","minLength":1,"maxLength":64,"description":"Timezone for cron schedules: UTC, ±HH:MM, or IANA zone (e.g. Australia/Sydney, America/New_York). Mutually exclusive with utc_offset_minutes."},
            "concurrency_policy":{"type":"string","enum":["forbid","allow"],"description":"Cron concurrency policy: forbid (default, skips new ticks while a prior turn runs) or allow (queues one pending follow-up without interrupting the active turn)."},
            "starting_deadline_seconds":{"type":"integer","minimum":1,"maximum":MAX_STARTING_DEADLINE_SECONDS,"description":"Optional missed-run start deadline in seconds for cron schedules; overdue occurrences older than this deadline are skipped with reason missed_deadline."},
            "utc_offset_minutes":{"type":"integer","minimum":MIN_UTC_OFFSET_MINUTES,"maximum":MAX_UTC_OFFSET_MINUTES,"description":"UTC offset in minutes for daily_at, cron, or active window (e.g. 660 for +11:00, -300 for -05:00). Defaults to the node's local UTC offset."},
            "window_start":{"type":"string","pattern":"^([01][0-9]|2[0-3]):[0-5][0-9]$","description":"Optional local wall-clock start (HH:MM) of an active eligibility window; ticks outside [window_start, window_end) are skipped without using a model slot."},
            "window_end":{"type":"string","pattern":"^([01][0-9]|2[0-3]):[0-5][0-9]$","description":"Optional local wall-clock end (HH:MM) of an active eligibility window (must be paired with window_start; overnight ranges like 22:00..06:00 are supported)."},
            "run_now":{"type":"boolean","description":"Whether to queue an immediate first run on creation. Defaults to true for every_minutes and false for daily_at and cron."},
            "genes":{"type":"array","items":{"type":"string"},"maxItems":GENES},
            "priority":{"type":"string","enum":["opportunistic","normal","immediate"]},
            "surface_threshold":{"type":"integer","minimum":0,"maximum":100}},
            "required":["key","title","objective"]})
    } else {
        json!({"type":"object","properties":{
            "id":{"type":"string","description":"The scheduled task's chat ID."},
            "action":{"type":"string","enum":["status","pause","resume","stop","run_now"]}},
            "required":["id","action"]})
    }
}

fn text<'a>(args: &'a Value, name: &str, error: &'static str) -> Result<&'a str, &'static str> {
    args[name]
        .as_str()
        .map(str::trim)
        .filter(|s| s.chars().take(TEXT_CHARS + 1).count() <= TEXT_CHARS)
        .ok_or(error)
}

fn parse_schedule(
    args: &Value,
    default_utc_offset_minutes: i16,
) -> Result<(Schedule, Option<ActiveWindow>, bool), &'static str> {
    let every_minutes = match args.get("every_minutes") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_u64()
                .ok_or("every_minutes must be an integer from 1 to 1440.")?,
        ),
    };
    let daily_at = match args.get("daily_at") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .ok_or("daily_at must be a 24-hour HH:MM time (00:00 to 23:59).")?,
        ),
    };
    let cron = match args.get("cron") {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.as_str().ok_or("cron must be a 5-field cron expression string.")?),
    };
    let timezone = match args.get("timezone") {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.as_str().ok_or("timezone must be a timezone string.")?),
    };
    let concurrency_policy = match args.get("concurrency_policy") {
        None | Some(Value::Null) => None,
        Some(value) => Some(ConcurrencyPolicy::parse(
            value
                .as_str()
                .ok_or("concurrency_policy must be 'forbid' or 'allow'.")?,
        )?),
    };
    let starting_deadline_seconds = match args.get("starting_deadline_seconds") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_u64()
                .ok_or("starting_deadline_seconds must be a positive integer.")?,
        ),
    };
    let utc_offset_minutes = match args.get("utc_offset_minutes") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_i64()
                .and_then(|v| i16::try_from(v).ok())
                .ok_or("utc_offset_minutes must be an integer from -720 to 840.")?,
        ),
    };
    let window_start = match args.get("window_start") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .ok_or("window_start must be a 24-hour HH:MM time (00:00 to 23:59).")?,
        ),
    };
    let window_end = match args.get("window_end") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .ok_or("window_end must be a 24-hour HH:MM time (00:00 to 23:59).")?,
        ),
    };
    parse_schedule_spec(
        ScheduleSpec {
            every_minutes,
            daily_at,
            cron,
            timezone,
            utc_offset_minutes,
            concurrency_policy,
            starting_deadline_seconds,
            window_start,
            window_end,
        },
        default_utc_offset_minutes,
    )
}

pub(crate) fn create_with_offset(
    state: &mut State,
    args: &Value,
    tx: Tx,
    default_utc_offset_minutes: i16,
) -> Result<(Value, Effects), &'static str> {
    identity::authorize(&Actor::LocalOperator, Action::Task)?;
    let key = args["key"]
        .as_str()
        .filter(|s| {
            !s.is_empty() && s.len() <= KEY_CHARS && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        })
        .ok_or("Specify a key using 1–128 letters, digits, underscores, dots or hyphens.")?;
    let title = crate::callsigns::validate(args["title"].as_str().ok_or("Specify a title.")?)?;
    let objective = text(args, "objective", "Specify an objective of 1–4000 characters.")?;
    if objective.is_empty() {
        return Err("Specify an objective of 1–4000 characters.");
    }
    let context = if args["context"].is_null() {
        ""
    } else {
        text(args, "context", "Context must be text of at most 4000 characters.")?
    };
    let (schedule, window, explicit_utc_offset) = parse_schedule(args, default_utc_offset_minutes)?;
    let run_now = match args.get("run_now") {
        None | Some(Value::Null) => matches!(schedule, Schedule::EveryMinutes(_)),
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err("run_now must be a boolean."),
    };
    let genes = match args.get("genes") {
        None => Vec::new(),
        Some(Value::Array(values)) if values.len() <= GENES => values
            .iter()
            .map(|v| {
                v.as_str()
                    .filter(|id| id.len() <= KEY_CHARS)
                    .map(str::to_owned)
                    .ok_or("Specify a list of gene IDs.")
            })
            .collect::<Result<Vec<_>, _>>()?,
        _ => return Err("Specify a list of at most 32 gene IDs."),
    };
    let priority = match args.get("priority").and_then(Value::as_str) {
        None | Some("normal") => Priority::Normal,
        Some("opportunistic") => Priority::Opportunistic,
        Some("immediate") => Priority::Immediate,
        Some(_) => return Err("priority must be opportunistic, normal or immediate."),
    };
    let surface_threshold = match args.get("surface_threshold") {
        None | Some(Value::Null) => 0,
        Some(value) => value
            .as_u64()
            .filter(|v| *v <= 100)
            .map(|v| v as u8)
            .ok_or("surface_threshold must be an integer from 0 to 100.")?,
    };
    let task = Task {
        key: key.into(),
        title,
        objective: objective.into(),
        context: context.into(),
        schedule,
        window,
        genes,
        priority,
        surface_threshold,
    };
    if let Some((chat, previous)) = state
        .chats
        .iter()
        .filter_map(|chat| Some((chat, chat.scheduled_task.as_deref()?)))
        .find(|(_, previous)| previous.key == key)
    {
        if !previous.matches_request(&task, explicit_utc_offset) {
            return Err("This scheduled task key is already used with different settings.");
        }
        return Ok((summary(state, &chat.id, previous), Effects::none()));
    }
    let id = crate::chat::create_from(state, &json!({"lenses":&task.genes}))?;
    crate::chat::rename(state, &id, &task.title)?;
    let now = Now(tx.unix_ms());
    define(state, &id, Some(task.schedule.source()), false, true, now)?;
    if priority != Priority::Normal {
        set_priority_at(state, &id, priority, now)?;
    }
    if surface_threshold > 0 {
        set_surface_threshold_at(state, &id, surface_threshold, now)?;
    }
    if run_now {
        let effects = state.bots.supervisor.step(Event::Continue(bot(&id)), now);
        record(state, effects);
    }
    state.chats.last_mut().expect("the new chat").scheduled_task = Some(Arc::new(task));
    let stored = state
        .chats
        .last()
        .and_then(|chat| chat.scheduled_task.as_deref())
        .expect("the new chat's scheduled task");
    let result = summary(state, &id, stored);
    Ok((result, Effects::wake()))
}

pub(crate) fn manage(state: &mut State, args: &Value, tx: Tx) -> Result<(Value, Effects), Cow<'static, str>> {
    let id = crate::chat::chat_id(args)?;
    let chat = state
        .chats
        .iter()
        .find(|chat| chat.id == id && chat.actor == Actor::LocalOperator)
        .ok_or("Scheduled task chat not found.")?;
    let task = chat
        .scheduled_task
        .as_deref()
        .ok_or("This chat has no scheduled task.")?;
    identity::authorize(&chat.actor, Action::Task)?;
    let option = match args["action"].as_str() {
        Some("status") => return Ok((summary(state, id, task), Effects::none())),
        Some("run_now") => {
            crate::bots::apply_control(state, id, crate::bots::Control::RunNow).map_err(Cow::Borrowed)?;
            let task = state
                .chats
                .iter()
                .find(|chat| chat.id == id)
                .and_then(|chat| chat.scheduled_task.as_deref())
                .expect("the command preserves the scheduled task");
            return Ok((summary(state, id, task), Effects::wake()));
        }
        Some("pause") => "/bot pause",
        Some("resume") => "/bot resume",
        Some("stop") => "/bot off",
        _ => return Err("Choose status, pause, resume, stop or run_now.".into()),
    };
    let effects = crate::chat::send_queued(state, id, option, SOURCE, tx)?;
    let task = state
        .chats
        .iter()
        .find(|chat| chat.id == id)
        .and_then(|chat| chat.scheduled_task.as_deref())
        .expect("the command preserves the scheduled task");
    Ok((summary(state, id, task), effects.and(Effects::wake())))
}

fn summary(state: &State, id: &str, task: &Task) -> Value {
    let bid = bot(id);
    let now = Now(now_ms());
    let next_wake_unix = state.bots.supervisor.timer_deadline(&bid).map(|ms| ms / 1000);
    let next_runs_unix: Vec<u64> = state
        .bots
        .supervisor
        .next_runs(&bid, now, PREVIEW_RUNS)
        .into_iter()
        .map(|ms| ms / 1000)
        .collect();
    let definition_revision = state.bots.supervisor.definition_revision(&bid);
    let last_occurrence = state.bots.supervisor.last_occurrence(&bid);
    let skipped = state.bots.supervisor.skipped_occurrences(&bid);
    let status = status(state, id).unwrap_or_else(|| "stopped".into());
    let mut out = match &task.schedule {
        Schedule::EveryMinutes(every_minutes) => json!({
            "id": id,
            "key": task.key,
            "every_minutes": every_minutes,
            "next_wake_unix": next_wake_unix,
            "next_runs_unix": next_runs_unix,
            "status": status,
        }),
        Schedule::DailyAt {
            hour,
            minute,
            utc_offset_minutes,
        } => json!({
            "id": id,
            "key": task.key,
            "daily_at": format!("{hour:02}:{minute:02}"),
            "utc_offset_minutes": utc_offset_minutes,
            "next_wake_unix": next_wake_unix,
            "next_runs_unix": next_runs_unix,
            "status": status,
        }),
        Schedule::Cron {
            expr,
            timezone_name,
            concurrency,
            starting_deadline_seconds,
            ..
        } => {
            let mut obj = json!({
                "id": id,
                "key": task.key,
                "cron": expr.as_str(),
                "timezone": timezone_name,
                "concurrency_policy": concurrency.as_str(),
                "next_wake_unix": next_wake_unix,
                "next_runs_unix": next_runs_unix,
                "definition_revision": definition_revision,
                "status": status,
            });
            if let Some(deadline) = starting_deadline_seconds {
                obj["starting_deadline_seconds"] = json!(deadline);
            }
            if let Some(occ) = last_occurrence {
                obj["last_occurrence"] = json!(occ);
            }
            if !skipped.is_empty() {
                obj["skipped_occurrences"] = json!(skipped);
            }
            obj
        }
    };
    if let Some(window) = task.window {
        out["window_start"] = json!(window.start_text());
        out["window_end"] = json!(window.end_text());
        if out.get("utc_offset_minutes").is_none() {
            out["utc_offset_minutes"] = json!(window.utc_offset_minutes);
        }
    }
    out
}

#[cfg(test)]
mod tests;
