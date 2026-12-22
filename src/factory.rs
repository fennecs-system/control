//! Factory operations: raw-log search over node history, read-only factory
//! graph projection (`control.factory.graph` and `GET /bots/factory/graph.json`),
//! declarative factory blueprints (`control.factory.apply`, `control.factory.export`,
//! `GET /bots/factory.json`, and `control apply`), and the pan/zoom Factorio-style
//! floor page (`GET /bots/factory`).
pub(crate) mod bundle;
pub(crate) use control_web::factory as svg;
pub(crate) use control_web::factory::{Belt, Graph, Machine, Power, Service, Signal};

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

/// Builds the live Factory Floor graph projection from `state`.
pub(crate) fn graph_of(state: &State, search: &str, now_ms: u64) -> Graph {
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
                    Source::Topic(_) | Source::Timer { .. } | Source::DailyAt { .. } | Source::Cron { .. } => None,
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

    let services = state
        .services
        .iter()
        .filter(|service| service.live())
        .map(|service| {
            let chat = service.resource.owner.chat.as_str();
            Service {
                id: service.resource.id.as_str().to_owned(),
                label: service.label(),
                chat: chat.to_owned(),
                owner: chat_labels
                    .get(chat)
                    .map_or_else(|| chat.to_owned(), |(name, _, _)| name.clone()),
                phase: service.phase_name(),
            }
        })
        .collect();

    Graph {
        power,
        machines,
        belts: belt_map.into_values().collect(),
        signals,
        services,
    }
}

const MAX_PENDING_PROPOSALS: usize = 16;
const MAX_PROPOSAL_SUMMARY_CHARS: usize = 300;
pub(crate) const PROPOSE_TOOL: &str = "control_factory_propose";

fn is_zero_u8(v: &u8) -> bool {
    *v == 0
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Blueprint {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) lambdas: Vec<LambdaSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) policy: Option<control_policy::PolicyBundle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) policy_bounds: Option<control_policy::SafetyBounds>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) defaults: Option<DefaultsSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) rooms: Vec<RoomSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) bots: Vec<BotSpec>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LambdaSpec {
    pub(crate) name: String,
    pub(crate) runtime: crate::lambdas::Runtime,
    pub(crate) code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) timeout_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) memory_mb: Option<u64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(crate) description: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) allowed_origins: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) secret_headers: Vec<crate::lambdas::SecretHeader>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct DefaultsSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pre_turn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) post_turn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) signal_room: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RoomSpec {
    pub(crate) name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) notice: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BotSpec {
    pub(crate) key: String,
    pub(crate) title: String,
    pub(crate) objective: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(crate) context: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) every_minutes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) daily_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) cron: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) timezone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) concurrency_policy: Option<control_bot::ConcurrencyPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) starting_deadline_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) run_now: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) utc_offset_minutes: Option<i16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) window_start: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) window_end: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pre_turn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) post_turn: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) genes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) room: Option<String>,
    #[serde(default, skip_serializing_if = "Priority::is_normal")]
    pub(crate) priority: Priority,
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub(crate) surface_threshold: u8,
}

impl BotSpec {
    fn schedule_spec(&self) -> crate::bots::scheduled::ScheduleSpec<'_> {
        crate::bots::scheduled::ScheduleSpec {
            every_minutes: self.every_minutes,
            daily_at: self.daily_at.as_deref(),
            cron: self.cron.as_deref(),
            timezone: self.timezone.as_deref(),
            utc_offset_minutes: self.utc_offset_minutes,
            concurrency_policy: self.concurrency_policy,
            starting_deadline_seconds: self.starting_deadline_seconds,
            window_start: self.window_start.as_deref(),
            window_end: self.window_end.as_deref(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PlanAction {
    pub(crate) resource: String,
    pub(crate) key: String,
    pub(crate) action: String,
    pub(crate) detail: String,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Plan {
    pub(crate) dry_run: bool,
    pub(crate) actions: Vec<PlanAction>,
}

/// An agent-proposed factory blueprint waiting for explicit operator approval.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Proposal {
    pub(crate) id: String,
    pub(crate) chat: String,
    pub(crate) summary: String,
    pub(crate) blueprint: Value,
    pub(crate) actions: Vec<PlanAction>,
    pub(crate) created_unix: u64,
}

pub(crate) fn pending_json(state: &State, chat: &str) -> Vec<Value> {
    let team = crate::chat::Lineage::of(&state.chats).team(chat);
    state
        .factory_proposals
        .iter()
        .filter(|p| team.contains(p.chat.as_str()))
        .map(|p| {
            json!({
                "id": p.id,
                "chat_id": p.chat,
                "summary": p.summary,
                "actions": p.actions,
                "created_unix": p.created_unix,
            })
        })
        .collect()
}

pub(crate) fn propose_definition() -> Value {
    json!({
        "name": PROPOSE_TOOL,
        "description": concat!(
            "Validate, dry-run plan, or propose a declarative factory blueprint (rooms, scheduled bots with optional ",
            "daily_at/window_start/window_end/model/hooks, named lambdas with allowed_origins, Tier A verified policy, ",
            "and node hook defaults). Pass dry_run=true to validate and inspect planned actions without creating an ",
            "approval gate; pass dry_run=false (default) to submit the blueprint for explicit operator approval via ",
            "control_gate_decide (kind=factory). Models cannot bind vault secret_headers."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "blueprint": {
                    "type": "object",
                    "description": "Declarative factory blueprint JSON (lambdas, policy, policy_bounds, defaults, rooms, bots)."
                },
                "summary": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_PROPOSAL_SUMMARY_CHARS,
                    "description": "Short operator-facing summary of what this factory blueprint sets up."
                },
                "dry_run": {
                    "type": "boolean",
                    "default": false,
                    "description": "When true, validate and return the plan without queuing an operator approval gate."
                }
            },
            "required": ["blueprint"],
            "additionalProperties": false
        },
        "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
    })
}

fn validate_blueprint_for(
    state: &State,
    blueprint: &Blueprint,
    allow_secret_headers: bool,
    prune: bool,
) -> Result<(), Cow<'static, str>> {
    if blueprint.lambdas.len() + blueprint.rooms.len() + blueprint.bots.len() > MAX_BLUEPRINT_ITEMS {
        return Err(Cow::Borrowed("Blueprint exceeds 64 total lambdas, rooms, and bots."));
    }
    let mut lambda_names: HashSet<&str> = HashSet::new();
    for lambda in &blueprint.lambdas {
        if !crate::hooks::valid_name(&lambda.name) {
            return Err(Cow::Owned(format!(
                "Blueprint lambda name '{}' is invalid.",
                lambda.name
            )));
        }
        if !lambda_names.insert(lambda.name.as_str()) {
            return Err(Cow::Borrowed("Blueprint contains duplicate lambda names."));
        }
        if !allow_secret_headers && !lambda.secret_headers.is_empty() {
            return Err(Cow::Borrowed(
                "Models cannot propose secret_headers; operators bind vault headers directly with control apply or control hooks set-lambda.",
            ));
        }
        if lambda.description.trim().chars().count() > crate::hooks::MAX_DESCRIPTION_CHARS {
            return Err(Cow::Borrowed("Blueprint lambda description exceeds limit."));
        }
        crate::lambdas::LambdaRequest {
            runtime: lambda.runtime,
            code: lambda.code.clone(),
            input: Value::Null,
            timeout_seconds: lambda.timeout_seconds,
            memory_mb: lambda.memory_mb,
        }
        .validate()
        .map_err(|e| Cow::Owned(e.to_string()))?;
        crate::lambdas::NetworkPolicy::validate(&lambda.allowed_origins, lambda.secret_headers.clone())
            .map_err(|e| Cow::Owned(e.to_string()))?;
    }
    let lambda_known = |name: &str| lambda_names.contains(name) || (!prune && state.hooks.lambdas.contains_key(name));

