//! Local model presets, gated conversational deployment, and unified model/gate views.
//! Presets come from `hosting/inference-presets.tsv` so the web Models page,
//! Nix inference launcher, operator MCP, and worker MCP share one table.
use crate::grants::Access;
use crate::store::Store;
use crate::tool_registry::{Answer, AttemptCall, AttemptTools};
use control_grants::{Asked, Chat, RequestId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashMap, io, process::Command, sync::OnceLock};

const PRESETS_TSV: &str = include_str!("../hosting/inference-presets.tsv");

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preset {
    pub id: String,
    pub name: String,
    pub repo: String,
    pub commit: String,
    pub file: String,
    pub sha256: String,
    pub bytes: u64,
    pub context_tokens: u32,
    pub port: u16,
}

impl Preset {
    pub fn size_gb(&self) -> f64 {
        self.bytes as f64 / 1e9
    }
    pub fn revision(&self) -> String {
        format!("{} sha256:{}", self.file, self.sha256)
    }
    pub fn url(&self, port: u16) -> String {
        format!("http://127.0.0.1:{port}/v1")
    }
}

/// Every pinned local model preset, parsed once from `hosting/inference-presets.tsv`.
pub fn presets() -> &'static [Preset] {
    static PRESETS: OnceLock<Vec<Preset>> = OnceLock::new();
    PRESETS.get_or_init(|| {
        PRESETS_TSV
            .lines()
            .filter_map(|line| {
                let fields: Vec<_> = line.split('\t').collect();
                let [id, name, repo, commit, file, sha256, bytes, context, port] = fields.as_slice() else {
                    return None;
                };
                Some(Preset {
                    id: (*id).to_owned(),
                    name: (*name).to_owned(),
                    repo: (*repo).to_owned(),
                    commit: (*commit).to_owned(),
                    file: (*file).to_owned(),
                    sha256: (*sha256).to_owned(),
                    bytes: bytes.parse().expect("preset download size"),
                    context_tokens: context.parse().expect("preset context size"),
                    port: port.parse().expect("preset listener port"),
                })
            })
            .collect()
    })
}

/// Resolves a preset by exact ID, exact name, or unambiguous word match (e.g. "inkling").
pub fn find(query: &str) -> Option<&'static Preset> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let all = presets();
    if let Some(exact) = all
        .iter()
        .find(|p| p.id.eq_ignore_ascii_case(&lower) || p.name.eq_ignore_ascii_case(&lower))
    {
        return Some(exact);
    }
    let tokens: Vec<_> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return None;
    }
    let mut matches = all.iter().filter(|p| {
        let hay = format!("{} {}", p.id, p.name).to_ascii_lowercase();
        tokens.iter().all(|token| hay.contains(token))
    });
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

pub fn validate_alias(alias: &str) -> Result<(), &'static str> {
    if alias.is_empty()
        || alias.len() > 64
        || !alias.as_bytes()[0].is_ascii_alphanumeric()
        || !alias
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
    {
        return Err(
            "Alias must start with a letter or digit and use 1-64 letters, digits, dots, colons, dashes or underscores.",
        );
    }
    Ok(())
}

/// What a local model deployment gate approves and the host runner executes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeploySpec {
    pub preset: String,
    pub alias: String,
    pub port: u16,
    #[serde(default)]
    pub set_default: bool,
}

impl DeploySpec {
    pub fn resolve(
        preset_query: &str,
        alias: Option<&str>,
        port: Option<u16>,
        set_default: bool,
    ) -> Result<(Self, &'static Preset), String> {
        let preset = find(preset_query).ok_or_else(|| {
            let names = presets()
                .iter()
                .map(|p| format!("{} ({})", p.id, p.name))
                .collect::<Vec<_>>()
                .join(", ");
            format!("Unknown local model preset '{preset_query}'. Available presets: {names}.")
        })?;
        let alias = alias.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&preset.id);
        validate_alias(alias).map_err(str::to_owned)?;
        let port = port.unwrap_or(preset.port);
        if port < 1024 {
            return Err("Choose a loopback port of at least 1024.".into());
        }
        Ok((
            Self {
                preset: preset.id.clone(),
                alias: alias.to_owned(),
                port,
                set_default,
            },
            preset,
        ))
    }
}

