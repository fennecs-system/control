//! An operator's standing task in a dedicated DM. Timing, budgets and
//! dispatch stay with the existing bot supervisor and its durable outbox.
use super::{
    Event, MAX_INTERVAL_MINUTES, Now, Priority, Source, bot, define, record, set_priority_at, set_surface_threshold_at,
    status,
};
use crate::State;
use crate::application::effects::Effects;
use crate::application::runs::Tx;
use crate::identity::{self, Action, Actor};
use control_bot::MINUTES_PER_DAY;
use control_effect::machine::Machine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::sync::Arc;

pub(crate) const CREATE: &str = "control.chat.schedule";
pub(crate) const MANAGE: &str = "control.chat.schedule.manage";
pub(super) const SOURCE: &str = "scheduled";

const TEXT_CHARS: usize = 4_000;
const KEY_CHARS: usize = 128;
const GENES: usize = 32;
const MIN_UTC_OFFSET_MINUTES: i16 = -720;
const MAX_UTC_OFFSET_MINUTES: i16 = 840;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Schedule {
    EveryMinutes(u64),
    DailyAt {
        hour: u8,
        minute: u8,
        utc_offset_minutes: i16,
    },
}

impl Schedule {
    fn try_from_parts(
        every_minutes: Option<u64>,
        daily_at: Option<&str>,
        utc_offset_minutes: Option<i16>,
        default_utc_offset_minutes: i16,
    ) -> Result<Self, &'static str> {
        match (every_minutes, daily_at) {
            (Some(_), Some(_)) => Err("Specify either every_minutes or daily_at, not both."),
            (None, None) => Err("Specify either every_minutes or daily_at."),
            (Some(minutes), None) => {
                if utc_offset_minutes.is_some() {
                    return Err("utc_offset_minutes can only be used with daily_at.");
                }
                if !(1..=MAX_INTERVAL_MINUTES).contains(&minutes) {
                    return Err("every_minutes must be an integer from 1 to 1440.");
                }
                Ok(Self::EveryMinutes(minutes))
            }
            (None, Some(daily_at)) => {
                let (hour, minute) = parse_daily_at(daily_at)?;
                let utc_offset_minutes = utc_offset_minutes.unwrap_or(default_utc_offset_minutes);
                if !(MIN_UTC_OFFSET_MINUTES..=MAX_UTC_OFFSET_MINUTES).contains(&utc_offset_minutes) {
                    return Err("utc_offset_minutes must be an integer from -720 to 840.");
                }
                Ok(Self::DailyAt {
                    hour,
                    minute,
                    utc_offset_minutes,
                })
            }
        }
    }

    pub(super) fn source(self) -> Source {
        match self {
            Self::EveryMinutes(minutes) => Source::Timer {
                every_ms: minutes * 60_000,
            },
            Self::DailyAt {
                hour,
                minute,
                utc_offset_minutes,
            } => Source::DailyAt {
                minute_of_day_utc: daily_at_minute_utc(hour, minute, utc_offset_minutes),
            },
        }
    }

    pub(super) fn minute_of_day_utc(self) -> Option<u16> {
        match self {
            Self::EveryMinutes(_) => None,
            Self::DailyAt {
                hour,
                minute,
                utc_offset_minutes,
            } => Some(daily_at_minute_utc(hour, minute, utc_offset_minutes)),
        }
    }

    pub(super) fn describe(self) -> String {
        match self {
            Self::EveryMinutes(minutes) => format!("every {minutes} min"),
            Self::DailyAt {
                hour,
                minute,
                utc_offset_minutes,
            } => format!(
                "daily at {hour:02}:{minute:02} ({})",
                format_utc_offset(utc_offset_minutes)
            ),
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
    utc_offset_minutes: Option<i16>,
    genes: Vec<String>,
    #[serde(default, skip_serializing_if = "Priority::is_normal")]
    priority: Priority,
    #[serde(default, skip_serializing_if = "is_zero")]
    surface_threshold: u8,
}

impl From<Task> for TaskRecord {
    fn from(task: Task) -> Self {
        let (every_minutes, daily_at, utc_offset_minutes) = match task.schedule {
            Schedule::EveryMinutes(minutes) => (Some(minutes), None, None),
            Schedule::DailyAt {
                hour,
                minute,
                utc_offset_minutes,
            } => (None, Some(format!("{hour:02}:{minute:02}")), Some(utc_offset_minutes)),
        };
        Self {
            key: task.key,
            title: task.title,
            objective: task.objective,
            context: task.context,
            every_minutes,
            daily_at,
            utc_offset_minutes,
            genes: task.genes,
            priority: task.priority,
            surface_threshold: task.surface_threshold,
        }
    }
}

impl TryFrom<TaskRecord> for Task {
    type Error = &'static str;

    fn try_from(record: TaskRecord) -> Result<Self, Self::Error> {
        let schedule = Schedule::try_from_parts(
            record.every_minutes,
            record.daily_at.as_deref(),
            record.utc_offset_minutes,
            0,
        )?;
        Ok(Self {
            key: record.key,
            title: record.title,
            objective: record.objective,
            context: record.context,
            schedule,
            genes: record.genes,
            priority: record.priority,
            surface_threshold: record.surface_threshold,
        })
    }
}

fn is_zero(value: &u8) -> bool {
    *value == 0
}

fn parse_daily_at(raw: &str) -> Result<(u8, u8), &'static str> {
    let bytes = raw.trim().as_bytes();
    if bytes.len() != 5
        || bytes[2] != b':'
        || !bytes[0].is_ascii_digit()
        || !bytes[1].is_ascii_digit()
        || !bytes[3].is_ascii_digit()
        || !bytes[4].is_ascii_digit()
    {
        return Err("daily_at must be a 24-hour HH:MM time (00:00 to 23:59).");
    }
    let hour = (bytes[0] - b'0') * 10 + (bytes[1] - b'0');
    let minute = (bytes[3] - b'0') * 10 + (bytes[4] - b'0');
    if hour >= 24 || minute >= 60 {
        return Err("daily_at must be a 24-hour HH:MM time (00:00 to 23:59).");
    }
    Ok((hour, minute))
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
    pub(super) fn schedule(&self) -> Schedule {
        self.schedule
    }
    fn matches_request(&self, candidate: &Self, explicit_utc_offset: bool) -> bool {
        let same_schedule = match (self.schedule, candidate.schedule) {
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
        same_schedule
            && self.key == candidate.key
            && self.title == candidate.title
            && self.objective == candidate.objective
            && self.context == candidate.context
            && self.genes == candidate.genes
            && self.priority == candidate.priority
            && self.surface_threshold == candidate.surface_threshold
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

pub(crate) fn schema(name: &str) -> Value {
    if name == CREATE {
        json!({"type":"object","properties":{
            "key":{"type":"string","minLength":1,"maxLength":KEY_CHARS,"pattern":"^[a-zA-Z0-9_.-]+$","description":"Unique stable key for this job. Reuse it to safely retry creation."},
            "title":{"type":"string","minLength":1,"maxLength":crate::callsigns::MAX_NAME},
            "objective":{"type":"string","minLength":1,"maxLength":TEXT_CHARS,"description":"What the agent should do on each occurrence."},
            "context":{"type":"string","maxLength":TEXT_CHARS,"description":"Standing context for every occurrence, such as a document link or report format."},
            "every_minutes":{"type":"integer","minimum":1,"maximum":MAX_INTERVAL_MINUTES,"description":"Run on a fixed interval in minutes (mutually exclusive with daily_at)."},
            "daily_at":{"type":"string","pattern":"^([01][0-9]|2[0-3]):[0-5][0-9]$","description":"Run once per day at this 24-hour wall-clock time HH:MM (mutually exclusive with every_minutes)."},
            "utc_offset_minutes":{"type":"integer","minimum":MIN_UTC_OFFSET_MINUTES,"maximum":MAX_UTC_OFFSET_MINUTES,"description":"UTC offset in minutes for daily_at (e.g. 660 for +11:00, -300 for -05:00). Defaults to the node's local UTC offset."},
            "run_now":{"type":"boolean","description":"Whether to queue an immediate first run on creation. Defaults to true for every_minutes and false for daily_at."},
            "genes":{"type":"array","items":{"type":"string"},"maxItems":GENES},
            "priority":{"type":"string","enum":["opportunistic","normal","immediate"]},
            "surface_threshold":{"type":"integer","minimum":0,"maximum":100}},
            "required":["key","title","objective"]})
    } else {
        json!({"type":"object","properties":{
            "id":{"type":"string","description":"The scheduled task's chat ID."},
            "action":{"type":"string","enum":["status","pause","resume","stop"]}},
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

fn parse_schedule(args: &Value, default_utc_offset_minutes: i16) -> Result<(Schedule, bool), &'static str> {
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
    let utc_offset_minutes = match args.get("utc_offset_minutes") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_i64()
                .and_then(|v| i16::try_from(v).ok())
                .ok_or("utc_offset_minutes must be an integer from -720 to 840.")?,
        ),
    };
    let schedule = Schedule::try_from_parts(every_minutes, daily_at, utc_offset_minutes, default_utc_offset_minutes)?;
    Ok((schedule, utc_offset_minutes.is_some()))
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
    let (schedule, explicit_utc_offset) = parse_schedule(args, default_utc_offset_minutes)?;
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
        Some("pause") => "/bot pause",
        Some("resume") => "/bot resume",
        Some("stop") => "/bot off",
        _ => return Err("Choose status, pause, resume or stop.".into()),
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
    let next_wake_unix = state.bots.supervisor.timer_deadline(&bot(id)).map(|ms| ms / 1000);
    let status = status(state, id).unwrap_or_else(|| "stopped".into());
    match task.schedule {
        Schedule::EveryMinutes(every_minutes) => json!({
            "id": id,
            "key": task.key,
            "every_minutes": every_minutes,
            "next_wake_unix": next_wake_unix,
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
            "status": status,
        }),
    }
}

#[cfg(test)]
mod tests;