    if let Some(bundle) = &blueprint.policy {
        let bounds = blueprint
            .policy_bounds
            .unwrap_or_else(|| state.hooks.effective_bounds());
        let report = control_policy::verify_bundle(bundle, &bounds);
        if !report.is_verified() {
            let failed: Vec<String> = report
                .results
                .iter()
                .filter(|r| !r.passed)
                .map(|r| format!("{:?}", r.invariant))
                .collect();
            return Err(Cow::Owned(format!(
                "Blueprint policy failed TCB safety verification: {}.",
                failed.join(", ")
            )));
        }
    } else if blueprint.policy_bounds.is_some() {
        return Err(Cow::Borrowed("Blueprint policy_bounds requires a policy bundle."));
    }

    if let Some(defaults) = &blueprint.defaults {
        for hook_ref in [defaults.pre_turn.as_deref(), defaults.post_turn.as_deref()]
            .into_iter()
            .flatten()
        {
            if !lambda_known(hook_ref) {
                return Err(Cow::Owned(format!(
                    "Blueprint default hook references unknown lambda '{hook_ref}'."
                )));
            }
        }
        if let Some(room) = defaults.signal_room.as_deref()
            && !crate::rooms::valid(room)
        {
            return Err(Cow::Borrowed(
                "Blueprint defaults.signal_room is invalid; use 'general', 'engineering', 'research', or '<channel>/<chat_id>'.",
            ));
        }
    }

    let mut room_names = HashSet::new();
    for room in &blueprint.rooms {
        if !crate::rooms::valid(&room.name) {
            return Err(Cow::Borrowed("Blueprint room name is invalid."));
        }
        if !room_names.insert(room.name.as_str()) {
            return Err(Cow::Borrowed("Blueprint contains duplicate room names."));
        }
        if room.notice.as_deref().is_some_and(|n| n.chars().count() > 2000) {
            return Err(Cow::Borrowed("Blueprint room notice exceeds 2000 characters."));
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
            return Err(Cow::Borrowed(
                "Blueprint bot keys must be unique and 1–128 letters, digits, underscores, dots or hyphens.",
            ));
        }
        crate::callsigns::validate(&bot.title).map_err(Cow::Borrowed)?;
        let obj = bot.objective.trim();
        if obj.is_empty() || obj.chars().take(4001).count() > 4000 {
            return Err(Cow::Borrowed("Blueprint bot objective must be 1–4000 characters."));
        }
        if bot.context.trim().chars().take(4001).count() > 4000 {
            return Err(Cow::Borrowed("Blueprint bot context exceeds 4000 characters."));
        }
        crate::bots::scheduled::parse_schedule_spec(bot.schedule_spec(), 0).map_err(Cow::Borrowed)?;
        if let Some(selector) = bot.model.as_deref() {
            let chosen = crate::providers::selection::choose(
                &state.runtime,
                crate::accounts::Chooser::Operator,
                state.runtime.backend,
                selector,
            )
            .map_err(|e| Cow::Owned(e.to_string()))?;
            crate::providers::selection::admit(&state.runtime, crate::accounts::Chooser::Operator, &chosen)
                .map_err(|e| Cow::Owned(e.to_string()))?;
        }
        for hook_ref in [bot.pre_turn.as_deref(), bot.post_turn.as_deref()]
            .into_iter()
            .flatten()
        {
            if !lambda_known(hook_ref) {
                return Err(Cow::Owned(format!(
                    "Blueprint bot '{}' references unknown lambda '{hook_ref}'.",
                    bot.key
                )));
            }
        }
        if bot.genes.len() > 32 || bot.genes.iter().any(|g| g.is_empty() || g.len() > 128) {
            return Err(Cow::Borrowed(
                "Blueprint bot genes must list at most 32 valid gene IDs.",
            ));
        }
        if bot.surface_threshold > 100 {
            return Err(Cow::Borrowed("Blueprint bot surface_threshold must be 0–100."));
        }
        if let Some(room) = bot.room.as_deref()
            && !crate::rooms::valid(room)
        {
            return Err(Cow::Borrowed("Blueprint bot room name is invalid."));
        }
    }
    Ok(())
}

