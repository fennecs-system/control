//! Canonical operator control-plane MCP primitives that bridge the web UI /
//! CLI / external-harness gaps and eliminate HTML-form backdoors in
//! `control-client::Hive`.
//!
//! Every read tool here runs through `session_http::reads` (lock-free snapshot
//! read); every write tool validates inputs and persists through the store's
//! save/checkpoint path.
use crate::State;
use crate::application::effects::Effects;
use crate::store::{Save, Store};
use control_effect::spawn::{Spawner, Start};
use control_knowledge::{
    EdgeKind, Kind, Note,
    graph::{Graph, StaleReason},
};
use serde_json::{Value, json};
use std::io;

/// Tool schemas registered into the operator `/mcp` catalogue (never added to
/// worker prompt policies).
pub(crate) fn definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "control_gate_decide",
            "description": concat!(
                "Decide an operator approval gate (port, folder, knowledge proposal, bot request, grant, or ",
                "design question) over MCP without submitting HTML forms or slash-command strings."
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": {"type": "string", "enum": ["port", "folder", "knowledge", "bot", "grant", "question", "factory"]},
                    "decision": {"type": "string", "enum": ["allow", "deny", "approve", "dismiss", "accept", "reject"]},
                    "chat": {"type": "string", "maxLength": 128},
                    "request": {"type": "string", "maxLength": 160},
                    "loopback": {"type": "boolean", "default": false},
                    "seconds": {"type": "integer", "minimum": -1, "maximum": 86400},
                    "answer": {"type": "string", "maxLength": 4000}
                },
                "required": ["kind"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
        }),
        json!({
            "name": "control_accounts_list",
            "description": "List cooling and rate-limited provider accounts and held runs.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        }),
        json!({
            "name": "control_accounts_clear",
            "description": "Clear a provider account's cooldown so its held turns can start.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "provider": {"type": "string", "minLength": 1, "maxLength": 64},
                    "account": {"type": "string", "minLength": 1, "maxLength": 64}
                },
                "required": ["provider", "account"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
        }),
        json!({
            "name": "control_bots_list",
            "description": "List all defined bots with their status, priority, surface threshold, budget, and subscriptions.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        }),
        json!({
            "name": "control_bot_manage",
            "description": "Control a bot: pause, resume, stop, run_now, or adjust priority (opportunistic|normal|immediate) or surface threshold (0-100).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "minLength": 1, "maxLength": 128},
                    "action": {"type": "string", "enum": ["pause", "resume", "stop", "run_now", "priority", "threshold"]},
                    "value": {"type": "string", "maxLength": 64}
                },
                "required": ["id", "action"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
        }),
        json!({
            "name": "control_room_claims",
            "description": "List claims (active, blocked, done, abandoned) in a room.",
            "inputSchema": {
                "type": "object",
                "properties": {"room": {"type": "string", "minLength": 1, "maxLength": 128}},
                "required": ["room"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        }),
        json!({
            "name": "control_room_claim_release",
            "description": "Release a room claim whose owner can no longer act, checked against its exact revision.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "room": {"type": "string", "minLength": 1, "maxLength": 128},
                    "key": {"type": "string", "minLength": 1, "maxLength": 128},
                    "revision": {"type": "integer", "minimum": 1}
                },
                "required": ["room", "key", "revision"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
        }),
        json!({
            "name": "control_room_plan",
            "description": "Read the dependency DAG plan and ready/blocked claim frontier for a room.",
            "inputSchema": {
                "type": "object",
                "properties": {"room": {"type": "string", "minLength": 1, "maxLength": 128}},
                "required": ["room"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        }),
        json!({
            "name": "control_knowledge_graph",
            "description": "Return the knowledge graph as structured JSON: nodes, resolved directed typed edges, unresolved links/relations, and orphan notes.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        }),
        json!({
            "name": "control_knowledge_neighbors",
            "description": "Traverse the knowledge graph via bounded BFS (depth 1-3) from a target note, returning the root node, discovered neighbors, and connecting directed typed edges (both outgoing and incoming).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {"type": "string", "minLength": 1, "maxLength": 512},
                    "depth": {"type": "integer", "minimum": 1, "maximum": 3, "default": 1},
                    "kinds": {
                        "type": "array",
                        "items": {
                            "type": "string",
                            "enum": ["link", "supersedes", "depends_on", "contradicts", "verified_by", "applies_to"]
                        },
                        "maxItems": 6
                    }
                },
                "required": ["target"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        }),
        json!({
            "name": "control_knowledge_subgraph",
            "description": "Extract a bounded induced subgraph (up to 100 nodes) expanding from one or more seed notes, returning all selected nodes and directed typed edges among them.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "seeds": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 100,
                        "items": {"type": "string", "minLength": 1, "maxLength": 512}
                    },
                    "max_nodes": {"type": "integer", "minimum": 1, "maximum": 100, "default": 25}
                },
                "required": ["seeds"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        }),
        json!({
            "name": "control_knowledge_stale",
            "description": "Return a deterministic staleness report of knowledge notes that are superseded, involved in contradictions, or carry unresolved wikilinks or typed frontmatter targets.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        }),
        json!({
            "name": "control_knowledge_save",
            "description": "Create or update a knowledge note directly as the operator (base_revision required when updating an existing note).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": {"type": "string", "minLength": 1, "maxLength": 80},
                    "body": {"type": "string", "maxLength": crate::knowledge::BODY_CHARS},
                    "description": {"type": "string", "maxLength": 300},
                    "type": {"type": "string", "enum": ["user", "feedback", "project", "reference"]},
                    "folder": {"type": "string", "maxLength": 240},
                    "base_revision": {"type": "integer", "minimum": 1}
                },
                "required": ["name", "body"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
        }),
        json!({
            "name": "control_runs_list",
            "description": "List recent runs across the node, optionally filtered by chat ID or status.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "chat": {"type": "string", "maxLength": 128},
                    "status": {"type": "string", "maxLength": 32},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 200}
                },
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        }),
        json!({
            "name": "control_run_cancel",
            "description": "Cancel a chat's active run, a specific run ID, or the whole spawned team (`scope: \"all\"`).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "minLength": 1, "maxLength": 128},
                    "scope": {"type": "string", "maxLength": 128}
                },
                "required": ["id"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
        }),
        json!({
            "name": "control_run_retry",
            "description": "Re-queue a failed, cancelled, or interrupted run by its run ID.",
            "inputSchema": {
                "type": "object",
                "properties": {"id": {"type": "string", "minLength": 1, "maxLength": 128}},
                "required": ["id"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
        }),
        json!({
            "name": "control_limits_read",
            "description": "Read the node's active execution and hive scheduling limits.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        }),
        json!({
            "name": "control_limits_set",
            "description": "Update live node scheduling limits (validated against hard safety bounds).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "max_parallel_runs": {"type": "integer", "minimum": 1, "maximum": crate::scheduler::MAX_PARALLEL},
                    "max_agents_per_root": {"type": "integer", "minimum": 1, "maximum": 65536},
                    "max_pending_agent_intents": {"type": "integer", "minimum": 1, "maximum": 65536},
                    "max_advisors_per_root": {"type": "integer", "minimum": 0, "maximum": 64},
                    "local_agent_steps": {"type": "integer", "minimum": 1, "maximum": 256},
                    "operator_notices_per_hour": {"type": "integer", "minimum": 0, "maximum": 120}
                },
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
        }),
        usage_stats_definition(),
        json!({
            "name": "control_chat_model",
            "description": "Select the model (e.g. claude:sonnet or codex:gpt-6.1-sol) for a chat's future turns, or null to reset to the node default. Active attempts keep their captured model.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "minLength": 1, "maxLength": 128},
                    "model": {"type": ["string", "null"], "maxLength": 128}
                },
                "required": ["id", "model"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
        }),
        json!({
            "name": "control_channels_bindings",
            "description": "List configured external channel bindings across messaging adapters, optionally filtered by adapter name.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "adapter": {"type": "string", "minLength": 1, "maxLength": 64}
                },
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        }),
        json!({
            "name": "control_channel_bind",
            "description": "Create or update an explicit external channel binding (post_only, mention_only, or respond_all), optionally linked to a specific Control chat or bot DM.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "adapter": {"type": "string", "minLength": 1, "maxLength": 64, "default": "discord"},
                    "channel_id": {"type": "string", "minLength": 1, "maxLength": 64},
                    "mode": {"type": "string", "enum": ["post_only", "mention_only", "respond_all"]},
                    "chat_id": {"type": ["string", "null"], "maxLength": 100},
                    "label": {"type": ["string", "null"], "maxLength": 64},
                    "allowed_senders": {
                        "type": "array",
                        "maxItems": control_protocol::channel::MAX_ALLOWED_SENDERS,
                        "items": {"type": "string", "minLength": 1, "maxLength": 64}
                    }
                },
                "required": ["channel_id", "mode"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
        }),
        json!({
            "name": "control_channel_unbind",
            "description": "Remove an explicit external channel binding from a messaging adapter.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "adapter": {"type": "string", "minLength": 1, "maxLength": 64, "default": "discord"},
                    "channel_id": {"type": "string", "minLength": 1, "maxLength": 64}
                },
                "required": ["channel_id"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
        }),
        json!({
            "name": "control_policy_get",
            "description": "Read the active verified in-process harness policy bundle (Control eBPF), safety bounds, and invariant verification status.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        }),
        json!({
            "name": "control_policy_set",
            "description": "Install a verified loop-free PolicyBundle (checked against all 5 TCB safety invariants before admission) or pass policy=null to clear.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "policy": {"type": ["object", "null"]},
                    "bounds": {"type": ["object", "null"]}
                },
                "required": ["policy"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
        }),
        json!({
            "name": "control_hooks_list",
            "description": "List registered named hook lambdas and per-chat pre_turn/post_turn hook bindings.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        }),
        json!({
            "name": "control_hooks_lambda_set",
            "description": "Register or update a named reusable hook lambda, or pass code=null to remove an unbound lambda.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": {"type": "string", "minLength": 1, "maxLength": 64},
                    "runtime": {"type": "string", "enum": ["sh", "python", "node", "rust"]},
                    "code": {"type": ["string", "null"], "maxLength": crate::lambdas::MAX_CODE_BYTES},
                    "timeout_seconds": {"type": "integer", "minimum": crate::lambdas::MIN_TIMEOUT_SECONDS},
                    "memory_mb": {"type": "integer", "minimum": crate::lambdas::MIN_SCRIPT_MEMORY_MB},
                    "description": {"type": "string", "maxLength": crate::hooks::MAX_DESCRIPTION_CHARS},
                    "allowed_origins": {
                        "type": "array",
                        "items": {"type": "string", "maxLength": 256},
                        "maxItems": crate::lambdas::MAX_ALLOWED_ORIGINS,
                        "description": "Public HTTP(S) origins this named lambda may reach via the host HTTP broker ($CONTROL_HTTP_DIR=/run/control-http)."
                    },
                    "secret_headers": {
                        "type": "array",
                        "maxItems": crate::lambdas::MAX_SECRET_HEADERS,
                        "items": {
                            "type": "object",
                            "properties": {
                                "origin": {"type": "string", "maxLength": 256},
                                "header": {"type": "string", "minLength": 1, "maxLength": 64},
                                "secret": {"type": "string", "minLength": 1, "maxLength": 128},
                                "prefix": {"type": "string", "maxLength": 64}
                            },
                            "required": ["origin", "header", "secret"],
                            "additionalProperties": false
                        },
                        "description": "Host-injected vault secret headers bound to exact allowed origins (never exposed to models or containers)."
                    }
                },
                "required": ["name"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
        }),
        json!({
            "name": "control_chat_hooks",
            "description": "Bind or clear named pre_turn and/or post_turn lambdas on a chat or bot DM.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "minLength": 1, "maxLength": 128},
                    "pre_turn": {"type": ["string", "null"], "maxLength": 64},
                    "post_turn": {"type": ["string", "null"], "maxLength": 64}
                },
                "required": ["id"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
        }),
        json!({
            "name": "control_hooks_defaults",
            "description": "Set or clear node-wide default pre_turn/post_turn hook lambdas and optional signal_room (whose latest posts are passed into PreTurnInput.signals).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "pre_turn": {"type": ["string", "null"], "maxLength": 64},
                    "post_turn": {"type": ["string", "null"], "maxLength": 64},
                    "signal_room": {"type": ["string", "null"], "maxLength": 128}
                },
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
        }),
    ]
}

pub(crate) fn usage_stats_definition() -> Value {
    json!({
        "name": "control_usage_stats",
        "description": "Aggregate token usage, attempt outcomes, and elapsed time by provider, model, account, and chat over a time window (1h, 24h, 7d, 30d, or all).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "window": {"type": "string", "enum": ["1h", "24h", "7d", "30d", "all"], "default": "all"},
                "chat": {"type": "string", "maxLength": 128},
                "provider": {"type": "string", "maxLength": 64}
            },
            "additionalProperties": false
        },
        "annotations": {"readOnlyHint": true, "openWorldHint": false}
    })
}

// ---------------------------------------------------------------------------
// Read projections (called via ReadTool under lock-free Snapshot reads)
// ---------------------------------------------------------------------------

pub(crate) fn accounts_list(state: &State) -> Value {
    let notes = crate::providers::accounts::notes(&state.runtime, crate::providers::accounts::now());
    serde_json::to_value(notes).expect("account notes serialize")
}

pub(crate) fn bots_list(state: &State) -> Value {
    let supervisor = state.bots.supervisor();
    let now = control_effect::machine::Now(crate::bots::now_ms());
    let bots: Vec<Value> = supervisor
        .definitions()
        .map(|def| {
            let chat_id = def.chat.0.as_str();
            let title = crate::callsigns::name_or_id(&state.chats, chat_id);
            let status = match supervisor.status(&def.bot) {
                Some(control_bot::Status::WaitingTurn) => "running",
                Some(control_bot::Status::Paused) => "paused",
                Some(control_bot::Status::Stopping) => "stopping",
                Some(control_bot::Status::Ready) => "ready",
                None => "stopped",
            };
            let next_runs_unix: Vec<u64> = supervisor
                .next_runs(&def.bot, now, 5)
                .into_iter()
                .map(|ms| ms / 1000)
                .collect();
            let skipped = supervisor.skipped_occurrences(&def.bot);
            let mut item = json!({
                "id": chat_id,
                "title": title,
                "kind": state.bots.kind(chat_id),
                "status": status,
                "schedule": crate::bots::schedule_summary(state, chat_id, def),
                "next_wake_unix": supervisor.timer_deadline(&def.bot).map(|ms| ms / 1000),
                "next_runs_unix": next_runs_unix,
                "definition_revision": supervisor.definition_revision(&def.bot),
                "priority": format!("{:?}", def.priority).to_lowercase(),
                "surface_threshold": def.surface_threshold,
                "turns_in_window": supervisor.turns_in_window(&def.bot, now),
                "turns_per_window": def.budget.turns_per_window,
                "budget_exhausted": supervisor.budget_exhausted(&def.bot),
                "sources": def.sources.len(),
                "pending": supervisor.pending_count(&def.bot),
            });
            if let Some(occ) = supervisor.last_occurrence(&def.bot) {
                item["last_occurrence"] = json!(occ);
            }
            if !skipped.is_empty() {
                item["skipped_occurrences"] = json!(skipped);
            }
            item
        })
        .collect();
    json!({
        "count": bots.len(),
        "requested": state.bots.requested_len(),
        "bots": bots,
    })
}

pub(crate) fn room_claims(state: &State, arguments: &Value) -> Result<Value, &'static str> {
    let room = arguments["room"].as_str().map(str::trim).unwrap_or("");
    if !crate::rooms::valid(room) {
        return Err("Invalid room address.");
    }
    let claims = crate::rooms::claims::listed(state, room);
    Ok(json!({
        "room": room,
        "count": claims.len(),
        "claims": claims,
    }))
}

pub(crate) fn room_plan(state: &State, arguments: &Value) -> Result<Value, &'static str> {
    let room = arguments["room"].as_str().map(str::trim).unwrap_or("");
    if !crate::rooms::valid(room) {
        return Err("Invalid room address.");
    }
    Ok(crate::rooms::plan::plan(state, room))
}

fn knowledge_node_json(state: &State, graph: &Graph, at: usize) -> Value {
    let doc = &state.documents[at];
    let note = Note::parse(&doc.body);
    json!({
        "id": doc.id,
        "title": doc.title,
        "type": note.kind.map(Kind::as_str),
        "description": note.description,
        "folder": doc.folder,
        "revision": doc.revision,
        "updated": doc.saved_at,
        "out_links": graph.out_degree(at),
        "backlinks": graph.in_degree(at),
    })
}

fn resolve_knowledge_target(state: &State, graph: &Graph, raw: &str) -> Option<usize> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let id_candidate = trimmed.strip_prefix("document:").unwrap_or(trimmed);
    if let Some(at) = state.documents.iter().position(|doc| doc.id == id_candidate) {
        return Some(at);
    }
    if let Some((folder, leaf)) = trimmed.rsplit_once('/') {
        let at = graph.resolve(leaf)?;
        let doc = &state.documents[at];
        let actual_folder = doc
            .folder
            .as_deref()
            .unwrap_or_else(|| crate::knowledge::folders::kind_path(Note::parse(&doc.body).kind));
        return (actual_folder == folder).then_some(at);
    }
    graph.resolve(trimmed)
}

pub(crate) fn knowledge_graph(state: &State) -> Value {
    let entries = crate::knowledge::entries(&state.documents);
    let graph = Graph::of(&entries);
    let nodes: Vec<Value> = (0..state.documents.len())
        .map(|at| knowledge_node_json(state, &graph, at))
        .collect();
    let edges: Vec<Value> = graph
        .edges()
        .iter()
        .map(|edge| {
            json!({
                "from": state.documents[edge.from].id,
                "to": state.documents[edge.to].id,
                "kind": edge.kind,
            })
        })
        .collect();
    let unresolved: Vec<Value> = graph
        .unresolved()
        .iter()
        .map(|missing| {
            json!({
                "from": state.documents[missing.from].id,
                "target": missing.target.as_str(),
                "kind": missing.kind,
            })
        })
        .collect();
    let orphans: Vec<String> = (0..state.documents.len())
        .filter(|&at| graph.is_orphan(at))
        .map(|at| state.documents[at].id.clone())
        .collect();

    json!({
        "node_count": nodes.len(),
        "edge_count": edges.len(),
        "nodes": nodes,
        "edges": edges,
        "unresolved": unresolved,
        "orphans": orphans,
    })
}

pub(crate) fn knowledge_neighbors(state: &State, arguments: &Value) -> Result<Value, &'static str> {
    let target = arguments["target"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= 512)
        .ok_or("Missing or invalid target note.")?;
    let depth = match arguments.get("depth") {
        None | Some(Value::Null) => 1usize,
        Some(v) => v
            .as_u64()
            .ok_or("Depth must be a positive integer.")?
            .min(usize::MAX as u64) as usize,
    };
    let kinds: Option<Vec<EdgeKind>> = match arguments.get("kinds") {
        None | Some(Value::Null) => None,
        Some(Value::Array(items)) => {
            if items.len() > EdgeKind::ALL.len() {
                return Err("Too many edge kinds.");
            }
            let mut parsed = Vec::with_capacity(items.len());
            for item in items {
                let text = item.as_str().ok_or("Edge kind must be a string.")?;
                let kind = EdgeKind::parse(text).ok_or(
                    "Unknown edge kind. Use link, supersedes, depends_on, contradicts, verified_by, or applies_to.",
                )?;
                if !parsed.contains(&kind) {
                    parsed.push(kind);
                }
            }
            Some(parsed)
        }
        Some(_) => return Err("kinds must be an array of edge kind names."),
    };

    let entries = crate::knowledge::entries(&state.documents);
    let graph = Graph::of(&entries);
    let root = resolve_knowledge_target(state, &graph, target).ok_or("Knowledge note not found.")?;
    let neighborhood = graph
        .neighbors_at(root, depth, kinds.as_deref())
        .ok_or("Knowledge note not found.")?;

    let root_node = knowledge_node_json(state, &graph, neighborhood.root);
    let nodes: Vec<Value> = neighborhood
        .nodes
        .iter()
        .map(|node| {
            let mut item = knowledge_node_json(state, &graph, node.index);
            item["distance"] = json!(node.distance);
            item
        })
        .collect();
    let edges: Vec<Value> = neighborhood
        .edges
        .iter()
        .map(|edge| {
            json!({
                "from": state.documents[edge.from].id,
                "to": state.documents[edge.to].id,
                "kind": edge.kind,
            })
        })
        .collect();

    Ok(json!({
        "root": root_node,
        "depth": neighborhood.depth,
        "kinds": kinds,
        "node_count": nodes.len(),
        "edge_count": edges.len(),
        "nodes": nodes,
        "edges": edges,
    }))
}

pub(crate) fn knowledge_subgraph(state: &State, arguments: &Value) -> Result<Value, &'static str> {
    let raw_seeds = arguments
        .get("seeds")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty() && items.len() <= 100)
        .ok_or("Provide 1 to 100 seed notes.")?;
    let mut seed_texts = Vec::with_capacity(raw_seeds.len());
    for item in raw_seeds {
        let seed = item
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.chars().count() <= 512)
            .ok_or("Each seed must be a non-empty note name or ID.")?;
        seed_texts.push(seed);
    }
    let max_nodes = match arguments.get("max_nodes") {
        None | Some(Value::Null) => 25usize,
        Some(v) => v
            .as_u64()
            .ok_or("max_nodes must be a positive integer.")?
            .min(usize::MAX as u64) as usize,
    };

    let entries = crate::knowledge::entries(&state.documents);
    let graph = Graph::of(&entries);
    let mut resolved = Vec::new();
    let mut missing = Vec::new();
    for seed in seed_texts {
        match resolve_knowledge_target(state, &graph, seed) {
            Some(at) => resolved.push(at),
            None => missing.push(seed.to_owned()),
        }
    }
    let sub = graph.subgraph_at(&resolved, max_nodes, missing);
    let seeds: Vec<&str> = sub.seeds.iter().map(|&at| state.documents[at].id.as_str()).collect();
    let nodes: Vec<Value> = sub
        .nodes
        .iter()
        .map(|&at| knowledge_node_json(state, &graph, at))
        .collect();
    let edges: Vec<Value> = sub
        .edges
        .iter()
        .map(|edge| {
            json!({
                "from": state.documents[edge.from].id,
                "to": state.documents[edge.to].id,
                "kind": edge.kind,
            })
        })
        .collect();

    Ok(json!({
        "seeds": seeds,
        "missing_seeds": sub.missing_seeds,
        "max_nodes": sub.max_nodes,
        "truncated": sub.truncated,
        "node_count": nodes.len(),
        "edge_count": edges.len(),
        "nodes": nodes,
        "edges": edges,
    }))
}

pub(crate) fn knowledge_stale(state: &State) -> Value {
    let entries = crate::knowledge::entries(&state.documents);
    let graph = Graph::of(&entries);
    let report = graph.stale();
    let notes: Vec<Value> = report
        .notes
        .iter()
        .map(|item| {
            let doc = &state.documents[item.index];
            let note = Note::parse(&doc.body);
            let reasons: Vec<Value> = item
                .reasons
                .iter()
                .map(|reason| match reason {
                    StaleReason::Superseded { by } => json!({
                        "kind": "superseded",
                        "by_id": state.documents[*by].id,
                        "by_title": state.documents[*by].title,
                    }),
                    StaleReason::Contradiction { other, outgoing } => json!({
                        "kind": "contradiction",
                        "direction": if *outgoing { "outgoing" } else { "incoming" },
                        "other_id": state.documents[*other].id,
                        "other_title": state.documents[*other].title,
                    }),
                    StaleReason::UnresolvedTarget { edge_kind, target } => json!({
                        "kind": "unresolved_target",
                        "edge_kind": edge_kind,
                        "target": target.as_str(),
                    }),
                })
                .collect();
            json!({
                "id": doc.id,
                "title": doc.title,
                "type": note.kind.map(Kind::as_str),
                "folder": doc.folder,
                "revision": doc.revision,
                "updated": doc.saved_at,
                "reasons": reasons,
            })
        })
        .collect();

    json!({
        "stale_count": notes.len(),
        "total_notes": state.documents.len(),
        "notes": notes,
    })
}

pub(crate) fn runs_list(state: &State, arguments: &Value) -> Result<Value, &'static str> {
    let chat = arguments["chat"].as_str().filter(|s| !s.is_empty());
    let status = arguments["status"].as_str().filter(|s| !s.is_empty());
    let limit = arguments["limit"]
        .as_u64()
        .map(|n| n.clamp(1, 200) as usize)
        .unwrap_or(30);
    let runs: Vec<Value> = state
        .runtime
        .runs
        .iter()
        .rev()
        .filter(|run| chat.is_none_or(|id| run.chat_id.as_deref() == Some(id)))
        .filter(|run| status.is_none_or(|want| run.status.as_str().eq_ignore_ascii_case(want)))
        .take(limit)
        .map(|run| {
            let last = run.attempts.last();
            json!({
                "id": run.id().as_str(),
                "chat_id": run.chat_id,
                "status": run.status.as_str(),
                "backend": run.target.backend.id(),
                "model": run.target.model,
                "attempts": run.attempts.len(),
                "objective": run.objective.chars().take(160).collect::<String>(),
                "tokens": last.and_then(|a| a.tokens).map(|t| json!({
                    "input": t.input_tokens,
                    "cached_input": t.cached_input_tokens,
                    "output": t.output_tokens,
                })),
            })
        })
        .collect();
    Ok(json!({
        "count": runs.len(),
        "total": state.runtime.runs.len(),
        "runs": runs,
    }))
}

pub(crate) fn limits_read(state: &State) -> Value {
    serde_json::to_value(&state.runtime.execution).expect("execution limits serialize")
}

pub(crate) fn usage_stats(state: &State, arguments: &Value) -> Result<Value, &'static str> {
    crate::usage::stats_json(state, arguments, crate::config::unix_seconds())
}

pub(crate) fn known_adapter(name: &str) -> bool {
    control_protocol::channel::known_adapter(name)
}

pub(crate) fn channels_bindings(arguments: &Value) -> Result<Value, &'static str> {
    channels_bindings_with(arguments, control_protocol::channel::all_settings)
}