/// Builds the exact validated endpoint record a preset serves on loopback.
pub fn endpoint_for(preset: &Preset, alias: &str, port: u16) -> crate::model_calls::Endpoint {
    crate::model_calls::Endpoint {
        id: alias.to_owned(),
        model: alias.to_owned(),
        url: preset.url(port),
        revision: preset.revision(),
        cli: None,
        limits: control_ai::model::Limits {
            context_tokens: preset.context_tokens,
            output_tokens: 1024,
            input_bytes: 28000,
            output_bytes: 8192,
        },
        timeout_seconds: 1800,
        tools: true,
        thinking: Default::default(),
    }
}

/// Pluggable host inference runner so production lifts into Nix/launchd/Docker
/// while tests run completely offline without touching the host.
pub trait Runner: Send + Sync {
    fn deploy(&self, spec: &DeploySpec) -> io::Result<String>;
}

pub struct HostRunner;

impl Runner for HostRunner {
    fn deploy(&self, spec: &DeploySpec) -> io::Result<String> {
        let root = crate::config::source_root()?;
        let output = Command::new("nix")
            .current_dir(&root)
            .args([
                "run",
                ".#inference",
                "--",
                "--preset",
                &spec.preset,
                "--alias",
                &spec.alias,
                "--port",
                &spec.port.to_string(),
            ])
            .output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            let detail = stderr.trim();
            let detail = if detail.is_empty() { stdout.trim() } else { detail };
            return Err(io::Error::other(format!(
                "Local model launcher failed: {}",
                detail.chars().take(400).collect::<String>()
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }
}

/// Registers a pinned preset endpoint in `runtime` through the same validation
/// and save path as the Models form, optionally selecting it as the default.
pub(crate) fn register_preset(
    runtime: &mut crate::runtime::Runtime,
    spec: &DeploySpec,
    mut save: impl FnMut(&crate::runtime::Runtime) -> io::Result<()>,
) -> Result<crate::model_calls::Endpoint, &'static str> {
    let preset = find(&spec.preset).ok_or("Unknown local model preset.")?;
    let endpoint = endpoint_for(preset, &spec.alias, spec.port);
    let exists = runtime.compaction.models.iter().any(|m| m.id == spec.alias);
    let mut fields = HashMap::from([
        ("action".into(), if exists { "text-edit" } else { "text-add" }.into()),
        ("adapter".into(), "endpoint".into()),
        ("id".into(), endpoint.id.clone()),
        ("model".into(), endpoint.model.clone()),
        ("url".into(), endpoint.url.clone()),
        ("revision".into(), endpoint.revision.clone()),
        ("context_tokens".into(), endpoint.limits.context_tokens.to_string()),
        ("output_tokens".into(), endpoint.limits.output_tokens.to_string()),
        ("input_bytes".into(), endpoint.limits.input_bytes.to_string()),
        ("output_bytes".into(), endpoint.limits.output_bytes.to_string()),
        ("timeout_seconds".into(), endpoint.timeout_seconds.to_string()),
        ("tools".into(), "on".into()),
    ]);
    crate::providers::save_with(runtime, &fields, &mut save)?;
    if spec.set_default {
        fields.clear();
        fields.insert("action".into(), "select".into());
        fields.insert("provider".into(), crate::backend::Backend::Local.id().into());
        fields.insert("model".into(), spec.alias.clone());
        crate::providers::save_with(runtime, &fields, &mut save)?;
    }
    Ok(endpoint)
}

/// Runs a host deployment outside the state lock, saves `model.json` outside
/// the state lock, then commits the in-memory runtime update and durable DM
/// outcome notice under a staged state transaction.
pub(crate) fn deploy_and_register(store: &Store, runner: &dyn Runner, chat_id: &str, spec: &DeploySpec) {
    match runner.deploy(spec) {
        Ok(_) => {
            let saved_file = store
                .read(|state| state.runtime.clone())
                .ok()
                .map(|mut copy| register_preset(&mut copy, spec, crate::providers::save_settings));
            match saved_file {
                Some(Ok(endpoint)) => {
                    let note = format!(
                        "Deployed local model {} on {} (select as local:{}){}.",
                        spec.preset,
                        endpoint.url,
                        endpoint.id,
                        if spec.set_default { " and set as default" } else { "" }
                    );
                    commit_deploy_outcome(store, chat_id, Some(spec), &note);
                }
                Some(Err(error)) => {
                    let note = format!(
                        "Started local model {}, but could not register it in model.json: {error}",
                        spec.preset
                    );
                    commit_deploy_outcome(store, chat_id, None, &note);
                }
                None => {}
            }
        }
        Err(error) => {
            let note = format!("Local model deployment for {} failed: {error}", spec.preset);
            commit_deploy_outcome(store, chat_id, None, &note);
        }
    }
    crate::live_updates::notify();
}

fn commit_deploy_outcome(store: &Store, chat_id: &str, registered: Option<&DeploySpec>, reply: &str) {
    let staged = store.staged(|state, stage| {
        let prev_runtime = registered.map(|_| state.runtime.clone());
        if let Some(spec) = registered {
            let _ = register_preset(&mut state.runtime, spec, |_| Ok(()));
        }
        let pushed = append_notice(state, chat_id, reply);
        if stage.save(state).is_err() {
            if let Some(prev) = prev_runtime {
                state.runtime = prev;
            }
            if pushed && let Some(session) = state.chats.iter_mut().find(|c| c.id == chat_id) {
                session.messages.pop();
                session.revision = session.revision.saturating_sub(1);
            }
        }
    });
    if let Ok(staged) = staged {
        let _ = staged.wait();
    }
}

fn append_notice(state: &mut crate::State, chat_id: &str, reply: &str) -> bool {
    if let Some(session) = state.chats.iter_mut().find(|c| c.id == chat_id) {
        session.messages.push(crate::chat::Message {
            speaker: Default::default(),
            text: format!("[local model: {}]", reply.chars().take(48).collect::<String>()),
            run_id: None,
            reply: reply.into(),
        });
        session.revision = session.revision.saturating_add(1);
        true
    } else {
        false
    }
}

/// Shared read projection of configured models, local endpoints, and pinned presets.
pub(crate) fn models_summary(runtime: &crate::runtime::Runtime) -> Value {
    let default_backend = runtime.backend.id();
    let default_model = runtime.configured_model();
    let hosted: Vec<Value> = runtime
        .models
        .iter()
        .map(|m| {
            json!({
                "backend": m.backend.id(),
                "model": m.model,
                "selector": m.to_string(),
                "default": m.backend == runtime.backend && m.model == default_model,
            })
        })
        .collect();
    let local: Vec<Value> = runtime
        .compaction
        .models
        .iter()
        .filter(|m| m.cli.is_none())
        .map(|m| {
            json!({
                "id": m.id,
                "model": m.model,
                "url": m.url,
                "context_tokens": m.limits.context_tokens,
                "tools": m.tools,
                "selector": format!("local:{}", m.id),
                "default": runtime.backend == crate::backend::Backend::Local && default_model == m.id,
            })
        })
        .collect();
    let available_presets: Vec<Value> = presets()
        .iter()
        .map(|p| {
            let registered = runtime.compaction.models.iter().any(|m| m.id == p.id);
            json!({
                "id": p.id,
                "name": p.name,
                "size_gb": (p.size_gb() * 10.0).round() / 10.0,
                "bytes": p.bytes,
                "context_tokens": p.context_tokens,
                "port": p.port,
                "registered": registered,
            })
        })
        .collect();
    json!({
        "default": {
            "backend": default_backend,
            "model": default_model,
            "selector": format!("{default_backend}:{default_model}"),
        },
        "hosted": hosted,
        "local": local,
        "presets": available_presets,
    })
}

/// Operator MCP write tool `control.models.default`: selects default backend + model.
/// Saves `model.json` outside `Store::lock` before updating in-memory runtime.
pub(crate) fn set_default_unlocked(store: &Store, arguments: &Value) -> Result<Value, &'static str> {
    let mut copy = store
        .read(|state| state.runtime.clone())
        .map_err(|_| "State unavailable.")?;
    let reply = set_default(&mut copy, arguments, crate::providers::save_settings)?;
    store
        .write(|state| {
            let _ = set_default(&mut state.runtime, arguments, |_| Ok(()));
        })
        .map_err(|_| "State unavailable.")?;
    Ok(reply)
}

/// Pure/injected default selection helper (used by unlocked HTTP MCP and tests).
pub(crate) fn set_default(
    runtime: &mut crate::runtime::Runtime,
    arguments: &Value,
    save: impl FnOnce(&crate::runtime::Runtime) -> io::Result<()>,
) -> Result<Value, &'static str> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        backend: String,
        model: String,
    }
    let input: Input = serde_json::from_value(arguments.clone()).map_err(|_| "Expected backend and model strings.")?;
    let fields = HashMap::from([
        ("action".into(), "select".into()),
        ("provider".into(), input.backend),
        ("model".into(), input.model),
    ]);
    crate::providers::save_with(runtime, &fields, save)?;
    Ok(json!({
        "default": {
            "backend": runtime.backend.id(),
            "model": runtime.configured_model(),
            "selector": format!("{}:{}", runtime.backend.id(), runtime.configured_model()),
        }
    }))
}