pub(crate) fn plan(state: &State, blueprint: &Blueprint, dry_run: bool) -> Plan {
    plan_with_prune(state, blueprint, dry_run, false)
}

pub(crate) fn plan_with_prune(state: &State, blueprint: &Blueprint, dry_run: bool, prune: bool) -> Plan {
    let existing_rooms: HashSet<String> = crate::rooms::names(state).into_iter().collect();
    let mut actions = Vec::new();
    for lambda in &blueprint.lambdas {
        let existing = state.hooks.lambdas.get(&lambda.name);
        let (action, detail) = match existing {
            None => (
                "create",
                format!("Register named lambda '{}' ({}).", lambda.name, lambda.runtime.as_str()),
            ),
            Some(cur) => {
                let want_origins = crate::lambdas::validate_origins(&lambda.allowed_origins).unwrap_or_default();
                let want_timeout = lambda
                    .timeout_seconds
                    .unwrap_or(crate::lambdas::DEFAULT_TIMEOUT_SECONDS);
                let same = cur.runtime == lambda.runtime
                    && cur.code == lambda.code
                    && cur.timeout_seconds == want_timeout
                    && cur.memory_mb == lambda.memory_mb
                    && cur.description == lambda.description.trim()
                    && cur.allowed_origins == want_origins
                    && cur.secret_headers == lambda.secret_headers;
                if same {
                    ("unchanged", format!("Lambda '{}' already matches.", lambda.name))
                } else {
                    ("update", format!("Update named lambda '{}'.", lambda.name))
                }
            }
        };
        actions.push(PlanAction {
            resource: "lambda".into(),
            key: lambda.name.clone(),
            action: action.into(),
            detail,
        });
    }
    if let Some(bundle) = &blueprint.policy {
        let same = state.hooks.policy.as_ref() == Some(bundle)
            && (blueprint.policy_bounds.is_none() || state.hooks.policy_bounds == blueprint.policy_bounds);
        actions.push(PlanAction {
            resource: "policy".into(),
            key: "node".into(),
            action: if state.hooks.policy.is_none() {
                "create"
            } else if same {
                "unchanged"
            } else {
                "update"
            }
            .into(),
            detail: if same {
                "Verified Tier A policy already matches.".into()
            } else {
                "Install verified Tier A harness policy.".into()
            },
        });
    }
    if let Some(defaults) = &blueprint.defaults {
        let same = if prune {
            state.hooks.default_pre_turn == defaults.pre_turn
                && state.hooks.default_post_turn == defaults.post_turn
                && state.hooks.signal_room == defaults.signal_room
        } else {
            (defaults.pre_turn.is_none() || state.hooks.default_pre_turn == defaults.pre_turn)
                && (defaults.post_turn.is_none() || state.hooks.default_post_turn == defaults.post_turn)
                && (defaults.signal_room.is_none() || state.hooks.signal_room == defaults.signal_room)
        };
        actions.push(PlanAction {
            resource: "defaults".into(),
            key: "hooks".into(),
            action: if same { "unchanged" } else { "update" }.into(),
            detail: if same {
                "Node hook defaults already match.".into()
            } else {
                "Update node-wide hook defaults.".into()
            },
        });
    }
    for room in &blueprint.rooms {
        if existing_rooms.contains(&room.name) {
            actions.push(PlanAction {
                resource: "room".into(),
                key: room.name.clone(),
                action: "unchanged".into(),
                detail: format!("Room #{} already exists.", room.name),
            });
        } else {
            actions.push(PlanAction {
                resource: "room".into(),
                key: room.name.clone(),
                action: "create".into(),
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
            None => {
                let cadence = match (bot.every_minutes, bot.daily_at.as_deref(), bot.cron.as_deref()) {
                    (Some(m), _, _) => format!("every {m}m"),
                    (_, Some(d), _) => format!("daily at {d}"),
                    (_, _, Some(c)) => format!("cron {c}"),
                    _ => "scheduled".into(),
                };
                actions.push(PlanAction {
                    resource: "bot".into(),
                    key: bot.key.clone(),
                    action: "create".into(),
                    detail: format!("Create scheduled bot '{}' ({cadence}).", bot.title),
                });
            }
            Some(chat) => {
                let def = state.bots.supervisor().definitions().find(|d| d.chat.0 == chat.id);
                let schedule_diff = chat
                    .scheduled_task
                    .as_deref()
                    .is_some_and(|t| !crate::bots::scheduled::schedule_matches_spec(t, bot.schedule_spec()));
                let priority_diff = def.is_some_and(|d| d.priority != bot.priority);
                let threshold_diff = def.is_some_and(|d| d.surface_threshold != bot.surface_threshold);
                let room_diff = bot.room.as_deref().is_some_and(|r| chat.room.as_deref() != Some(r));
                let model_diff = bot.model.as_deref().is_some_and(|selector| {
                    crate::providers::selection::choose(
                        &state.runtime,
                        crate::accounts::Chooser::Operator,
                        state.runtime.backend,
                        selector,
                    )
                    .ok()
                    .is_some_and(|chosen| chat.model.as_ref() != Some(&chosen))
                });
                let current_pre = chat.hooks.as_ref().and_then(|c| c.pre_turn.as_deref());
                let current_post = chat.hooks.as_ref().and_then(|c| c.post_turn.as_deref());
                let hooks_diff = if prune {
                    bot.pre_turn.as_deref() != current_pre || bot.post_turn.as_deref() != current_post
                } else {
                    bot.pre_turn.as_deref().is_some_and(|h| current_pre != Some(h))
                        || bot.post_turn.as_deref().is_some_and(|h| current_post != Some(h))
                };
                if schedule_diff || priority_diff || threshold_diff || room_diff || model_diff || hooks_diff {
                    actions.push(PlanAction {
                        resource: "bot".into(),
                        key: bot.key.clone(),
                        action: "update".into(),
                        detail: format!("Update bot '{}' settings on {}.", bot.title, chat.id),
                    });
                } else {
                    actions.push(PlanAction {
                        resource: "bot".into(),
                        key: bot.key.clone(),
                        action: "unchanged".into(),
                        detail: format!("Bot '{}' already matches on {}.", bot.title, chat.id),
                    });
                }
            }
        }
    }
    if prune {
        let wanted_bots: HashSet<&str> = blueprint.bots.iter().map(|b| b.key.as_str()).collect();
        let mut prune_bots: Vec<_> = state
            .chats
            .iter()
            .filter_map(|c| c.scheduled_task.as_deref().map(|t| (t.key(), c.id.as_str())))
            .filter(|(key, _)| !wanted_bots.contains(key))
            .collect();
        prune_bots.sort_by_key(|(key, _)| *key);
        for (key, chat_id) in prune_bots {
            actions.push(PlanAction {
                resource: "bot".into(),
                key: key.to_owned(),
                action: "prune".into(),
                detail: format!("Stop and unschedule unlisted bot '{key}' on {chat_id}."),
            });
        }
        let want_pre = blueprint.defaults.as_ref().and_then(|d| d.pre_turn.as_ref());
        let want_post = blueprint.defaults.as_ref().and_then(|d| d.post_turn.as_ref());
        let want_room = blueprint.defaults.as_ref().and_then(|d| d.signal_room.as_ref());
        let clear_defaults = (want_pre.is_none() && state.hooks.default_pre_turn.is_some())
            || (want_post.is_none() && state.hooks.default_post_turn.is_some())
            || (want_room.is_none() && state.hooks.signal_room.is_some());
        if clear_defaults && blueprint.defaults.is_none() {
            actions.push(PlanAction {
                resource: "defaults".into(),
                key: "hooks".into(),
                action: "clear".into(),
                detail: "Clear unlisted node-wide hook defaults.".into(),
            });
        }
        if blueprint.policy.is_none() && state.hooks.policy.is_some() {
            actions.push(PlanAction {
                resource: "policy".into(),
                key: "node".into(),
                action: "clear".into(),
                detail: "Clear unlisted Tier A harness policy.".into(),
            });
        }
        let wanted_lambdas: HashSet<&str> = blueprint.lambdas.iter().map(|l| l.name.as_str()).collect();
        for name in state.hooks.lambdas.keys() {
            if !wanted_lambdas.contains(name.as_str()) {
                actions.push(PlanAction {
                    resource: "lambda".into(),
                    key: name.clone(),
                    action: "delete".into(),
                    detail: format!("Delete unlisted named lambda '{name}'."),
                });
            }
        }
    }
    Plan { dry_run, actions }
}

/// Project the live node's declarative factory resources as a round-trippable
/// `control-factory/v1` blueprint. Vault secret values are never exported.
pub(crate) fn export_blueprint(state: &State) -> Blueprint {
    let lambdas: Vec<LambdaSpec> = state
        .hooks
        .lambdas
        .values()
        .map(|l| LambdaSpec {
            name: l.name.clone(),
            runtime: l.runtime,
            code: l.code.clone(),
            timeout_seconds: Some(l.timeout_seconds),
            memory_mb: l.memory_mb,
            description: l.description.clone(),
            allowed_origins: l.allowed_origins.iter().map(|o| o.as_str().to_owned()).collect(),
            secret_headers: l.secret_headers.clone(),
        })
        .collect();

    let policy = state.hooks.policy.clone();
    let policy_bounds = if policy.is_some() {
        state.hooks.policy_bounds
    } else {
        None
    };

    let defaults = if state.hooks.default_pre_turn.is_some()
        || state.hooks.default_post_turn.is_some()
        || state.hooks.signal_room.is_some()
    {
        Some(DefaultsSpec {
            pre_turn: state.hooks.default_pre_turn.clone(),
            post_turn: state.hooks.default_post_turn.clone(),
            signal_room: state.hooks.signal_room.clone(),
        })
    } else {
        None
    };

    let mut bots: Vec<BotSpec> = state
        .chats
        .iter()
        .filter_map(|chat| {
            let task = chat.scheduled_task.as_deref()?;
            let def = state.bots.supervisor().definitions().find(|d| d.chat.0 == chat.id);
            let sched = task.export_schedule();
            let window = task.window();
            Some(BotSpec {
                key: task.key().to_owned(),
                title: task.title().to_owned(),
                objective: task.objective().to_owned(),
                context: task.context().to_owned(),
                every_minutes: sched.every_minutes,
                daily_at: sched.daily_at,
                cron: sched.cron,
                timezone: sched.timezone,
                concurrency_policy: sched.concurrency_policy,
                starting_deadline_seconds: sched.starting_deadline_seconds,
                run_now: None,
                utc_offset_minutes: sched.utc_offset_minutes,
                window_start: window.map(|w| w.start_text()),
                window_end: window.map(|w| w.end_text()),
                model: chat.model.as_ref().map(ToString::to_string),
                pre_turn: chat.hooks.as_ref().and_then(|h| h.pre_turn.clone()),
                post_turn: chat.hooks.as_ref().and_then(|h| h.post_turn.clone()),
                genes: task.genes().to_vec(),
                room: chat.room.clone(),
                priority: def.map_or_else(|| task.priority(), |d| d.priority),
                surface_threshold: def.map_or_else(|| task.surface_threshold(), |d| d.surface_threshold),
            })
        })
        .collect();
    bots.sort_by(|a, b| a.key.cmp(&b.key));

    let mut room_names: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    if let Some(ref room) = state.hooks.signal_room {
        room_names.insert(room.clone());
    }
    for bot in &bots {
        if let Some(ref room) = bot.room {
            room_names.insert(room.clone());
        }
    }
    for name in crate::rooms::names(state) {
        if !matches!(name.as_str(), "general" | "engineering" | "research") && crate::rooms::valid(&name) {
            room_names.insert(name);
        }
    }
    let rooms = room_names
        .into_iter()
        .map(|name| RoomSpec { name, notice: None })
        .collect();

    Blueprint {
        lambdas,
        policy,
        policy_bounds,
        defaults,
        rooms,
        bots,
    }
}

/// Export the live node's declarative factory resources as a round-trippable
/// `control-factory/v1` blueprint JSON object.
pub(crate) fn export(state: &State) -> Result<Value, &'static str> {
    identity::authorize(&Actor::LocalOperator, Action::Task)?;
    Ok(serde_json::to_value(export_blueprint(state)).expect("exported blueprint encodes"))
}

/// Read-only dry-run plan for `control_factory_apply` (runs without write lock or save).
pub(crate) fn plan_only(state: &State, args: &Value) -> Result<Value, &'static str> {
    identity::authorize(&Actor::LocalOperator, Action::Task)?;
    let prune = args["prune"].as_bool().unwrap_or(false);
    let raw = args.get("blueprint").unwrap_or(args);
    let blueprint: Blueprint = serde_json::from_value(raw.clone()).map_err(|_| "Invalid factory blueprint.")?;
    validate_blueprint_for(state, &blueprint, true, prune).map_err(|_| "Invalid factory blueprint.")?;
    let computed = plan_with_prune(state, &blueprint, true, prune);
    Ok(serde_json::to_value(&computed).expect("plan encodes"))
}