pub(crate) fn channels_bindings_with(
    arguments: &Value,
    load_all: impl FnOnce() -> std::collections::BTreeMap<String, control_protocol::channel::Settings>,
) -> Result<Value, &'static str> {
    let map = arguments.as_object().ok_or("Expected a JSON object.")?;
    if !map.keys().all(|k| k == "adapter") {
        return Err("Unexpected parameter for control_channels_bindings; only adapter is accepted.");
    }
    let filter = match map.get("adapter") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || !known_adapter(trimmed) {
                return Err("Unknown messaging adapter.");
            }
            Some(trimmed)
        }
        Some(_) => return Err("Expected adapter to be a string."),
    };
    let all = load_all();
    let mut adapters = Vec::new();
    let mut flat = Vec::new();
    for (name, title) in control_protocol::channel::ADAPTERS {
        if filter.is_some_and(|want| want != *name) {
            continue;
        }
        let settings = all.get(*name).cloned().unwrap_or_default();
        for binding in &settings.bindings {
            flat.push(json!({
                "adapter": *name,
                "channel_id": binding.channel_id,
                "mode": binding.mode.as_str(),
                "chat_id": binding.chat_id,
                "label": binding.label,
                "allowed_senders": binding.allowed_senders,
            }));
        }
        adapters.push(json!({
            "adapter": *name,
            "title": *title,
            "enabled": settings.enabled,
            "prefix": settings.prefix,
            "needs_guild_intents": settings.needs_guild_intents(),
            "bindings": settings.bindings,
        }));
    }
    Ok(json!({
        "adapters": adapters,
        "bindings": flat,
        "count": flat.len(),
    }))
}