/// Owned snapshot of all pending operator gates across the node, collected in
/// one linear pass under the state lock and authorized after releasing it.
pub(crate) struct Gates {
    items: Vec<crate::identity::Unchecked<Value>>,
}

impl Gates {
    pub(crate) fn of(state: &crate::State, now: crate::design::UnixSeconds) -> Self {
        let actors: HashMap<&str, &crate::identity::Actor> =
            state.chats.iter().map(|c| (c.id.as_str(), &c.actor)).collect();
        let actor_for = |chat: Option<&str>| -> crate::identity::Actor {
            chat.and_then(|id| actors.get(id).copied())
                .cloned()
                .unwrap_or(crate::identity::Actor::LocalOperator)
        };
        let mut items = Vec::new();
        for request in state.grants.waiting() {
            items.push(crate::identity::Unchecked::new(
                actor_for(Some(request.chat.0.as_str())),
                json!({
                    "kind": "grant",
                    "id": request.id.0,
                    "chat_id": request.chat.0,
                    "subject_kind": control_grants::Subject::kind(&request.subject),
                    "subject": control_grants::Subject::subject(&request.subject),
                    "detail": control_grants::Subject::detail(&request.subject),
                    "asked": request.asked.0,
                    "decide_command": format!("/grant allow {}", request.id.0),
                }),
            ));
        }
        for run in state.runtime.runs.iter() {
            if run.status == crate::runtime::RunStatus::Waiting
                && let Some(q) = run.question.as_deref()
                && q.pending()
            {
                items.push(crate::identity::Unchecked::new(
                    actor_for(run.chat_id.as_deref()),
                    json!({
                        "kind": "question",
                        "id": q.id,
                        "chat_id": run.chat_id,
                        "subject": q.input.question,
                        "detail": q.input.options,
                        "age": q.asked_at().map(|at| now.0.saturating_sub(at.0)),
                    }),
                ));
            }
        }
        for chat in &state.chats {
            if let Some(project) = chat
                .project
                .as_ref()
                .filter(|p| p.needs_approval() && !p.approved_pending_turn)
            {
                let mount = if project.name.is_empty() {
                    "/workspace".to_owned()
                } else {
                    format!("/workspace/{}", project.name)
                };
                let summary = if project.also.is_empty() {
                    format!("{} → {mount}", project.path)
                } else {
                    format!("{} → {mount} (+{} more)", project.path, project.also.len())
                };
                items.push(crate::identity::Unchecked::new(
                    chat.actor.clone(),
                    json!({
                        "kind": "folder",
                        "id": project.request,
                        "request": project.request,
                        "chat_id": chat.id,
                        "chat": chat.id,
                        "path": project.path,
                        "name": project.name,
                        "subject": project.path,
                        "detail": mount,
                        "summary": summary,
                    }),
                ));
            }
        }
        for port in crate::ports::pending_all(&state.ports) {
            items.push(crate::identity::Unchecked::new(
                port.actor,
                json!({
                    "kind": "port",
                    "id": port.id,
                    "request": port.id,
                    "chat_id": port.chat_id,
                    "chat": port.chat_id,
                    "name": port.name,
                    "direction": port.direction,
                    "service_id": port.service_id,
                    "service_port": port.service_port,
                    "target": port.target,
                    "peer_port_id": port.peer_port_id,
                    "loopback_required": port.loopback_required,
                    "subject": port.subject,
                    "detail": port.detail,
                }),
            ));
        }
        for bot in crate::bots::pending_all(state) {
            items.push(crate::identity::Unchecked::new(
                bot.actor,
                json!({
                    "kind": "bot",
                    "id": bot.id,
                    "request": bot.id,
                    "chat_id": bot.chat_id,
                    "chat": bot.chat_id,
                    "requester": bot.requester,
                    "name": bot.name,
                    "room": bot.room,
                    "judge": bot.judge,
                    "every_minutes": bot.every_minutes,
                    "subject": bot.name,
                    "detail": bot.detail,
                }),
            ));
        }
        for (index, proposal) in state.collective.proposals.iter().enumerate() {
            if proposal.status == crate::collective::ProposalStatus::Pending {
                items.push(crate::identity::Unchecked::new(
                    actor_for(proposal.source.as_ref().map(|s| s.chat.as_str())),
                    json!({
                        "kind": "knowledge",
                        "id": index.to_string(),
                        "chat_id": proposal.source.as_ref().map(|s| s.chat.as_str()),
                        "subject": proposal.note.as_ref().map(|n| n.title.as_str()).unwrap_or(&proposal.claim),
                        "detail": proposal.scope,
                    }),
                ));
            }
        }
        for proposal in state.factory_proposals.iter() {
            items.push(crate::identity::Unchecked::new(
                actor_for(Some(proposal.chat.as_str())),
                json!({
                    "kind": "factory",
                    "id": proposal.id,
                    "request": proposal.id,
                    "chat_id": proposal.chat,
                    "chat": proposal.chat,
                    "subject": proposal.summary,
                    "detail": format!("{} planned action(s)", proposal.actions.len()),
                    "actions": proposal.actions,
                }),
            ));
        }
        Self { items }
    }

