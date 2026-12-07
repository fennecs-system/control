//! Factory operations: raw-log search over node history, read-only factory
//! graph projection (`control.factory.graph` and `GET /bots/factory.json`),
//! declarative factory blueprints (`control.factory.apply` and `control apply`),
//! and the pan/zoom Factorio-style floor page (`GET /bots/factory`).
pub(crate) mod svg;

use crate::State;
use crate::application::{effects::Effects, runs::Tx};
use crate::bots::flows::{Bot, Endpoint, FlowKind, Host, PortName, RoomName, derive};
use crate::identity::{self, Action, Actor};
use crate::runtime::RunStatus;
use control_bot::{BotId, ChatId, Priority, Source, Status, Topic};
use control_effect::machine::Now;
use control_journal::search::{self, Query, Record, SourceKind};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};

const MAX_SEARCH_RUNS: usize = 512;
const MAX_SEARCH_POSTS: usize = 1024;
const MAX_BLUEPRINT_ITEMS: usize = 64;

/// Pure zero-I/O substring search over raw chat turns, room posts, and claims.
pub(crate) fn history_search(state: &State, args: &Value) -> Result<Value, &'static str> {
    let raw_query = args["query"].as_str().ok_or("Specify a search query.")?;
    let mut query = Query::parse(raw_query)?;
    if let Some(kind_str) = args["kind"].as_str() {
        let kind = SourceKind::parse(kind_str).ok_or("kind must be chat, room, claim or activity.")?;
        query = query.kind(kind);
    }
    if let Some(scope) = args["scope"].as_str().filter(|s| !s.is_empty()) {
        query = query.scope(scope);
    }
    if let Some(since) = args["since_unix"].as_u64() {
        query = query.since(since);
    }
    if let Some(until) = args["until_unix"].as_u64() {
        query = query.until(until);
    }
    let limit = args["limit"].as_u64().map_or(20, |v| v as usize);

    // Owned storage so borrowed `Record<'_>` slices stay valid for `search::search`.
    let mut owned: Vec<(SourceKind, String, String, String, String, u64)> = Vec::new();
    let callsigns = crate::callsigns::all(&state.chats);
    let chat_names: HashMap<&str, String> = state
        .chats
        .iter()
        .zip(callsigns)
        .map(|(chat, cs)| (chat.id.as_str(), crate::callsigns::label(chat, cs).into_owned()))
        .collect();

    let want_chat = query.kind.is_none_or(|k| k == SourceKind::Chat);
    let want_room = query.kind.is_none_or(|k| k == SourceKind::Room);
    let want_claim = query.kind.is_none_or(|k| k == SourceKind::Claim);
    let want_activity = query.kind.is_none_or(|k| k == SourceKind::Activity);
    let scope_filter = query.scope.clone();

    if want_chat || want_activity {
        let runs = &state.runtime.runs;
        let start = runs.len().saturating_sub(MAX_SEARCH_RUNS);
        if let Some(recent) = runs.range(start..) {
            recent.for_each(|run| {
                let Some(chat_id) = run.chat_id.as_deref() else {
                    return;
                };
                if scope_filter.as_deref().is_some_and(|scope| scope != chat_id) {
                    return;
                }
                let title = chat_names.get(chat_id).cloned().unwrap_or_else(|| chat_id.to_owned());
                let unix = run.created_ms().map_or(0, |ms| ms / 1000);
                if want_chat {
                    let body = if run.result.is_empty() {
                        run.objective.to_string()
                    } else {
                        format!("{}\n{}", run.objective, run.result)
                    };
                    owned.push((
                        SourceKind::Chat,
                        run.id().as_str().to_owned(),
                        chat_id.to_owned(),
                        title.clone(),
                        body,
                        unix,
                    ));
                }
                if want_activity {
                    for (attempt_idx, attempt) in run.attempts.iter().enumerate() {
                        for (act_idx, act) in attempt.activity.iter().enumerate() {
                            if act.text.is_empty() && act.output.is_empty() {
                                continue;
                            }
                            let body = if act.output.is_empty() {
                                act.text.clone()
                            } else {
                                format!("{}\n{}", act.text, act.output)
                            };
                            owned.push((
                                SourceKind::Activity,
                                format!("{}-{}-{}", run.id(), attempt_idx + 1, act_idx + 1),
                                chat_id.to_owned(),
                                format!("{title} · {}", act.kind),
                                body,
                                unix,
                            ));
                        }
                    }
                }
            });
        }
    }

    if want_room {
        for (idx, post) in state.collective.posts.iter().enumerate().rev().take(MAX_SEARCH_POSTS) {
            if scope_filter.as_deref().is_some_and(|scope| scope != post.room) {
                continue;
            }
            let unix = post
                .run
                .as_deref()
                .and_then(|run_id| state.runtime.runs.get(run_id))
                .and_then(|run| run.created_ms())
                .map_or(0, |ms| ms / 1000);
            owned.push((
                SourceKind::Room,
                format!("post-{}", idx + 1),
                post.room.clone(),
                format!("#{}", post.room),
                post.text.clone(),
                unix,
            ));
        }
    }

    if want_claim {
        for claim in state.collective.claims.iter() {
            if scope_filter
                .as_deref()
                .is_some_and(|scope| scope != claim.room && scope != claim.owner)
            {
                continue;
            }
            let title = format!("#{} / {}", claim.room, claim.key);
            let body = if claim.note.is_empty() {
                format!("{:?} (owner: {})", claim.status, claim.owner)
            } else {
                format!("{:?}: {}", claim.status, claim.note)
            };
            owned.push((
                SourceKind::Claim,
                format!("claim-{}-{}", claim.room, claim.key),
                claim.room.clone(),
                title,
                body,
                0,
            ));
        }
    }

    // Scope filtering (including claim room-or-owner matching) already ran above.
    query.scope = None;
    let records: Vec<Record<'_>> = owned
        .iter()
        .map(|(kind, id, scope, title, body, unix)| Record {
            kind: *kind,
            id,
            scope,
            title,
            body,
            unix: *unix,
        })
        .collect();
    let hits = search::search(&records, &query, limit);
    Ok(json!({
        "query": raw_query,
        "searched": records.len(),
        "count": hits.len(),
        "hits": hits,
    }))
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Power {
    pub(crate) slots_in_use: usize,
    pub(crate) slots_capacity: usize,
    pub(crate) queued_runs: usize,
    pub(crate) satisfaction_pct: u8,
    pub(crate) local_endpoints: usize,
    pub(crate) cooling_accounts: usize,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Machine {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) kind: String,
    pub(crate) status: String,
    pub(crate) priority: Priority,
    pub(crate) surface_threshold: u8,
    pub(crate) pending_events: usize,
    pub(crate) room: Option<String>,
    pub(crate) tokens: u64,
    pub(crate) turns: u64,
    pub(crate) budget_used: u32,
    pub(crate) budget_cap: u32,
    pub(crate) active_run: bool,
    pub(crate) stalled: bool,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Belt {
    pub(crate) from: String,
    pub(crate) from_label: String,
    pub(crate) from_kind: String,
    pub(crate) to: String,
    pub(crate) to_label: String,
    pub(crate) to_kind: String,
    pub(crate) kind: String,
    pub(crate) count: u64,
    pub(crate) backpressure: usize,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Signal {
    pub(crate) severity: &'static str,
    pub(crate) kind: &'static str,
    pub(crate) target: String,
    pub(crate) message: String,
    pub(crate) href: String,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Graph {
    pub(crate) power: Power,
    pub(crate) machines: Vec<Machine>,
    pub(crate) belts: Vec<Belt>,
    pub(crate) signals: Vec<Signal>,
}

impl Graph {
    pub(crate) fn of(state: &State, search: &str, now_ms: u64) -> Self {
        let now = Now(now_ms);
        let slots_capacity = state.runtime.execution.max_parallel_runs.max(1);
        let mut slots_in_use = 0usize;
        let mut queued_runs = 0usize;
        let mut active_chats: HashSet<&str> = HashSet::new();
        for run in state.runtime.runs.iter() {
            match run.status {
                RunStatus::Running => {
                    slots_in_use += 1;
                    if let Some(chat) = run.chat_id.as_deref() {
                        active_chats.insert(chat);
                    }
                }
                RunStatus::Queued => {
                    queued_runs += 1;
                    if let Some(chat) = run.chat_id.as_deref() {
                        active_chats.insert(chat);
                    }
                }
                _ => {}
            }
        }
        let demand = slots_in_use + queued_runs;
        let satisfaction_pct = if demand == 0 || demand <= slots_capacity {
            100
        } else {
            ((slots_capacity * 100) / demand).min(100) as u8
        };
        let local_endpoints = state.runtime.compaction.models.len();
        let cooling_accounts = state.runtime.account_status.all().count();
        let power = Power {
            slots_in_use,
            slots_capacity,
            queued_runs,
            satisfaction_pct,
            local_endpoints,
            cooling_accounts,
        };

        let callsigns = crate::callsigns::all(&state.chats);
        let chat_labels: HashMap<&str, (String, &str, Option<&str>)> = state
            .chats
            .iter()
            .zip(callsigns)
            .map(|(chat, cs)| {
                (
                    chat.id.as_str(),
                    (
                        crate::callsigns::label(chat, cs).into_owned(),
                        chat.title.as_str(),
                        chat.room.as_deref(),
                    ),
                )
            })
            .collect();

        let needle = search.trim().to_lowercase();
        let matches = |id: &str| {
            needle.is_empty()
                || chat_labels.get(id).is_some_and(|(name, title, room)| {
                    name.to_lowercase().contains(&needle)
                        || title.to_lowercase().contains(&needle)
                        || room.is_some_and(|r| r.to_lowercase().contains(&needle))
                })
        };

        let definitions: Vec<_> = state
            .bots
            .supervisor()
            .definitions()
            .filter(|def| matches(&def.chat.0))
            .collect();

        let flow_bots: Vec<Bot> = definitions
            .iter()
            .map(|def| Bot {
                chat: def.chat.clone(),
                hears: def
                    .sources
                    .iter()
                    .filter_map(|s| match s {
                        Source::Topic(Topic { kind, name }) if kind == "room" => Some(RoomName(name.clone())),
                        Source::Topic(_) | Source::Timer { .. } => None,
                    })
                    .collect(),
            })
            .collect();
        let derived = derive(&flow_bots, crate::bots::connections::facts(state, &flow_bots));
        let spent_by_chat: HashMap<&str, (u64, u64)> = derived
            .iter()
            .map(|bf| (bf.bot.0.as_str(), (bf.spent.tokens.0, bf.spent.turns.0)))
            .collect();

        let mut machines = Vec::new();
        let mut machine_ids: HashSet<String> = HashSet::new();
        let mut pending_by_chat: HashMap<String, usize> = HashMap::new();
        let mut signals = Vec::new();

        for def in &definitions {
            let chat_id = def.chat.0.clone();
            let bot_id = BotId(def.bot.0.clone());
            let (name, room) = chat_labels
                .get(chat_id.as_str())
                .map(|(n, _, r)| (n.clone(), r.map(str::to_owned)))
                .unwrap_or_else(|| (chat_id.clone(), None));
            let sup_status = state.bots.supervisor().status(&bot_id);
            let status = match sup_status {
                Some(Status::WaitingTurn) => "running",
                Some(Status::Paused) => "paused",
                Some(Status::Stopping) => "stopping",
                Some(Status::Ready) => "sleeping",
                None => "stopped",
            }
            .to_owned();
            let pending_events = state.bots.supervisor().pending_count(&bot_id);
            let budget_used = state.bots.supervisor().turns_in_window(&bot_id, now);
            let budget_cap = def.budget.turns_per_window;
            let exhausted = state.bots.supervisor().budget_exhausted(&bot_id);
            let active_run = active_chats.contains(chat_id.as_str());
            let (tokens, turns) = spent_by_chat.get(chat_id.as_str()).copied().unwrap_or((0, 0));
            let stalled = exhausted || (pending_events > 0 && status == "paused");
            let kind = state.bots.kind(&chat_id).to_lowercase();

            if exhausted {
                signals.push(Signal {
                    severity: "warn",
                    kind: "budget_exhausted",
                    target: chat_id.clone(),
                    message: format!("{name} hit its turn budget ({budget_used}/{budget_cap})."),
                    href: format!("/dm/{chat_id}"),
                });
            }
            pending_by_chat.insert(chat_id.clone(), pending_events);
            machine_ids.insert(chat_id.clone());
            machines.push(Machine {
                id: chat_id,
                name,
                kind,
                status,
                priority: def.priority,
                surface_threshold: def.surface_threshold,
                pending_events,
                room,
                tokens,
                turns,
                budget_used,
                budget_cap,
                active_run,
                stalled,
            });
        }

        // Also include currently active non-bot chats so running worker trees appear on the floor.
        for chat in state.chats.iter() {
            if machine_ids.contains(&chat.id) || !active_chats.contains(chat.id.as_str()) || !matches(&chat.id) {
                continue;
            }
            let (name, room) = chat_labels
                .get(chat.id.as_str())
                .map(|(n, _, r)| (n.clone(), r.map(str::to_owned)))
                .unwrap_or_else(|| (chat.id.clone(), None));
            machine_ids.insert(chat.id.clone());
            machines.push(Machine {
                id: chat.id.clone(),
                name,
                kind: "worker".into(),
                status: "running".into(),
                priority: Priority::Normal,
                surface_threshold: 0,
                pending_events: 0,
                room,
                tokens: 0,
                turns: 0,
                budget_used: 0,
                budget_cap: 0,
                active_run: true,
                stalled: false,
            });
        }

        // Deduplicated belts from derived flows + parent->child spawn links.
        let mut belt_map: BTreeMap<(String, String, String), Belt> = BTreeMap::new();
        let endpoint_meta = |end: &Endpoint| -> (String, String, String) {
            match end {
                Endpoint::Chat(ChatId(id)) => {
                    let label = chat_labels
                        .get(id.as_str())
                        .map(|(n, _, _)| n.clone())
                        .unwrap_or_else(|| id.clone());
                    (format!("chat:{id}"), label, "chat".into())
                }
                Endpoint::Room(RoomName(name)) => (format!("room:{name}"), format!("#{name}"), "room".into()),
                Endpoint::External(Host(host)) => (format!("external:{host}"), host.clone(), "external".into()),
                Endpoint::Operator => ("operator".into(), "Operator".into(), "operator".into()),
            }
        };

        for bf in &derived {
            for flow in &bf.flows {
                let (from, from_label, from_kind) = endpoint_meta(&flow.from);
                let (to, to_label, to_kind) = endpoint_meta(&flow.to);
                let kind = match &flow.kind {
                    FlowKind::Message => "message".to_owned(),
                    FlowKind::Note => "note".to_owned(),
                    FlowKind::Post => "post".to_owned(),
                    FlowKind::Hears => "hears".to_owned(),
                    FlowKind::Port(PortName(p)) => format!("port:{p}"),
                    FlowKind::Web => "web".to_owned(),
                };
                let backpressure = match &flow.to {
                    Endpoint::Chat(ChatId(id)) => pending_by_chat.get(id).copied().unwrap_or(0),
                    _ => 0,
                };
                belt_map
                    .entry((from.clone(), to.clone(), kind.clone()))
                    .and_modify(|existing| {
                        existing.count = existing.count.max(flow.count.0);
                        existing.backpressure = existing.backpressure.max(backpressure);
                    })
                    .or_insert(Belt {
                        from,
                        from_label,
                        from_kind,
                        to,
                        to_label,
                        to_kind,
                        kind,
                        count: flow.count.0,
                        backpressure,
                    });
            }
        }

        for chat in state.chats.iter() {
            let Some(parent) = chat.parent_chat.as_deref() else {
                continue;
            };
            if !machine_ids.contains(&chat.id) || !machine_ids.contains(parent) {
                continue;
            }
            let from = format!("chat:{parent}");
            let to = format!("chat:{}", chat.id);
            let from_label = chat_labels
                .get(parent)
                .map(|(n, _, _)| n.clone())
                .unwrap_or_else(|| parent.to_owned());
            let to_label = chat_labels
                .get(chat.id.as_str())
                .map(|(n, _, _)| n.clone())
                .unwrap_or_else(|| chat.id.clone());
            belt_map
                .entry((from.clone(), to.clone(), "spawn".into()))
                .or_insert(Belt {
                    from,
                    from_label,
                    from_kind: "chat".into(),
                    to,
                    to_label,
                    to_kind: "chat".into(),
                    kind: "spawn".into(),
                    count: 1,
                    backpressure: pending_by_chat.get(&chat.id).copied().unwrap_or(0),
                });
        }

        // Real operational signals: power overload, cooling accounts, pending approvals, pending questions.
        if power.satisfaction_pct < 100 {
            signals.push(Signal {
                severity: "warn",
                kind: "power_shortage",
                target: "node".into(),
                message: format!(
                    "Slot saturation: {} running, {} queued across {} parallel slots ({}% satisfaction).",
                    power.slots_in_use, power.queued_runs, power.slots_capacity, power.satisfaction_pct
                ),
                href: "/?view=agents".into(),
            });
        }
        for cooling in state.runtime.account_status.all() {
            signals.push(Signal {
                severity: "warn",
                kind: "account_cooling",
                target: format!("{}:{}", cooling.backend.id(), cooling.name.as_str()),
                message: format!(
                    "Provider account {}:{} is cooling down after rate limiting.",
                    cooling.backend.id(),
                    cooling.name.as_str()
                ),
                href: "/?view=providers".into(),
            });
        }
        let mut seen_pending = HashSet::new();
        for chat_id in crate::bots::pending_chats(state) {
            if seen_pending.insert(chat_id) {
                let name = chat_labels.get(chat_id).map(|(n, _, _)| n.as_str()).unwrap_or(chat_id);
                signals.push(Signal {
                    severity: "info",
                    kind: "bot_approval",
                    target: chat_id.to_owned(),
                    message: format!("Bot approval waiting in {name}."),
                    href: format!("/dm/{chat_id}"),
                });
            }
        }
        let pending_grants = state.grants.waiting().count();
        if pending_grants > 0 {
            signals.push(Signal {
                severity: "info",
                kind: "pending_grants",
                target: "authority".into(),
                message: format!("{pending_grants} capability grant request(s) waiting for operator approval."),
                href: "/?view=authority".into(),
            });
        }

        Graph {
            power,
            machines,
            belts: belt_map.into_values().collect(),
            signals,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Blueprint {
    pub(crate) rooms: Vec<RoomSpec>,
    pub(crate) bots: Vec<BotSpec>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RoomSpec {
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) notice: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BotSpec {
    pub(crate) key: String,
    pub(crate) title: String,
    pub(crate) objective: String,
    #[serde(default)]
    pub(crate) context: String,
    pub(crate) every_minutes: u64,
    #[serde(default)]
    pub(crate) genes: Vec<String>,
    #[serde(default)]
    pub(crate) room: Option<String>,
    #[serde(default)]
    pub(crate) priority: Priority,
    #[serde(default)]
    pub(crate) surface_threshold: u8,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct PlanAction {
    pub(crate) resource: &'static str,
    pub(crate) key: String,
    pub(crate) action: &'static str,
    pub(crate) detail: String,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Plan {
    pub(crate) dry_run: bool,
    pub(crate) actions: Vec<PlanAction>,
}

pub(crate) fn validate_blueprint(blueprint: &Blueprint) -> Result<(), &'static str> {
    if blueprint.rooms.len() + blueprint.bots.len() > MAX_BLUEPRINT_ITEMS {
        return Err("Blueprint exceeds 64 total rooms and bots.");
    }
    let mut room_names = HashSet::new();
    for room in &blueprint.rooms {
        if !crate::rooms::valid(&room.name) {
            return Err("Blueprint room name is invalid.");
        }
        if !room_names.insert(room.name.as_str()) {
            return Err("Blueprint contains duplicate room names.");
        }
        if room.notice.as_deref().is_some_and(|n| n.chars().count() > 2000) {
            return Err("Blueprint room notice exceeds 2000 characters.");
        }
    }
    let mut bot_keys = HashSet::new();
    for bot in &blueprint.bots {
        if bot.key.is_empty()
            || bot.key.len() > 128
            || !bot
                .key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            || !bot_keys.insert(bot.key.as_str())
        {
            return Err("Blueprint bot keys must be unique and 1–128 letters, digits, underscores, dots or hyphens.");
        }
        crate::callsigns::validate(&bot.title)?;
        let obj = bot.objective.trim();
        if obj.is_empty() || obj.chars().take(4001).count() > 4000 {
            return Err("Blueprint bot objective must be 1–4000 characters.");
        }
        if bot.context.trim().chars().take(4001).count() > 4000 {
            return Err("Blueprint bot context exceeds 4000 characters.");
        }
        if !(1..=1440).contains(&bot.every_minutes) {
            return Err("Blueprint bot every_minutes must be between 1 and 1440.");
        }
        if bot.genes.len() > 32 || bot.genes.iter().any(|g| g.is_empty() || g.len() > 128) {
            return Err("Blueprint bot genes must list at most 32 valid gene IDs.");
        }
        if bot.surface_threshold > 100 {
            return Err("Blueprint bot surface_threshold must be 0–100.");
        }
        if let Some(room) = bot.room.as_deref()
            && !crate::rooms::valid(room)
        {
            return Err("Blueprint bot room name is invalid.");
        }
    }
    Ok(())
}

pub(crate) fn plan(state: &State, blueprint: &Blueprint, dry_run: bool) -> Plan {
    let existing_rooms: HashSet<String> = crate::rooms::names(state).into_iter().collect();
    let mut actions = Vec::new();
    for room in &blueprint.rooms {
        if existing_rooms.contains(&room.name) {
            actions.push(PlanAction {
                resource: "room",
                key: room.name.clone(),
                action: "unchanged",
                detail: format!("Room #{} already exists.", room.name),
            });
        } else {
            actions.push(PlanAction {
                resource: "room",
                key: room.name.clone(),
                action: "create",
                detail: format!("Initialize room #{}.", room.name),
            });
        }
    }
    for bot in &blueprint.bots {
        let existing = state
            .chats
            .iter()
            .find(|c| c.scheduled_task.as_deref().is_some_and(|t| t.key() == bot.key));
        match existing {
            None => actions.push(PlanAction {
                resource: "bot",
                key: bot.key.clone(),
                action: "create",
                detail: format!("Create scheduled bot '{}' (every {}m).", bot.title, bot.every_minutes),
            }),
            Some(chat) => {
                let def = state.bots.supervisor().definitions().find(|d| d.chat.0 == chat.id);
                let priority_diff = def.is_some_and(|d| d.priority != bot.priority);
                let threshold_diff = def.is_some_and(|d| d.surface_threshold != bot.surface_threshold);
                let room_diff = bot.room.as_deref().is_some_and(|r| chat.room.as_deref() != Some(r));
                if priority_diff || threshold_diff || room_diff {
                    actions.push(PlanAction {
                        resource: "bot",
                        key: bot.key.clone(),
                        action: "update",
                        detail: format!("Update bot '{}' settings on {}.", bot.title, chat.id),
                    });
                } else {
                    actions.push(PlanAction {
                        resource: "bot",
                        key: bot.key.clone(),
                        action: "unchanged",
                        detail: format!("Bot '{}' already matches on {}.", bot.title, chat.id),
                    });
                }
            }
        }
    }
    Plan { dry_run, actions }
}

/// Read-only dry-run plan for `control.factory.apply` (runs without write lock or save).
pub(crate) fn plan_only(state: &State, args: &Value) -> Result<Value, &'static str> {
    identity::authorize(&Actor::LocalOperator, Action::Task)?;
    let raw = args.get("blueprint").unwrap_or(args);
    let blueprint: Blueprint = serde_json::from_value(raw.clone()).map_err(|_| "Invalid factory blueprint.")?;
    validate_blueprint(&blueprint)?;
    let computed = plan(state, &blueprint, true);
    Ok(serde_json::to_value(&computed).expect("plan encodes"))
}

pub(crate) fn apply(state: &mut State, args: &Value, tx: Tx) -> Result<(Value, Effects), Cow<'static, str>> {
    identity::authorize(&Actor::LocalOperator, Action::Task)?;
    let dry_run = args["dry_run"].as_bool().unwrap_or(false);
    let raw = args.get("blueprint").unwrap_or(args);
    let blueprint: Blueprint =
        serde_json::from_value(raw.clone()).map_err(|err| Cow::Owned(format!("Invalid factory blueprint: {err}")))?;
    validate_blueprint(&blueprint)?;

    let computed = plan(state, &blueprint, dry_run);
    if dry_run {
        return Ok((serde_json::to_value(&computed).expect("plan encodes"), Effects::none()));
    }

    let now = Now(tx.unix_ms());
    // Snapshot existing chats' rooms so a mid-apply failure cannot leave an
    // existing chat with a partially mutated room binding.
    let saved_rooms: Vec<(String, Option<String>)> = blueprint
        .bots
        .iter()
        .filter_map(|bot| {
            state
                .chats
                .iter()
                .find(|c| c.scheduled_task.as_deref().is_some_and(|t| t.key() == bot.key))
                .map(|c| (c.id.clone(), c.room.clone()))
        })
        .collect();
    let requested_before = state.bots.requested_len();

    let result: Result<Effects, Cow<'static, str>> = (|| {
        let mut effects = Effects::none();
        let existing_rooms: HashSet<String> = crate::rooms::names(state).into_iter().collect();
        for room in &blueprint.rooms {
            if !existing_rooms.contains(&room.name) {
                let text = room
                    .notice
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("Room initialized by factory blueprint.");
                crate::rooms::tool(state, "control.room.post", &json!({"room": room.name, "message": text}))?;
                effects = effects.and(Effects::wake());
            }
        }

        for bot in &blueprint.bots {
            let existing_id = state
                .chats
                .iter()
                .find(|c| c.scheduled_task.as_deref().is_some_and(|t| t.key() == bot.key))
                .map(|c| c.id.clone());
            let chat_id = match existing_id {
                Some(id) => id,
                None => {
                    let (created, bot_effects) = crate::bots::scheduled::create(
                        state,
                        &json!({
                            "key": bot.key,
                            "title": bot.title,
                            "objective": bot.objective,
                            "context": bot.context,
                            "every_minutes": bot.every_minutes,
                            "genes": bot.genes,
                            "priority": bot.priority,
                            "surface_threshold": bot.surface_threshold,
                        }),
                        tx,
                    )?;
                    effects = effects.and(bot_effects);
                    created["id"]
                        .as_str()
                        .ok_or("Created bot lacked a chat id.")?
                        .to_owned()
                }
            };
            let existing_def = state
                .bots
                .supervisor()
                .definitions()
                .find(|d| d.chat.0 == chat_id)
                .cloned();
            if let Some(def) = existing_def {
                if def.priority != bot.priority {
                    crate::bots::set_priority_at(state, &chat_id, bot.priority, now)?;
                }
                if def.surface_threshold != bot.surface_threshold {
                    crate::bots::set_surface_threshold_at(state, &chat_id, bot.surface_threshold, now)?;
                }
            }
            if let Some(room) = bot.room.as_deref() {
                let room_changed = state
                    .chats
                    .iter()
                    .find(|c| c.id == chat_id)
                    .is_some_and(|c| c.room.as_deref() != Some(room));
                if room_changed {
                    if let Some(session) = state.chats.iter_mut().find(|c| c.id == chat_id) {
                        session.room = Some(room.to_owned());
                    }
                    if crate::bots::defined(state, &chat_id) {
                        crate::bots::link_room(state, &chat_id, room)?;
                    }
                }
            }
        }
        if state.bots.requested_len() > requested_before {
            effects = effects.and(Effects::wake());
        }
        Ok(effects)
    })();

    let effects = match result {
        Ok(effects) => effects,
        Err(err) => {
            for (id, room) in saved_rooms {
                if let Some(session) = state.chats.iter_mut().find(|c| c.id == id) {
                    session.room = room;
                }
            }
            return Err(err);
        }
    };

    Ok((
        json!({
            "dry_run": false,
            "applied": true,
            "actions": computed.actions,
        }),
        effects,
    ))
}

pub(crate) const FACTORY_JSON: crate::Read<String, Graph> = crate::Read {
    view: |state, search| Graph::of(state, &search, crate::bots::now_ms()),
    render: |graph| crate::Reply {
        status: "200 OK",
        mime: "application/json",
        body: serde_json::to_string(&graph).expect("factory graph encodes"),
        extra: String::new(),
        policy: control_http::Policy::Embedded,
    },
};

pub(crate) struct FactoryView {
    search: String,
    graph: Graph,
}

pub(crate) const FACTORY_PAGE: crate::Read<String, FactoryView> = crate::Read {
    view: |state, search| FactoryView {
        graph: Graph::of(state, &search, crate::bots::now_ms()),
        search,
    },
    render: |view| crate::Reply {
        status: "200 OK",
        mime: "text/html; charset=utf-8",
        body: crate::web_assets::with_client(&crate::shell("agents", &svg::render_page(&view.graph, &view.search))),
        extra: String::new(),
        policy: control_http::Policy::Page,
    },
};

#[cfg(test)]
mod tests;