// ---------------------------------------------------------------------------
// Write operations
// ---------------------------------------------------------------------------

/// Unlocked entry point for `control.gate.decide` (needed because port and
/// folder approvals perform I/O or spawn background import tasks outside the
/// state lock).
pub(crate) fn gate_decide_unlocked(
    shared: &Store,
    spawner: &Spawner,
    arguments: &Value,
    effects: &mut Vec<Start>,
) -> Result<Value, String> {
    gate_decide_with_save(shared, spawner, arguments, effects, crate::storage::submit)
}

fn gate_decide_with_save(
    shared: &Store,
    spawner: &Spawner,
    arguments: &Value,
    effects: &mut Vec<Start>,
    save: fn(&mut State, crate::store::Staging) -> io::Result<crate::storage::Saving>,
) -> Result<Value, String> {
    let kind = arguments["kind"].as_str().ok_or("Missing gate kind.")?;
    match kind {
        "port" => {
            let request = arguments["request"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("Missing port request ID.")?;
            let chat = arguments["chat"].as_str().filter(|id| crate::chat::valid_id(id));
            let decision = arguments["decision"].as_str().unwrap_or("");
            let allow = match decision {
                "allow" | "approve" => true,
                "deny" | "reject" | "dismiss" => false,
                _ => return Err("Port decision must be allow or deny.".into()),
            };
            let loopback = arguments["loopback"].as_bool().unwrap_or(false);
            let seconds = arguments["seconds"].as_i64().unwrap_or(-1);
            crate::ports::decide_operator(shared, spawner, chat, request, allow, loopback, seconds, save)
                .map_err(|e| e.to_string())?;
            Ok(json!({
                "ok": true,
                "kind": "port",
                "request": request,
                "decision": if allow { "allow" } else { "deny" },
            }))
        }
        "folder" => {
            let chat = arguments["chat"]
                .as_str()
                .filter(|id| crate::chat::valid_id(id))
                .ok_or("Missing or invalid chat ID.")?;
            let request = arguments["request"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("Missing folder request ID.")?;
            let decision = arguments["decision"].as_str().unwrap_or("");
            match decision {
                "approve" | "allow" => {
                    let deferred = crate::projects::approve_operator(shared, chat, request, save, effects)
                        .map_err(|e| e.to_string())?;
                    let mut reply = json!({
                        "ok": true,
                        "kind": "folder",
                        "chat": chat,
                        "request": request,
                        "decision": "approve",
                    });
                    if deferred {
                        reply["deferred"] = json!(true);
                        reply["message"] = json!("Approved · mounting after current turn");
                    }
                    Ok(reply)
                }
                "dismiss" | "deny" | "reject" => {
                    let message =
                        crate::projects::dismiss_operator(shared, chat, request, save).map_err(|e| e.to_string())?;
                    Ok(json!({
                        "ok": true,
                        "kind": "folder",
                        "chat": chat,
                        "request": request,
                        "decision": "dismiss",
                        "message": message,
                    }))
                }
                _ => Err("Folder decision must be approve or dismiss.".into()),
            }
        }
        "knowledge" => {
            let request = arguments["request"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("Missing knowledge proposal ID.")?;
            let decision = match arguments["decision"].as_str().unwrap_or("") {
                "accept" | "allow" | "approve" => crate::collective::ProposalStatus::Accepted,
                "reject" | "deny" | "dismiss" => crate::collective::ProposalStatus::Rejected,
                _ => return Err("Knowledge decision must be accept or reject.".into()),
            };
            let index = request
                .strip_prefix("claim:")
                .unwrap_or(request)
                .trim()
                .parse::<usize>()
                .map_err(|_| crate::knowledge_tools::STALE.to_owned())?;
            shared
                .staged_with(
                    |state, stage| {
                        crate::knowledge_tools::review_proposal(
                            state,
                            index,
                            decision.clone(),
                            crate::config::unix_seconds(),
                            |s| stage.save(s),
                        )
                        .map_err(io::Error::other)
                    },
                    save,
                )
                .map_err(|_| "Control state is unavailable.".to_owned())?
                .wait()
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
            Ok(json!({
                "ok": true,
                "kind": "knowledge",
                "request": request,
                "decision": decision.as_str(),
            }))
        }
        "bot" => {
            let chat = arguments["chat"]
                .as_str()
                .filter(|id| crate::chat::valid_id(id))
                .ok_or("Missing or invalid chat ID.")?;
            let request = arguments["request"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("Missing request ID.")?;
            let allow = match arguments["decision"].as_str().unwrap_or("") {
                "allow" | "approve" | "accept" => true,
                "deny" | "reject" | "dismiss" => false,
                _ => return Err("Decision must be allow or deny.".into()),
            };
            let message =
                crate::bots::decide_operator(shared, request, allow, chat, save).map_err(|e| e.into_owned())?;
            Ok(json!({
                "ok": true,
                "kind": "bot",
                "chat": chat,
                "request": request,
                "decision": if allow { "allow" } else { "deny" },
                "message": message,
            }))
        }
        "grant" => {
            let chat = arguments["chat"]
                .as_str()
                .filter(|id| crate::chat::valid_id(id))
                .ok_or("Missing or invalid chat ID.")?;
            let request = arguments["request"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("Missing request ID.")?;
            let allow = match arguments["decision"].as_str().unwrap_or("") {
                "allow" | "approve" | "accept" => true,
                "deny" | "reject" | "dismiss" => false,
                _ => return Err("Decision must be allow or deny.".into()),
            };
            let lease = match arguments.get("seconds") {
                None | Some(Value::Null) => None,
                Some(value) if allow => {
                    let seconds = value
                        .as_i64()
                        .ok_or("Expected integer lease seconds (-1 for standing, or 1–3600).")?;
                    Some(crate::web_access::Lease::from_seconds(seconds)?)
                }
                Some(_) => return Err("Lease seconds only applies when allowing a grant.".into()),
            };
            let verdict = if allow { "allow" } else { "deny" };
            let transcript_text = match (allow, lease) {
                (true, Some(crate::web_access::Lease::Standing)) => format!("/grant allow {request} standing"),
                _ => format!("/grant {verdict} {request}"),
            };
            let (reply, detail) = shared
                .staged_with(
                    |state, mut stage| {
                        let grant_chat = state
                            .grants
                            .waiting()
                            .find(|pending| pending.id.0 == request)
                            .map(|pending| pending.chat.0.as_str());
                        let targets = [chat].into_iter().chain(grant_chat).collect();
                        let checkpoint = crate::chat::Checkpoint::capture(state, &targets);
                        let grants_before = state.grants.clone();
                        match crate::chat::decide_grant_in_chat(
                            state,
                            chat,
                            request,
                            allow,
                            lease,
                            &transcript_text,
                            crate::config::unix_seconds(),
                        ) {
                            Ok((reply, wake)) => {
                                if stage.save_then(state, wake).is_err() {
                                    checkpoint.restore(state);
                                    state.grants = grants_before;
                                    return Err(io::Error::other("Could not save decision."));
                                }
                                let detail = crate::chat::detail(state, chat).map_err(io::Error::other)?;
                                Ok((reply, detail))
                            }
                            Err(err) => {
                                checkpoint.restore(state);
                                state.grants = grants_before;
                                Err(io::Error::other(err))
                            }
                        }
                    },
                    save,
                )
                .map_err(|_| "Control state is unavailable.".to_owned())?
                .wait()
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
            Ok(json!({
                "ok": true,
                "kind": "grant",
                "chat": chat,
                "request": request,
                "decision": verdict,
                "message": reply,
                "detail": detail,
            }))
        }
        "question" => {
            let chat = arguments["chat"]
                .as_str()
                .filter(|id| crate::chat::valid_id(id))
                .ok_or("Missing or invalid chat ID.")?;
            let request = arguments["request"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("Missing request ID.")?;
            let answer = arguments["answer"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("Missing answer for design question.")?;
            let detail = shared
                .staged_with(
                    |state, mut stage| {
                        let tx = crate::store::legacy_tx();
                        let targets = [chat].into_iter().collect();
                        let checkpoint = crate::chat::Checkpoint::capture(state, &targets);
                        match crate::design::answer_queued(state, chat, Some(request), answer, "mcp", tx) {
                            Ok(wake) => {
                                if stage.save_then(state, wake).is_err() {
                                    checkpoint.restore(state);
                                    return Err(io::Error::other("Could not save decision."));
                                }
                                crate::chat::detail(state, chat).map_err(io::Error::other)
                            }
                            Err(err) => {
                                checkpoint.restore(state);
                                Err(io::Error::other(err))
                            }
                        }
                    },
                    save,
                )
                .map_err(|_| "Control state is unavailable.".to_owned())?
                .wait()
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
            Ok(json!({
                "ok": true,
                "kind": "question",
                "chat": chat,
                "request": request,
                "detail": detail,
            }))
        }
        "factory" => {
            let request = arguments["request"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("Missing factory proposal ID.")?;
            let allow = match arguments["decision"].as_str().unwrap_or("") {
                "allow" | "approve" | "accept" => true,
                "deny" | "reject" | "dismiss" => false,
                _ => return Err("Decision must be allow or deny.".into()),
            };
            let reply = shared
                .staged_with(
                    |state, mut stage| {
                        let tx = crate::store::legacy_tx();
                        let before = state.clone();
                        match crate::factory::decide_operator(state, request, allow, tx) {
                            Ok((value, wake)) => {
                                if stage.save_then(state, wake).is_err() {
                                    *state = before;
                                    return Err(io::Error::other("Could not save factory decision."));
                                }
                                Ok(value)
                            }
                            Err(err) => {
                                *state = before;
                                Err(io::Error::other(err.into_owned()))
                            }
                        }
                    },
                    save,
                )
                .map_err(|_| "Control state is unavailable.".to_owned())?
                .wait()
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
            Ok(reply)
        }
        _ => Err("Unknown gate kind.".into()),
    }
}

pub(crate) fn accounts_clear(state: &mut State, arguments: &Value) -> Result<Value, &'static str> {
    let provider = arguments["provider"].as_str().ok_or("Missing provider.")?;
    let account = arguments["account"].as_str().ok_or("Missing account.")?;
    crate::providers::clear_account_named(&mut state.runtime, provider, account)?;
    Ok(json!({
        "ok": true,
        "provider": provider,
        "account": account,
    }))
}

pub(crate) fn bot_manage(state: &mut State, arguments: &Value) -> Result<(Value, Effects), &'static str> {
    let id = arguments["id"]
        .as_str()
        .filter(|id| crate::chat::valid_id(id))
        .ok_or("Missing or invalid chat ID.")?;
    let action = arguments["action"].as_str().ok_or("Missing bot action.")?;
    let control = match action {
        "pause" => crate::bots::Control::Pause,
        "resume" => crate::bots::Control::Resume,
        "stop" => crate::bots::Control::Stop,
        "run_now" => crate::bots::Control::RunNow,
        "priority" => {
            let value = arguments["value"].as_str().ok_or("Missing priority value.")?;
            crate::bots::Control::Priority(crate::bots::Control::parse_priority(value)?)
        }
        "threshold" => {
            let value = arguments["value"].as_str().ok_or("Missing threshold value.")?;
            crate::bots::Control::Threshold(crate::bots::Control::parse_threshold(value)?)
        }
        _ => return Err("Unsupported bot action."),
    };
    let message = crate::bots::apply_control(state, id, control)?;
    let effects = if matches!(control, crate::bots::Control::RunNow | crate::bots::Control::Resume) {
        Effects::wake()
    } else {
        Effects::none()
    };
    Ok((
        json!({
            "ok": true,
            "id": id,
            "action": action,
            "message": message,
        }),
        effects,
    ))
}

pub(crate) fn room_claim_release(state: &mut State, arguments: &Value) -> Result<(Value, Effects), &'static str> {
    let room = arguments["room"].as_str().map(str::trim).unwrap_or("");
    if !crate::rooms::valid(room) {
        return Err("Invalid room address.");
    }
    let key = arguments["key"].as_str().map(str::trim).unwrap_or("");
    if !crate::rooms::claims::valid_key(key) {
        return Err("Invalid claim key.");
    }
    let revision = arguments["revision"].as_u64().ok_or("Missing claim revision.")?;
    let resolved = crate::rooms::claims::operator_release(state, room, key, revision)?;
    crate::bots::claim_resolved(state, &resolved);
    Ok((
        json!({
            "ok": true,
            "room": resolved.room,
            "key": resolved.key,
            "revision": resolved.revision,
            "outcome": "released",
        }),
        Effects::none(),
    ))
}

pub(crate) fn knowledge_save(state: &mut State, arguments: &Value) -> Result<(Value, Effects), &'static str> {
    let name = arguments["name"].as_str().ok_or("Missing note name.")?;
    let raw_body = arguments["body"].as_str().ok_or("Missing note body.")?;
    let description = arguments["description"].as_str().filter(|d| !d.trim().is_empty());
    if description.is_some_and(|d| d.chars().count() > 300) {
        return Err("Keep a description within 300 characters.");
    }
    let kind = arguments["type"]
        .as_str()
        .map(|k| Kind::parse(k).ok_or("type is user, feedback, project or reference"))
        .transpose()?;
    let body = if description.is_none() && kind.is_none() {
        raw_body.to_owned()
    } else if Note::parse(raw_body).front_matter {
        return Err("Give description and type in the body's front matter or as fields, not both.");
    } else {
        control_knowledge::note::compose(description, kind, raw_body)
    };
    let base_revision = arguments["base_revision"].as_u64();
    let mut change = crate::knowledge::plan_note(&state.documents, name, body, base_revision)?;
    if let Some(folder) = arguments["folder"].as_str() {
        change.folder = crate::knowledge::folders::selected(folder)?;
    }
    let new_id = format!("doc-{}", crate::ids::stamp());
    let now = crate::config::unix_seconds();
    let (position, doc) = crate::knowledge::admit_note(&state.documents, &change, new_id, now)?;
    let out = json!({
        "ok": true,
        "id": doc.id,
        "title": doc.title,
        "revision": doc.revision,
        "folder": doc.folder,
    });
    match position {
        Some(at) => state.documents[at] = doc.into(),
        None => state.documents.push(doc.into()),
    }
    Ok((out, Effects::none()))
}

pub(crate) fn run_cancel(
    state: &mut State,
    arguments: &Value,
) -> Result<(Value, Effects), std::borrow::Cow<'static, str>> {
    let id = arguments["id"]
        .as_str()
        .filter(|id| crate::chat::valid_id(id))
        .ok_or("Missing or invalid chat ID.")?;
    let scope = arguments["scope"].as_str().unwrap_or("");
    let command = crate::application::cancel::Scope::parse(scope).command();
    let tx = crate::store::legacy_tx();
    let effects = crate::chat::send_applied(state, &json!({"id": id, "message": command}), tx)?;
    let detail = crate::chat::detail(state, id)?;
    Ok((
        json!({
            "ok": true,
            "id": id,
            "command": command,
            "detail": detail,
        }),
        effects,
    ))
}

pub(crate) fn run_retry(state: &mut State, arguments: &Value) -> Result<(Value, Effects), &'static str> {
    let id = arguments["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("Missing run ID.")?;
    if !state.runtime.runs.iter().any(|r| r.id().as_str() == id) {
        return Err("Run not found.");
    }
    state.runtime.retry(id);
    Ok((
        json!({
            "ok": true,
            "id": id,
        }),
        Effects::wake(),
    ))
}

pub(crate) fn limits_set(state: &mut State, arguments: &Value) -> Result<(Value, Effects), &'static str> {
    let mut updated = state.runtime.execution.clone();
    if let Some(v) = arguments["max_parallel_runs"].as_u64() {
        updated.max_parallel_runs = v as usize;
    }
    if let Some(v) = arguments["max_agents_per_root"].as_u64() {
        updated.max_agents_per_root = v as usize;
    }
    if let Some(v) = arguments["max_pending_agent_intents"].as_u64() {
        updated.max_pending_agent_intents = v as usize;
    }
    if let Some(v) = arguments["max_advisors_per_root"].as_u64() {
        updated.max_advisors_per_root = v as usize;
    }
    if let Some(v) = arguments["local_agent_steps"].as_u64() {
        updated.local_agent_steps = v as usize;
    }
    if let Some(v) = arguments["operator_notices_per_hour"].as_u64() {
        updated.operator_notices_per_hour = v as usize;
    }
    let validated = updated.validate().map_err(|_| "Invalid scheduling limit value.")?;
    state.runtime.execution = validated.clone();
    Ok((
        serde_json::to_value(validated).expect("limits serialize"),
        Effects::wake(),
    ))
}

pub(crate) fn chat_model(
    state: &mut State,
    arguments: &Value,
) -> Result<(Value, Effects), std::borrow::Cow<'static, str>> {
    let map = arguments
        .as_object()
        .ok_or("Expected an object with id and model (string or null).")?;
    if !map.keys().all(|k| matches!(k.as_str(), "id" | "model")) {
        return Err("Unexpected parameter for control_chat_model; only id and model are accepted.".into());
    }
    let id = map
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| crate::chat::valid_id(id))
        .ok_or("Invalid chat ID.")?;
    let selector = match map.get("model") {
        None => return Err("Specify a model selector (e.g. claude:sonnet), or null to reset to default.".into()),
        Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => return Err("Expected model to be a selector string or null.".into()),
    };
    let State { chats, runtime, .. } = state;
    let session = chats.iter_mut().find(|c| c.id == id).ok_or("Chat not found.")?;
    let update = crate::providers::selection::set_chat_model(session, runtime, selector)?;
    session.revision = session.revision.saturating_add(1);
    Ok((
        json!({
            "ok": true,
            "id": id,
            "model": update.chosen.as_ref().map(ToString::to_string),
            "effective": {
                "backend": update.effective.backend.id(),
                "model": update.effective.model,
                "selector": update.effective.to_string(),
                "default": update.chosen.is_none(),
            },
        }),
        Effects::none(),
    ))
}

