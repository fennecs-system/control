//! Shared MCP schemas and transport policy. Authorization remains at each broker.
use serde_json::{Value, json};
use std::{io, sync::OnceLock};

pub use crate::application::AttemptRef;
pub use control_context::tool_policy::{Bridge, Route};
use control_effect::spawn::{Spawner, Start};
/// Application state as seen by tool families. Each family defines its own
/// operations trait and implements it for `LocalHost` in its module, where it
/// meets `State`; adding a family only lists its tools below.
pub struct LocalHost<'a>(pub &'a crate::store::Store);
pub struct AttemptCall<'a> {
    pub attempt: AttemptRef<'a>,
    pub host: &'a LocalHost<'a>,
    /// Only for work the call waits on within a deadline (an observation's
    /// probe); other concurrent work leaves as the answer's `starts`.
    pub spawner: &'a Spawner,
    /// The clock reading the call is answered at, taken by the dispatcher.
    pub now: crate::design::UnixSeconds,
}
/// Worker tools bound to one attempt. Calls run without the state lock held.
pub trait AttemptTools: Sync {
    fn definitions(&self) -> Vec<Value>;
    /// Every name the family answers, listed or not (some list only when
    /// the operator enables them): the worker dispatch table is built from it.
    fn names(&self) -> &'static [&'static str];
    #[cfg(test)]
    fn known(&self, name: &str) -> bool {
        self.names().contains(&name)
    }
    fn call(&self, cx: &AttemptCall<'_>, name: &str, args: &Value) -> Answer;
}
/// A family's result and the concurrent work the call asks for, which the
/// dispatcher starts once the reply has left.
pub struct Answer {
    pub result: io::Result<Value>,
    pub starts: Vec<Start>,
}
impl From<io::Result<Value>> for Answer {
    fn from(result: io::Result<Value>) -> Self {
        Self {
            result,
            starts: Vec::new(),
        }
    }
}
static ATTEMPT_TOOLS: [&dyn AttemptTools; 18] = [
    &crate::github::inspection::Tools,
    &crate::compaction::Tools,
    &crate::recovery::Tools,
    &crate::turn_context::Tools,
    &crate::command_jobs::Tools,
    &crate::services::Tools,
    &crate::ports::Tools,
    &crate::bots::Tools,
    &crate::agent_message::Tools,
    &crate::watches::Tools,
    &crate::observe::Tools,
    &crate::packages::Tools,
    &crate::guidance::Tools,
    &crate::scores::Tools,
    &crate::intel::Tools,
    &crate::mcp_chat::AgentTools,
    &crate::inference::Tools,
    &crate::vault_gate::Tools,
];
/// Every family, in registration order.
pub fn attempt_families() -> &'static [&'static dyn AttemptTools] {
    &ATTEMPT_TOOLS
}
#[cfg(test)]
pub fn attempt_tools(name: &str) -> Option<&'static dyn AttemptTools> {
    ATTEMPT_TOOLS.iter().copied().find(|tools| tools.known(name))
}
pub struct Entry {
    pub definition: Value,
    pub route: Route,
    pub checkpoint: bool,
    pub bridge: Bridge,
    pub http: bool,
}
impl Entry {
    pub fn name(&self) -> &str {
        self.definition["name"].as_str().unwrap()
    }
}
fn entry(definition: Value) -> Entry {
    let name = definition["name"].as_str().expect("Tool schema needs a name");
    let policy = control_context::tool_policy::lookup(name).expect("Tool schema needs transport policy");
    Entry {
        definition,
        route: policy.route,
        checkpoint: policy.checkpoint,
        bridge: policy.bridge,
        http: policy.http,
    }
}
fn session_definitions() -> Vec<Value> {
    use crate::bots::scheduled::{CREATE, MANAGE, schema};
    let mut defs = json!({
        "tools": [
            {
                "name": "control_chats_list",
                "description": "List local chats.",
                "inputSchema": {"type": "object", "properties": {
                    "limit": {"type": "integer", "minimum": 1, "maximum": 200},
                    "roots_only": {"type": "boolean"},
                    "status": {"type": "string"}
                }}
            },
            {
                "name": "control_chat_create",
                "description": concat!(
                    "Create a local operator chat with lenses, optional room/design topic and chat or architect-only ",
                    "improve mode. A channel name creates a fresh task thread; an existing full room address ",
                    "explicitly joins that thread."
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "mode": {"type": "string", "enum": ["chat", "improve"]},
                        "room": {"type": "string"},
                        "lens": {"type": "string"},
                        "lenses": {"type": "array", "items": {"type": "string"}},
                        "design_context": {"type": "string"}
                    }
                }
            },
            {
                "name": CREATE,
                "description": "Create a dedicated bot DM for a standing task on a fixed interval (every_minutes) or daily wall-clock time (daily_at). Set run_now to control whether the first occurrence queues immediately (defaults to true for every_minutes, false for daily_at). Reuse the key to retry safely.",
                "inputSchema": schema(CREATE)
            },
            {
                "name": MANAGE,
                "description": "Show, pause, resume or stop a scheduled task by its chat ID. Stopping drops future wakes and lets a running turn finish.",
                "inputSchema": schema(MANAGE)
            },
            {
                "name": "control_chat_lenses",
                "description": concat!(
                    "Set lenses from the library for future messages. ",
                    "Existing runs retain their resolved context."
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {"id": {"type": "string"}, "lenses": {"type": "array", "items": {"type": "string"}}},
                    "required": ["id", "lenses"]
                }
            },
            {
                "name": "control_chat_rename",
                "description": "Rename a chat. Every client shows this name in place of the chat's callsign.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": {"type": "string"},
                        "name": {"type": "string", "minLength": 1, "maxLength": crate::callsigns::MAX_NAME}
                    },
                    "required": ["id", "name"]
                }
            },
            {
                "name": "control_chat_delete",
                "description": concat!(
                    "Delete a non-active chat (and its spawned subagent team by default), removing its runs ",
                    "and reclaiming orphaned workspace/artifact/checkpoint files on disk. Preserves knowledge ",
                    "notes/graph, lenses, personas, packages, settings, credentials, and Docker images."
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": {"type": "string"},
                        "include_children": {"type": "boolean", "default": true}
                    },
                    "required": ["id"],
                    "additionalProperties": false
                },
                "annotations": {"readOnlyHint": false, "destructiveHint": true, "openWorldHint": false}
            },
            {
                "name": "control_state_prune",
                "description": concat!(
                    "Reclaim orphaned run workspaces, artifacts, superseded project checkpoints, recovery snapshots, ",
                    "watches, and history files from disk; optionally delete all finished non-active chats first. ",
                    "Preserves active work, knowledge notes/graph, lenses, personas, packages, settings, and Docker images."
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "delete_finished_chats": {"type": "boolean", "default": false},
                        "dry_run": {"type": "boolean", "default": false}
                    },
                    "additionalProperties": false
                },
                "annotations": {"readOnlyHint": false, "destructiveHint": true, "openWorldHint": false}
            },
            {
                "name": "control_lenses_list",
                "description": "List current declarative lens definitions.",
                "inputSchema": {"type": "object", "properties": {
                    "summary_only": {"type": "boolean", "default": false}
                }}
            },
            {
                "name": "control_chat_persona",
                "description": concat!(
                    "Select a persona (purpose, DNA, standing, default model, behaviours) for a root DM's future ",
                    "messages, or null to clear. Its genes become the DM's DNA; each message captures the current ",
                    "revision. Read-only personas run only as spawned observers."
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {"id": {"type": "string"}, "persona": {"type": ["string", "null"]}},
                    "required": ["id", "persona"]
                }
            },
            {
                "name": "control_personas_list",
                "description": concat!(
                    "List the persona library (current revisions): purpose, DNA, standing, body and behaviours. ",
                    "Personas compose existing pieces and grant nothing."
                ),
                "inputSchema": {"type": "object", "properties": {}}
            },
            {
                "name": "control_persona_read",
                "description": concat!(
                    "Read one persona definition (optionally an earlier revision) with its revision history and ",
                    "standing summary."
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {"id": {"type": "string"}, "revision": {"type": "integer", "minimum": 1}},
                    "required": ["id"]
                }
            },
            {
                "name": "control_lens_read",
                "description": "Read a lens definition and its current revision.",
                "inputSchema": {"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}
            },
            {
                "name": "control_lenses_resolve",
                "description": concat!(
                    "Resolve nested lenses against explicit local ",
                    "document snapshots. Does not grant tool authority."
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {"lenses": {"type": "array", "items": {"type": "string"}}},
                    "required": ["lenses"]
                }
            },
            {
                "name": "control_rooms_list",
                "description": "List collaboration rooms.",
                "inputSchema": {"type": "object", "properties": {}}
            },
            {
                "name": "control_room_read",
                "description": "Read recent room posts and linked chats.",
                "inputSchema": {"type": "object", "properties": {"room": {"type": "string"}}, "required": ["room"]}
            },
            {
                "name": "control_room_post",
                "description": "Post a concise shared update. This does not send a chat prompt or grant authority.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "room": {"type": "string"},
                        "message": {"type": "string", "minLength": 1, "maxLength": 2000}
                    },
                    "required": ["room", "message"]
                }
            },
            {
                "name": "control_chat_read",
                "description": "Read a chat and its run status.",
                "inputSchema": {"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}
            },
            {
                "name": "control_run_scores",
                "description": concat!(
                    "Read the workload score series of a run: the score probes declared anywhere in the chat's team ",
                    "(root chat and descendants), each with its samples (time, trigger, values), plus the team's ",
                    "milestone count. Values are the workload's own claims, not verified by Control."
                ),
                "inputSchema": {"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}
            },
            {
                "name": "control_intel_brief",
                "description": concat!(
                    "Render the Markdown intel brief for the last 24 hours: per team its goal, progress (claims, ",
                    "score probe changes), cost in tokens, observed pathologies and requests waiting on the operator. ",
                    "Omit chat for the whole node. save=true also writes it to intel/brief-DATE.md under the state ",
                    "directory. Read-only over node state."
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {"chat": {"type": "string"}, "save": {"type": "boolean", "default": false}}
                }
            },
            {
                "name": "control_history_search",
                "description": concat!(
                    "Search raw recent chat turns, room posts and claims with multi-word AND matching, ",
                    "phrase bonus and optional kind/scope/time filters. Read-only and zero-I/O."
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "query": {"type": "string", "minLength": 1, "maxLength": 200},
                        "kind": {"type": "string", "enum": ["chat", "room", "claim"]},
                        "scope": {"type": "string"},
                        "since_unix": {"type": "integer", "minimum": 0},
                        "until_unix": {"type": "integer", "minimum": 0},
                        "limit": {"type": "integer", "minimum": 1, "maximum": 50}
                    },
                    "required": ["query"]
                }
            },
            {
                "name": "control_factory_graph",
                "description": concat!(
                    "Project the live node as a factory topology: slot capacity and satisfaction (power), ",
                    "bots and active workers (machines), directed message/room/port/spawn links (belts), ",
                    "and real bottlenecks or pending approvals (signals)."
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "search": {"type": "string", "maxLength": 100}
                    }
                }
            },
            factory_export_definition(),
            factory_apply_definition(),
            factory_destroy_definition(),
            {
                "name": "control_requests_list",
                "description": concat!(
                    "List pending operator decisions across all chats: design questions, bot requests and port ",
                    "approvals, grouped by top-level chat in the same shape as control_chat_read. Decide them in that ",
                    "chat."
                ),
                "inputSchema": {"type": "object", "properties": {}}
            },
            {
                "name": "control_chat_ask",
                "description": concat!(
                    "Ask the operator a decision as a design question: in chat id (an idle operator DM) or else the ",
                    "Decisions DM. It is listed and forwarded like an agent's question, approves nothing and resumes ",
                    "no run. Returns the question ID."
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": {"type": "string"},
                        "question": {"type": "string", "minLength": 1, "maxLength": 1000},
                        "options": {
                            "type": "array",
                            "minItems": 2,
                            "maxItems": 4,
                            "items": {"type": "string", "minLength": 1, "maxLength": 200}
                        },
                        "recommended": {"type": "integer", "minimum": 0, "maximum": 3}
                    },
                    "required": ["question", "options"]
                }
            },
            {
                "name": "control_chat_withdraw",
                "description": concat!(
                    "Withdraw a pending design question the chat MCP caller asked, with an optional short reason; ",
                    "as=operator also withdraws an agent's question for an operator who lets this caller decide ",
                    "questions. It leaves the pending lists and stays in history; a waiting run ends as if cancelled."
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "question_id": {"type": "string"},
                        "reason": {"type": "string", "minLength": 1, "maxLength": 200},
                        "as": {"type": "string", "enum": ["operator"]}
                    },
                    "required": ["question_id"]
                }
            },
            {
                "name": "control_services_list",
                "description": concat!(
                    "List the live persistent services a chat owns; ",
                    "team=true includes every chat spawned from it."
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {"id": {"type": "string"}, "team": {"type": "boolean", "default": false}},
                    "required": ["id"]
                }
            },
            {
                "name": "control_services_stop",
                "description": concat!(
                    "Stop the live persistent services a chat owns (team=true: and every chat spawned from it), or ",
                    "only service_id. The same stop as the services page; ports bound to a stopped service lose ",
                    "authorization."
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": {"type": "string"},
                        "team": {"type": "boolean", "default": false},
                        "service_id": {"type": "string", "maxLength": 128}
                    },
                    "required": ["id"]
                }
            },
            {
                "name": "control_chat_send",
                "description": concat!(
                    "Send as the chat's original actor. Optional mode changes persist; improve requires architect ",
                    "access."
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "mode": {"type": "string", "enum": ["chat", "improve"]},
                        "id": {"type": "string"},
                        "message": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": control_context::limits::CHAT_MESSAGE_CHARS
                        }
                    },
                    "required": ["id", "message"]
                }
            },
            {
                "name": "control_models_list",
                "description": concat!(
                    "List configured hosted models, registered local endpoints, the active default, ",
                    "and pinned local model presets."
                ),
                "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
            },
            {
                "name": "control_models_default",
                "description": "Select the default backend and model for new chats and spawned agents.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "backend": {"type": "string", "minLength": 1, "maxLength": 64},
                        "model": {"type": "string", "minLength": 1, "maxLength": 100}
                    },
                    "required": ["backend", "model"],
                    "additionalProperties": false
                }
            },
            {
                "name": "control_gates_list",
                "description": concat!(
                    "List all pending operator approval gates across the node (grants, local model deployments, ",
                    "design questions, folders, ports, bots, knowledge proposals, and factory blueprint proposals)."
                ),
                "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
            }
        ]
    })["tools"]
        .as_array()
        .unwrap()
        .clone();
    defs.extend(crate::programs::definitions());
    defs
}
fn factory_export_definition() -> Value {
    json!({
        "name": "control_factory_export",
        "description": concat!(
            "Export the live node's declarative factory resources (named lambdas, Tier A policy/policy_bounds, ",
            "node hook defaults, custom/referenced rooms, and scheduled bots) as a round-trippable ",
            "control-factory/v1 blueprint JSON object. Vault secret values are never exported."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {}
        }
    })
}
fn factory_apply_definition() -> Value {
    json!({
        "name": "control_factory_apply",
        "description": concat!(
            "Plan or idempotently apply a declarative factory blueprint of named lambdas (including allowed_origins ",
            "and operator-only secret_headers), Tier A policy/policy_bounds, node hook defaults, rooms, and ",
            "scheduled bots (every_minutes or daily_at, window_start/window_end, model, pre_turn/post_turn, ",
            "priority, surface_threshold). Pass dry_run=true to preview and prune=true to remove unlisted ",
            "factory resources."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "dry_run": {"type": "boolean", "default": false},
                "prune": {"type": "boolean", "default": false},
                "blueprint": {
                    "type": "object",
                    "properties": {
                        "lambdas": {"type": "array", "items": {"type": "object"}},
                        "policy": {"type": "object"},
                        "policy_bounds": {"type": "object"},
                        "defaults": {"type": "object"},
                        "rooms": {"type": "array", "items": {"type": "object"}},
                        "bots": {"type": "array", "items": {"type": "object"}}
                    }
                }
            },
            "required": ["blueprint"]
        }
    })
}
fn factory_destroy_definition() -> Value {
    json!({
        "name": "control_factory_destroy",
        "description": concat!(
            "Plan or atomically tear down the factory resources declared in a control-factory/v1 blueprint ",
            "(stops and unschedules declared bots, clears matching hook defaults and Tier A policy, and deletes ",
            "declared named lambdas when unreferenced elsewhere; rooms are append-only and retained). Pass ",
            "dry_run=true to preview."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "dry_run": {"type": "boolean", "default": false},
                "blueprint": {
                    "type": "object",
                    "properties": {
                        "lambdas": {"type": "array", "items": {"type": "object"}},
                        "policy": {"type": "object"},
                        "policy_bounds": {"type": "object"},
                        "defaults": {"type": "object"},
                        "rooms": {"type": "array", "items": {"type": "object"}},
                        "bots": {"type": "array", "items": {"type": "object"}}
                    }
                }
            },
            "required": ["blueprint"]
        }
    })
}
pub fn entries() -> &'static [Entry] {
    static CATALOG: OnceLock<Vec<Entry>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let mut entries: Vec<_> = session_definitions()
            .into_iter()
            .map(|definition| {
                let mut registered = entry(definition);
                registered.definition["annotations"]["readOnlyHint"] = json!(!registered.checkpoint);
                registered
            })
            .collect();
        entries.push(entry(crate::projects::definition(false)));
        entries.extend(crate::knowledge_tools::definitions().into_iter().map(entry));
        entries.push(entry(crate::github::definition()));
        entries.push(entry(crate::github::inspection::definition(true)));
        entries.push(entry(crate::github::operations::definition(true)));
        entries.extend(crate::toolbox::operator_definitions().into_iter().map(entry));
        entries.extend(crate::artifacts::definitions().into_iter().map(entry));
        entries.extend(crate::packages::definitions().into_iter().map(entry));
        entries.extend(crate::operator_integrations::definitions().into_iter().map(entry));
        entries.extend(crate::operator_tools::definitions().into_iter().map(entry));
        entries.push(entry(browser_definition()));
        let mut names = std::collections::HashSet::new();
        assert!(
            entries.iter().all(|entry| names.insert(entry.name().to_owned())),
            "Duplicate tool registration"
        );
        entries
    })
}
pub fn lookup(name: &str) -> Option<&'static Entry> {
    entries().iter().find(|e| e.name() == name)
}
pub fn checkpoint(name: &str) -> bool {
    lookup(name).is_some_and(|e| e.checkpoint)
}
pub fn http_definitions() -> Vec<Value> {
    entries()
        .iter()
        .filter(|e| e.http)
        .map(|e| e.definition.clone())
        .collect()
}
pub fn local_definitions() -> Vec<Value> {
    entries()
        .iter()
        .filter(|e| matches!(e.bridge, Bridge::Local | Bridge::Forward))
        .map(|e| e.definition.clone())
        .collect()
}
pub fn bridge_read(name: &str) -> bool {
    lookup(name).is_some_and(|e| e.bridge == Bridge::Read)
}
pub fn bridge_forward(name: &str) -> bool {
    lookup(name).is_some_and(|e| matches!(e.bridge, Bridge::Read | Bridge::Forward))
}
pub fn worker_definitions(improve: bool) -> Vec<Value> {
    let mut tools = entries()
        .iter()
        .filter(|e| e.route == Route::Toolbox)
        .map(|e| {
            if e.name() == crate::lambdas::TOOL_NAME {
                crate::lambdas::definition()
            } else {
                e.definition.clone()
            }
        })
        .collect::<Vec<_>>();
    tools.push(crate::design::definition());
    tools.extend(crate::knowledge_tools::worker_definitions());
    tools.push(crate::web_access::definition());
    tools.extend(crate::google_tools::definitions());
    tools.extend(crate::channel_tools::definitions());
    tools.push(crate::web_access::capture_definition());
    tools.push(crate::projects::definition(true));
    tools.extend(crate::previews::definitions());
    if improve {
        tools.push(crate::github::definition());
    }
    tools.push(crate::delegation::definition());
    tools.push(crate::spawning::definition());
    tools.extend(crate::spawning::management_definitions());
    tools.extend(
        ATTEMPT_TOOLS
            .iter()
            .flat_map(|tools| tools.definitions())
            .filter(|definition| {
                improve
                    || !matches!(
                        definition["name"].as_str(),
                        Some("control_github_read" | "control_github_write")
                    )
            }),
    );
    tools.push(crate::delegated_results::definition());
    tools.push(crate::operator_tools::usage_stats_definition());
    tools.push(crate::factory::propose_definition());
    tools
}
fn browser_definition() -> Value {
    json!({
        "name": "control_browser_capture",
        "description": concat!(
            "Render a self-contained HTML preview inside the configured root using offline Nix Firefox. Returns a PNG ",
            "artifact. No network or host browser profile. Requires the pinned browser image."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "input": {"type": "string"},
                "width": {"type": "integer", "minimum": 240, "maximum": 2560},
                "height": {"type": "integer", "minimum": 240, "maximum": 2560}
            },
            "required": ["input"],
            "additionalProperties": false
        },
        "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
    })
}
#[cfg(test)]
mod tests;