fn destroy_plan(state: &State, blueprint: &Blueprint, dry_run: bool) -> Plan {
    let mut actions = Vec::new();
    for bot in &blueprint.bots {
        let existing = state
            .chats
            .iter()
            .find(|c| c.scheduled_task.as_deref().is_some_and(|t| t.key() == bot.key));
        match existing {
            Some(chat) => actions.push(PlanAction {
                resource: "bot".into(),
                key: bot.key.clone(),
                action: "destroy".into(),
                detail: format!("Stop and unschedule bot '{}' on {}.", bot.title, chat.id),
            }),
            None => actions.push(PlanAction {
                resource: "bot".into(),
                key: bot.key.clone(),
                action: "absent".into(),
                detail: format!("Scheduled bot '{}' is not present.", bot.key),
            }),
        }
    }
    if let Some(defaults) = &blueprint.defaults {
        let clear_pre = defaults.pre_turn.is_some() && state.hooks.default_pre_turn == defaults.pre_turn;
        let clear_post = defaults.post_turn.is_some() && state.hooks.default_post_turn == defaults.post_turn;
        let clear_room = defaults.signal_room.is_some() && state.hooks.signal_room == defaults.signal_room;
        let any = clear_pre || clear_post || clear_room;
        actions.push(PlanAction {
            resource: "defaults".into(),
            key: "hooks".into(),
            action: if any { "clear" } else { "absent" }.into(),
            detail: if any {
                "Clear matching node-wide hook defaults.".into()
            } else {
                "No matching node-wide hook defaults to clear.".into()
            },
        });
    }
    if blueprint.policy.is_some() {
        let present = state.hooks.policy.is_some();
        actions.push(PlanAction {
            resource: "policy".into(),
            key: "node".into(),
            action: if present { "clear" } else { "absent" }.into(),
            detail: if present {
                "Clear active Tier A harness policy.".into()
            } else {
                "No active Tier A harness policy.".into()
            },
        });
    }
    for lambda in &blueprint.lambdas {
        let present = state.hooks.lambdas.contains_key(&lambda.name);
        actions.push(PlanAction {
            resource: "lambda".into(),
            key: lambda.name.clone(),
            action: if present { "delete" } else { "absent" }.into(),
            detail: if present {
                format!("Delete named lambda '{}'.", lambda.name)
            } else {
                format!("Named lambda '{}' is not present.", lambda.name)
            },
        });
    }
    for room in &blueprint.rooms {
        actions.push(PlanAction {
            resource: "room".into(),
            key: room.name.clone(),
            action: "retained".into(),
            detail: format!("Room #{} retained (rooms are append-only).", room.name),
        });
    }
    Plan { dry_run, actions }
}