pub(crate) fn channel_bind(state: &State, arguments: &Value) -> Result<Value, &'static str> {
    channel_bind_with(
        arguments,
        |chat_id| state.chats.iter().any(|c| c.id == chat_id),
        control_protocol::channel::settings,
        control_protocol::channel::save_settings,
    )
}

pub(crate) fn channel_bind_unlocked(shared: &Store, arguments: &Value) -> Result<Value, &'static str> {
    channel_bind_with(
        arguments,
        |chat_id| {
            shared
                .read(|state| state.chats.iter().any(|c| c.id == chat_id))
                .unwrap_or(false)
        },
        control_protocol::channel::settings,
        control_protocol::channel::save_settings,
    )
}

pub(crate) fn channel_bind_with(
    arguments: &Value,
    chat_exists: impl FnOnce(&str) -> bool,
    load: impl FnOnce(&str) -> control_protocol::channel::Settings,
    save: impl FnOnce(&str, control_protocol::channel::Settings) -> Result<(), &'static str>,
) -> Result<Value, &'static str> {
    let map = arguments.as_object().ok_or("Expected a JSON object.")?;
    if !map.keys().all(|k| {
        matches!(
            k.as_str(),
            "adapter" | "channel_id" | "mode" | "chat_id" | "label" | "allowed_senders"
        )
    }) {
        return Err("Unexpected parameter for control_channel_bind.");
    }
    let adapter = match map.get("adapter") {
        None | Some(Value::Null) => "discord",
        Some(Value::String(s)) => s.trim(),
        Some(_) => return Err("Expected adapter to be a string."),
    };
    if !known_adapter(adapter) {
        return Err("Unknown messaging adapter.");
    }
    let channel_id = map
        .get("channel_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .ok_or("Missing channel_id.")?;
    let mode_raw = map.get("mode").and_then(Value::as_str).ok_or("Missing binding mode.")?;
    let mode = control_protocol::channel::BindingMode::parse(mode_raw)
        .ok_or("Mode must be post_only, mention_only, or respond_all.")?;
    let chat_id = match map.get("chat_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                if !crate::chat::valid_id(trimmed) {
                    return Err("Invalid chat ID.");
                }
                if !chat_exists(trimmed) {
                    return Err("Chat not found.");
                }
                Some(trimmed.to_owned())
            }
        }
        Some(_) => return Err("Expected chat_id to be a string or null."),
    };
    let label = match map.get("label") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }
        Some(_) => return Err("Expected label to be a string or null."),
    };
    let allowed_senders = match map.get("allowed_senders") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(|s| s.trim().to_owned())
                    .ok_or("Expected allowed_senders entries to be strings.")
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err("Expected allowed_senders to be an array of strings."),
    };
    let binding = control_protocol::channel::ChannelBinding {
        channel_id: channel_id.to_owned(),
        mode,
        chat_id,
        label,
        allowed_senders,
    };
    let mut settings = load(adapter);
    settings.upsert_binding(binding.clone())?;
    let needs_guild_intents = settings.needs_guild_intents();
    let count = settings.bindings.len();
    save(adapter, settings)?;
    Ok(json!({
        "ok": true,
        "adapter": adapter,
        "binding": binding,
        "needs_guild_intents": needs_guild_intents,
        "count": count,
    }))
}