    pub(crate) fn authorized(self) -> Value {
        let gates: Vec<Value> = self
            .items
            .into_iter()
            .filter_map(|item| item.check(crate::identity::authorize).ok())
            .collect();
        json!({
            "count": gates.len(),
            "gates": gates,
        })
    }
}

#[cfg(test)]
pub(crate) fn gates_summary(state: &crate::State, now: crate::design::UnixSeconds) -> Value {
    Gates::of(state, now).authorized()
}

/// Worker MCP tool family for inspecting models and requesting local model deployments.
pub struct Tools;

const NAMES: &[&str] = &["control_models_list", "control_model_deploy"];

impl AttemptTools for Tools {
    fn names(&self) -> &'static [&'static str] {
        NAMES
    }

    fn definitions(&self) -> Vec<Value> {
        vec![
            json!({
                "name": "control_models_list",
                "description": concat!(
                    "List Control's configured hosted models, registered local endpoints, active default, ",
                    "and pinned local model presets (including Qwen and Inkling) with download sizes and ports."
                ),
                "annotations": {"readOnlyHint": true, "destructiveHint": false, "openWorldHint": false},
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }
            }),
            json!({
                "name": "control_model_deploy",
                "description": concat!(
                    "Request operator approval to download, launch, and register a pinned local model preset ",
                    "(for example 'inkling-2-mini', 'inkling', 'qwen3-5-4b', or 'qwen3-8-27b'). ",
                    "Never downloads or launches without the operator allowing the request in this DM."
                ),
                "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false},
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "preset": {"type": "string", "minLength": 1, "maxLength": 100},
                        "alias": {"type": "string", "minLength": 1, "maxLength": 64},
                        "port": {"type": "integer", "minimum": 1024, "maximum": 65535},
                        "set_default": {"type": "boolean"}
                    },
                    "required": ["preset"],
                    "additionalProperties": false
                }
            }),
        ]
    }

    fn call(&self, cx: &AttemptCall<'_>, name: &str, args: &Value) -> Answer {
        match name {
            "control_models_list" => {
                if !args.is_null() && args.as_object().is_none_or(|o| !o.is_empty()) {
                    return Err(io::Error::other("control_models_list takes no arguments.")).into();
                }
                cx.host
                    .0
                    .read(|state| models_summary(&state.runtime))
                    .map_err(|_| io::Error::other("State unavailable"))
                    .into()
            }
            "control_model_deploy" => deploy_request(cx, args).into(),
            _ => Err(io::Error::other("Unknown model tool")).into(),
        }
    }
}

