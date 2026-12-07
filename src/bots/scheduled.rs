//! An operator's standing task in a dedicated DM. Timing, budgets and
//! dispatch stay with the existing bot supervisor and its durable outbox.
use super::{
    Event, MAX_INTERVAL_MINUTES, Now, Priority, bot, define, record, set_priority_at, set_surface_threshold_at, status,
};
use crate::State;
use crate::application::effects::Effects;
use crate::application::runs::Tx;
use crate::identity::{self, Action, Actor};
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Task {
    key: String,
    title: String,
    objective: String,
    context: String,
    every_minutes: u64,
    genes: Vec<String>,
    #[serde(default, skip_serializing_if = "Priority::is_normal")]
    priority: Priority,
    #[serde(default, skip_serializing_if = "is_zero")]
    surface_threshold: u8,
}

fn is_zero(value: &u8) -> bool {
    *value == 0
}

impl Task {
    pub(crate) fn key(&self) -> &str {
        &self.key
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
            "every_minutes":{"type":"integer","minimum":1,"maximum":MAX_INTERVAL_MINUTES},
            "genes":{"type":"array","items":{"type":"string"},"maxItems":GENES},
            "priority":{"type":"string","enum":["opportunistic","normal","immediate"]},
            "surface_threshold":{"type":"integer","minimum":0,"maximum":100}},
            "required":["key","title","objective","every_minutes"]})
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

pub(crate) fn create(state: &mut State, args: &Value, tx: Tx) -> Result<(Value, Effects), &'static str> {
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
    let every_minutes = args["every_minutes"]
        .as_u64()
        .filter(|m| (1..=MAX_INTERVAL_MINUTES).contains(m))
        .ok_or("every_minutes must be an integer from 1 to 1440.")?;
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
        every_minutes,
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
        if previous != &task {
            return Err("This scheduled task key is already used with different settings.");
        }
        return Ok((summary(state, &chat.id, previous), Effects::none()));
    }
    let id = crate::chat::create_from(state, &json!({"lenses":&task.genes}))?;
    crate::chat::rename(state, &id, &task.title)?;
    let now = Now(tx.unix_ms());
    define(state, &id, Some(every_minutes), false, true, now)?;
    if priority != Priority::Normal {
        set_priority_at(state, &id, priority, now)?;
    }
    if surface_threshold > 0 {
        set_surface_threshold_at(state, &id, surface_threshold, now)?;
    }
    let effects = state.bots.supervisor.step(Event::Continue(bot(&id)), now);
    record(state, effects);
    let result = summary(state, &id, &task);
    state.chats.last_mut().expect("the new chat").scheduled_task = Some(Arc::new(task));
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
    json!({
        "id":id,"key":task.key,"every_minutes":task.every_minutes,
        "status":status(state,id).as_deref().unwrap_or("stopped"),
    })
}