pub(crate) fn channel_unbind(arguments: &Value) -> Result<Value, &'static str> {
    channel_unbind_with(
        arguments,
        control_protocol::channel::settings,
        control_protocol::channel::save_settings,
    )
}

pub(crate) fn channel_unbind_with(
    arguments: &Value,
    load: impl FnOnce(&str) -> control_protocol::channel::Settings,
    save: impl FnOnce(&str, control_protocol::channel::Settings) -> Result<(), &'static str>,
) -> Result<Value, &'static str> {
    let map = arguments.as_object().ok_or("Expected a JSON object.")?;
    if !map.keys().all(|k| matches!(k.as_str(), "adapter" | "channel_id")) {
        return Err("Unexpected parameter for control_channel_unbind.");
    }
    let adapter = match map.get("adapter") {
        None | Some(Value::Null) => "discord",
        Some(Value::String(s)) => s.trim(),
        Some(_) => return Err("Expected adapter to be a string."),
    };
    if !known_adapter(adapter) {
        return Err("Unknown messaging adapter.");
    }
    let channel_id = map
        .get("channel_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| control_protocol::channel::ChannelBinding::valid_channel_id(id))
        .ok_or("Missing or invalid channel_id.")?;
    let mut settings = load(adapter);
    let removed = settings.remove_binding(channel_id);
    let needs_guild_intents = settings.needs_guild_intents();
    let count = settings.bindings.len();
    if removed {
        save(adapter, settings)?;
    }
    Ok(json!({
        "ok": true,
        "adapter": adapter,
        "channel_id": channel_id,
        "removed": removed,
        "needs_guild_intents": needs_guild_intents,
        "count": count,
    }))
}

#[cfg(test)]
mod tests;