/// Read-only dry-run plan for `control_factory_destroy` (runs without write lock or save).
pub(crate) fn destroy_plan_only(state: &State, args: &Value) -> Result<Value, &'static str> {
    identity::authorize(&Actor::LocalOperator, Action::Task)?;
    let raw = args.get("blueprint").unwrap_or(args);
    let blueprint: Blueprint = serde_json::from_value(raw.clone()).map_err(|_| "Invalid factory blueprint.")?;
    let computed = destroy_plan(state, &blueprint, true);
    Ok(serde_json::to_value(&computed).expect("destroy plan encodes"))
}

pub(crate) fn destroy(state: &mut State, args: &Value, _tx: Tx) -> Result<(Value, Effects), Cow<'static, str>> {
    identity::authorize(&Actor::LocalOperator, Action::Task).map_err(Cow::Borrowed)?;
    let dry_run = args["dry_run"].as_bool().unwrap_or(false);
    let raw = args.get("blueprint").unwrap_or(args);
    let blueprint: Blueprint =
        serde_json::from_value(raw.clone()).map_err(|err| Cow::Owned(format!("Invalid factory blueprint: {err}")))?;
    let computed = destroy_plan(state, &blueprint, dry_run);
    if dry_run {
        return Ok((
            serde_json::to_value(&computed).expect("destroy plan encodes"),
            Effects::none(),
        ));
    }

    let state_before = state.clone();
    let result: Result<Effects, Cow<'static, str>> = (|| {
        let mut effects = Effects::none();
        // 1. Stop and unschedule declared bots first so lambda bindings are freed.
        for bot in &blueprint.bots {
            let chat_id = state
                .chats
                .iter()
                .find(|c| c.scheduled_task.as_deref().is_some_and(|t| t.key() == bot.key))
                .map(|c| c.id.clone());
            if let Some(chat_id) = chat_id {
                teardown_scheduled_bot(state, &chat_id)?;
                effects = effects.and(Effects::wake());
            }
        }
        // 2. Clear matching node hook defaults.
        if let Some(defaults) = &blueprint.defaults {
            let mut map = serde_json::Map::new();
            if defaults.pre_turn.is_some() && state.hooks.default_pre_turn == defaults.pre_turn {
                map.insert("pre_turn".into(), Value::Null);
            }
            if defaults.post_turn.is_some() && state.hooks.default_post_turn == defaults.post_turn {
                map.insert("post_turn".into(), Value::Null);
            }
            if defaults.signal_room.is_some() && state.hooks.signal_room == defaults.signal_room {
                map.insert("signal_room".into(), Value::Null);
            }
            if !map.is_empty() {
                let (_, e) = crate::hooks::defaults_set(state, &Value::Object(map))?;
                effects = effects.and(e);
            }
        }
        // 3. Clear Tier A policy if declared in the blueprint.
        if blueprint.policy.is_some() && state.hooks.policy.is_some() {
            let (_, e) = crate::hooks::policy_set(state, &json!({"policy": null}))?;
            effects = effects.and(e);
        }
        // 4. Delete declared named lambdas (rolls back if still referenced elsewhere).
        let mut deleted = HashSet::new();
        for lambda in &blueprint.lambdas {
            if deleted.insert(lambda.name.as_str()) && state.hooks.lambdas.contains_key(&lambda.name) {
                let (_, e) = crate::hooks::lambda_set(state, &json!({"name": lambda.name}))?;
                effects = effects.and(e);
            }
        }
        Ok(effects)
    })();

    let effects = match result {
        Ok(effects) => effects,
        Err(err) => {
            *state = state_before;
            return Err(err);
        }
    };

    Ok((
        json!({
            "dry_run": false,
            "destroyed": true,
            "actions": computed.actions,
        }),
        effects,
    ))
}