fn deploy_request(cx: &AttemptCall<'_>, args: &Value) -> io::Result<Value> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        preset: String,
        #[serde(default)]
        alias: Option<String>,
        #[serde(default)]
        port: Option<u16>,
        #[serde(default)]
        set_default: bool,
    }
    let input: Input = serde_json::from_value(args.clone()).map_err(|_| {
        io::Error::other("Expected preset string, optional alias, port (>=1024), and set_default boolean.")
    })?;
    let (spec, preset) = DeploySpec::resolve(&input.preset, input.alias.as_deref(), input.port, input.set_default)
        .map_err(io::Error::other)?;
    let (chat_id, is_lead) = cx
        .host
        .0
        .read(|state| {
            let run = state.runtime.runs.get(cx.attempt.run)?;
            let is_lead = crate::lens_library::audience(run) == control_context::Audience::Lead;
            Some((run.chat_id.clone()?, is_lead))
        })
        .map_err(|_| io::Error::other("State unavailable"))?
        .ok_or_else(|| io::Error::other("Model deployment requests must come from a chat."))?;
    if !is_lead {
        return Err(io::Error::other(
            "Only a top-level lead conversation may request a host local model deployment.",
        ));
    }
    let staged = cx
        .host
        .0
        .staged(|state, stage| {
            if let Some(existing) = state.runtime.compaction.models.iter().find(|m| m.id == spec.alias) {
                return Ok(json!({
                    "already_configured": true,
                    "preset": preset.id,
                    "name": preset.name,
                    "alias": existing.id,
                    "url": existing.url,
                    "selector": format!("local:{}", existing.id),
                }));
            }
            let id = RequestId(format!("grant-{:x}", crate::ids::stamp()));
            let access = Access::LocalModel(spec.clone());
            let old = state.grants.clone();
            let asked = state
                .grants
                .ask(&Chat(chat_id.clone()), access, id, control_grants::UnixSeconds(cx.now.0))
                .map_err(|r| io::Error::other(r.to_string()))?;
            if let Asked::Requested(_) = &asked
                && stage.save(state).is_err()
            {
                state.grants = old;
                return Err(io::Error::other("Could not save deployment request."));
            }
            Ok(match asked {
                Asked::Requested(id) | Asked::AlreadyPending(id) => json!({
                    "requested": true,
                    "request_id": id.0,
                    "preset": preset.id,
                    "name": preset.name,
                    "alias": spec.alias,
                    "port": spec.port,
                    "size_gb": (preset.size_gb() * 10.0).round() / 10.0,
                    "set_default": spec.set_default,
                    "message": format!(
                        "Requested operator approval to deploy {} ({:.1} GB, port {}). Ask the operator to click Allow or run /grant allow {} in this DM.",
                        preset.name,
                        preset.size_gb(),
                        spec.port,
                        id.0
                    ),
                }),
                Asked::Granted => json!({
                    "granted": true,
                    "preset": preset.id,
                    "alias": spec.alias,
                    "message": "Deployment was already granted; awaiting endpoint registration.",
                }),
            })
        })
        .map_err(|_| io::Error::other("State unavailable"))?;
    let (result, saved) = staged.kept();
    saved.map_err(|_| io::Error::other("Could not persist deployment request."))?;
    result
}

#[cfg(test)]
mod tests;