fn teardown_scheduled_bot(state: &mut State, chat_id: &str) -> Result<(), Cow<'static, str>> {
    if crate::bots::defined(state, chat_id) {
        crate::bots::apply_control(state, chat_id, crate::bots::Control::Stop).map_err(Cow::Borrowed)?;
    }
    if let Some(session) = state.chats.iter_mut().find(|c| c.id == chat_id) {
        session.hooks = None;
        session.scheduled_task = None;
    }
    Ok(())
}

pub(crate) fn propose_worker(
    state: &mut State,
    chat: &str,
    args: &Value,
    mut save: impl FnMut(&mut State) -> std::io::Result<()>,
) -> Result<Value, Cow<'static, str>> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ProposeInput {
        blueprint: Value,
        #[serde(default)]
        summary: Option<String>,
        #[serde(default)]
        dry_run: bool,
    }
    let input: ProposeInput =
        serde_json::from_value(args.clone()).map_err(|err| Cow::Owned(format!("Invalid factory proposal: {err}")))?;
    let blueprint: Blueprint = serde_json::from_value(input.blueprint.clone())
        .map_err(|err| Cow::Owned(format!("Invalid factory blueprint: {err}")))?;
    validate_blueprint_for(state, &blueprint, false, false)?;
    let computed = plan(state, &blueprint, input.dry_run);
    if input.dry_run {
        return Ok(json!({
            "dry_run": true,
            "valid": true,
            "actions": computed.actions,
        }));
    }
    if state.factory_proposals.len() >= MAX_PENDING_PROPOSALS {
        return Err(Cow::Borrowed(
            "Too many pending factory proposals (max 16); wait for operator review.",
        ));
    }
    let summary = input
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Factory blueprint ({} action(s))", computed.actions.len()));
    if summary.chars().count() > MAX_PROPOSAL_SUMMARY_CHARS {
        return Err(Cow::Borrowed("Factory proposal summary exceeds 300 characters."));
    }
    let id = format!("f-{}", crate::ids::stamp());
    let proposal = Proposal {
        id: id.clone(),
        chat: chat.to_owned(),
        summary: summary.clone(),
        blueprint: input.blueprint,
        actions: computed.actions.clone(),
        created_unix: crate::config::unix_seconds(),
    };
    state.factory_proposals.push(proposal);
    if save(state).is_err() {
        state.factory_proposals.retain(|p| p.id != id);
        return Err(Cow::Borrowed("Could not save factory proposal."));
    }
    Ok(json!({
        "ok": true,
        "approval_required": true,
        "proposal_id": id,
        "summary": summary,
        "actions": computed.actions,
        "next": "Operator approves or denies via control_gate_decide (kind=factory) or Control UI."
    }))
}

pub(crate) fn decide_operator(
    state: &mut State,
    request: &str,
    allow: bool,
    tx: Tx,
) -> Result<(Value, Effects), Cow<'static, str>> {
    let pos = state
        .factory_proposals
        .iter()
        .position(|p| p.id == request)
        .ok_or(Cow::Borrowed("Factory proposal not found or already decided."))?;
    let proposal = state.factory_proposals.remove(pos);
    if !allow {
        return Ok((
            json!({
                "ok": true,
                "kind": "factory",
                "request": proposal.id,
                "chat": proposal.chat,
                "decision": "deny",
                "summary": proposal.summary,
            }),
            Effects::none(),
        ));
    }
    match apply_inner(state, &proposal.blueprint, false, false, false, tx) {
        Ok((applied, effects)) => Ok((
            json!({
                "ok": true,
                "kind": "factory",
                "request": proposal.id,
                "chat": proposal.chat,
                "decision": "allow",
                "summary": proposal.summary,
                "applied": applied,
            }),
            effects,
        )),
        Err(err) => {
            state.factory_proposals.insert(pos, proposal);
            Err(err)
        }
    }
}

pub(crate) fn apply(state: &mut State, args: &Value, tx: Tx) -> Result<(Value, Effects), Cow<'static, str>> {
    identity::authorize(&Actor::LocalOperator, Action::Task).map_err(Cow::Borrowed)?;
    let dry_run = args["dry_run"].as_bool().unwrap_or(false);
    let prune = args["prune"].as_bool().unwrap_or(false);
    let raw = args.get("blueprint").unwrap_or(args);
    apply_inner(state, raw, dry_run, prune, true, tx)
}

fn apply_inner(
    state: &mut State,
    raw: &Value,
    dry_run: bool,
    prune: bool,
    allow_secret_headers: bool,
    tx: Tx,
) -> Result<(Value, Effects), Cow<'static, str>> {
    let blueprint: Blueprint =
        serde_json::from_value(raw.clone()).map_err(|err| Cow::Owned(format!("Invalid factory blueprint: {err}")))?;
    validate_blueprint_for(state, &blueprint, allow_secret_headers, prune)?;

    let computed = plan_with_prune(state, &blueprint, dry_run, prune);
    if dry_run {
        return Ok((serde_json::to_value(&computed).expect("plan encodes"), Effects::none()));
    }

    let now = Now(tx.unix_ms());
    let state_before = state.clone();
    let requested_before = state.bots.requested_len();

    let result: Result<Effects, Cow<'static, str>> = (|| {
        let mut effects = Effects::none();
        if prune {
            // Prune unlisted resources BEFORE upserting new lambdas so replacing
            // lambdas when the registry is at MAX_NAMED_LAMBDAS capacity succeeds.
            let wanted_bots: HashSet<&str> = blueprint.bots.iter().map(|b| b.key.as_str()).collect();
            let wanted_lambdas: HashSet<&str> = blueprint.lambdas.iter().map(|l| l.name.as_str()).collect();
            let to_prune: Vec<String> = state
                .chats
                .iter()
                .filter(|c| {
                    c.scheduled_task
                        .as_deref()
                        .is_some_and(|t| !wanted_bots.contains(t.key()))
                })
                .map(|c| c.id.clone())
                .collect();
            for chat_id in to_prune {
                teardown_scheduled_bot(state, &chat_id)?;
                effects = effects.and(Effects::wake());
            }
            // Clear stale hook references on kept scheduled bots that point to unlisted lambdas.
            let kept_bot_ids: Vec<String> = state
                .chats
                .iter()
                .filter(|c| {
                    c.scheduled_task
                        .as_deref()
                        .is_some_and(|t| wanted_bots.contains(t.key()))
                })
                .map(|c| c.id.clone())
                .collect();
            for chat_id in kept_bot_ids {
                let Some(hooks) = state
                    .chats
                    .iter()
                    .find(|c| c.id == chat_id)
                    .and_then(|c| c.hooks.as_ref())
                else {
                    continue;
                };
                let mut clear_bot_hooks = serde_json::Map::new();
                if hooks
                    .pre_turn
                    .as_deref()
                    .is_some_and(|name| !wanted_lambdas.contains(name))
                {
                    clear_bot_hooks.insert("pre_turn".into(), Value::Null);
                }
                if hooks
                    .post_turn
                    .as_deref()
                    .is_some_and(|name| !wanted_lambdas.contains(name))
                {
                    clear_bot_hooks.insert("post_turn".into(), Value::Null);
                }
                if !clear_bot_hooks.is_empty() {
                    clear_bot_hooks.insert("id".into(), json!(chat_id));
                    let (_, e) = crate::hooks::chat_hooks_set(state, &Value::Object(clear_bot_hooks))?;
                    effects = effects.and(e);
                }
            }
            let want_pre = blueprint.defaults.as_ref().and_then(|d| d.pre_turn.as_ref());
            let want_post = blueprint.defaults.as_ref().and_then(|d| d.post_turn.as_ref());
            let want_room = blueprint.defaults.as_ref().and_then(|d| d.signal_room.as_ref());
            let mut clear_map = serde_json::Map::new();
            if state
                .hooks
                .default_pre_turn
                .as_deref()
                .is_some_and(|cur| want_pre.is_none() || !wanted_lambdas.contains(cur))
            {
                clear_map.insert("pre_turn".into(), Value::Null);
            }
            if state
                .hooks
                .default_post_turn
                .as_deref()
                .is_some_and(|cur| want_post.is_none() || !wanted_lambdas.contains(cur))
            {
                clear_map.insert("post_turn".into(), Value::Null);
            }
            if want_room.is_none() && state.hooks.signal_room.is_some() {
                clear_map.insert("signal_room".into(), Value::Null);
            }
            if !clear_map.is_empty() {
                let (_, e) = crate::hooks::defaults_set(state, &Value::Object(clear_map))?;
                effects = effects.and(e);
            }
            if blueprint.policy.is_none() && state.hooks.policy.is_some() {
                let (_, e) = crate::hooks::policy_set(state, &json!({"policy": null}))?;
                effects = effects.and(e);
            }
            let unlisted_lambdas: Vec<String> = state
                .hooks
                .lambdas
                .keys()
                .filter(|name| !wanted_lambdas.contains(name.as_str()))
                .cloned()
                .collect();
            for name in unlisted_lambdas {
                let (_, e) = crate::hooks::lambda_set(state, &json!({"name": name}))?;
                effects = effects.and(e);
            }
        }
        for lambda in &blueprint.lambdas {
            let mut body = json!({
                "name": lambda.name,
                "runtime": lambda.runtime.as_str(),
                "code": lambda.code,
                "description": lambda.description,
            });
            if let Some(t) = lambda.timeout_seconds {
                body["timeout_seconds"] = json!(t);
            }
            if let Some(m) = lambda.memory_mb {
                body["memory_mb"] = json!(m);
            }
            if !lambda.allowed_origins.is_empty() {
                body["allowed_origins"] = json!(lambda.allowed_origins);
            }
            if !lambda.secret_headers.is_empty() {
                body["secret_headers"] =
                    serde_json::to_value(&lambda.secret_headers).map_err(|e| Cow::Owned(e.to_string()))?;
            }
            let (_, e) = crate::hooks::lambda_set(state, &body)?;
            effects = effects.and(e);
        }
        if let Some(bundle) = &blueprint.policy {
            let mut body = json!({
                "policy": serde_json::to_value(bundle).map_err(|e| Cow::Owned(e.to_string()))?,
            });
            if let Some(bounds) = blueprint.policy_bounds.as_ref().or(state.hooks.policy_bounds.as_ref()) {
                body["bounds"] = serde_json::to_value(bounds).map_err(|e| Cow::Owned(e.to_string()))?;
            }
            let (_, e) = crate::hooks::policy_set(state, &body)?;
            effects = effects.and(e);
        }
        if let Some(defaults) = &blueprint.defaults {
            let mut map = serde_json::Map::new();
            if let Some(pre) = &defaults.pre_turn {
                map.insert("pre_turn".into(), json!(pre));
            }
            if let Some(post) = &defaults.post_turn {
                map.insert("post_turn".into(), json!(post));
            }
            if let Some(room) = &defaults.signal_room {
                map.insert("signal_room".into(), json!(room));
            }
            if !map.is_empty() {
                let (_, e) = crate::hooks::defaults_set(state, &Value::Object(map))?;
                effects = effects.and(e);
            }
        }
        let existing_rooms: HashSet<String> = crate::rooms::names(state).into_iter().collect();
        for room in &blueprint.rooms {
            if !existing_rooms.contains(&room.name) {
                let text = room
                    .notice
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("Room initialized by factory blueprint.");
                crate::rooms::tool(state, "control_room_post", &json!({"room": room.name, "message": text}))?;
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
                Some(id) => {
                    let needs_schedule_update = state
                        .chats
                        .iter()
                        .find(|c| c.id == id)
                        .and_then(|c| c.scheduled_task.as_deref())
                        .is_some_and(|t| !crate::bots::scheduled::schedule_matches_spec(t, bot.schedule_spec()));
                    if needs_schedule_update {
                        crate::bots::scheduled::update_schedule_spec_at(state, &id, bot.schedule_spec(), now)?;
                    }
                    id
                }
                None => {
                    let mut spec = json!({
                        "key": bot.key,
                        "title": bot.title,
                        "objective": bot.objective,
                        "context": bot.context,
                        "genes": bot.genes,
                        "priority": bot.priority,
                        "surface_threshold": bot.surface_threshold,
                    });
                    if let Some(mins) = bot.every_minutes {
                        spec["every_minutes"] = json!(mins);
                    }
                    if let Some(daily) = &bot.daily_at {
                        spec["daily_at"] = json!(daily);
                    }
                    if let Some(cron) = &bot.cron {
                        spec["cron"] = json!(cron);
                    }
                    if let Some(tz) = &bot.timezone {
                        spec["timezone"] = json!(tz);
                    }
                    if let Some(policy) = bot.concurrency_policy {
                        spec["concurrency_policy"] = json!(policy.as_str());
                    }
                    if let Some(deadline) = bot.starting_deadline_seconds {
                        spec["starting_deadline_seconds"] = json!(deadline);
                    }
                    if let Some(run_now) = bot.run_now {
                        spec["run_now"] = json!(run_now);
                    }
                    if let Some(offset) = bot.utc_offset_minutes {
                        spec["utc_offset_minutes"] = json!(offset);
                    }
                    if let Some(ws) = &bot.window_start {
                        spec["window_start"] = json!(ws);
                    }
                    if let Some(we) = &bot.window_end {
                        spec["window_end"] = json!(we);
                    }
                    let (created, bot_effects) = crate::bots::scheduled::create_with_offset(
                        state,
                        &spec,
                        tx,
                        bot.utc_offset_minutes.unwrap_or(0),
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
            if let Some(selector) = bot.model.as_deref() {
                let chosen = crate::providers::selection::choose(
                    &state.runtime,
                    crate::accounts::Chooser::Operator,
                    state.runtime.backend,
                    selector,
                )
                .map_err(|e| Cow::Owned(e.to_string()))?;
                crate::providers::selection::admit(&state.runtime, crate::accounts::Chooser::Operator, &chosen)
                    .map_err(|e| Cow::Owned(e.to_string()))?;
                if let Some(session) = state.chats.iter_mut().find(|c| c.id == chat_id) {
                    session.model = Some(chosen);
                }
            }
            if prune || bot.pre_turn.is_some() || bot.post_turn.is_some() {
                let mut hmap = serde_json::Map::new();
                hmap.insert("id".into(), json!(chat_id));
                if prune {
                    hmap.insert("pre_turn".into(), json!(bot.pre_turn));
                    hmap.insert("post_turn".into(), json!(bot.post_turn));
                } else {
                    if let Some(pre) = &bot.pre_turn {
                        hmap.insert("pre_turn".into(), json!(pre));
                    }
                    if let Some(post) = &bot.post_turn {
                        hmap.insert("post_turn".into(), json!(post));
                    }
                }
                let (_, e) = crate::hooks::chat_hooks_set(state, &Value::Object(hmap))?;
                effects = effects.and(e);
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
            *state = state_before;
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

pub(crate) const FACTORY_JSON: crate::Read<(), Blueprint> = crate::Read {
    view: |state, ()| export_blueprint(state),
    render: |blueprint| crate::Reply {
        status: "200 OK",
        mime: "application/json",
        body: serde_json::to_string_pretty(&blueprint).expect("factory blueprint encodes"),
        extra: String::new(),
        policy: control_http::Policy::Embedded,
    },
};

pub(crate) const FACTORY_GRAPH_JSON: crate::Read<String, Graph> = crate::Read {
    view: |state, search| graph_of(state, &search, crate::bots::now_ms()),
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
    sidebar: crate::Sidebar,
    dms: crate::navigation::SidebarDms,
}

pub(crate) const FACTORY_PAGE: crate::Read<(String, crate::Sidebar), FactoryView> = crate::Read {
    view: |state, (search, sidebar)| FactoryView {
        graph: graph_of(state, &search, crate::bots::now_ms()),
        search,
        sidebar,
        dms: crate::navigation::SidebarDms::of(state, ""),
    },
    render: |view| crate::Reply {
        status: "200 OK",
        mime: "text/html; charset=utf-8",
        body: crate::web_assets::with_client(&crate::shell_with_dms(
            "factory",
            &svg::render_page(&view.graph, &view.search),
            view.sidebar,
            &view.dms,
        )),
        extra: String::new(),
        policy: control_http::Policy::Client,
    },
};

#[cfg(test)]
mod tests;
