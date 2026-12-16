//! Durable host runtime for typed port-graph workflows (`crates/program`).
//!
//! Hosts [`control_program::ProgramMachine`] in [`crate::State::programs`],
//! executing lifted effects strictly outside the [`crate::store::Store`] lock:
//! - **`Lambda` nodes:** durable `PendingLambda` intents resolved against
//!   `state.hooks.lambdas` and executed via [`crate::lambdas::run_with_isolation_network`].
//! - **`Turn` nodes:** real Control runs queued in dedicated chats and correlated
//!   back by `(program_id, node, dispatch_id)` during [`reconcile`].
//! - **`Ganglion` nodes:** watch room feeds (`room:<name>`) or explicit operator
//!   `control_program_control action=signal` injections.

use crate::State;
use crate::application::{effects::Effects, runs::Tx};
use crate::identity::{self, Action, Actor};
use crate::runtime::RunStatus;
use crate::store::{Save, Store};
use control_effect::machine::Now;
use control_effect::spawn::{Spawner, Start};
use control_program::{
    Effect, Event, LambdaRuntime, NodeId, NodeKind, NodeStatus, Program, ProgramMachine, ProgramStatus,
    ValidationError, Verdict, validate_program,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

pub(crate) const MAX_PROGRAMS: usize = 64;
pub(crate) const PROGRAM_TURN_SOURCE: &str = "program";

/// An operator selects one retained output. Only its value crosses the boundary.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputRef {
    program: String,
    node: NodeId,
}

fn signal_input(programs: &Programs, args: &Value) -> Result<Value, &'static str> {
    let Some(raw) = args.get("from_output") else {
        return Ok(args.get("payload").cloned().unwrap_or(Value::Null));
    };
    if args.get("payload").is_some() {
        return Err("Use either payload or from_output.");
    }
    let key: OutputRef = serde_json::from_value(raw.clone()).map_err(|_| "Expected program and node.")?;
    programs
        .records
        .get(&key.program)
        .filter(|record| record.machine.state().status == ProgramStatus::Completed)
        .and_then(|record| record.outputs.get(key.node.as_str()))
        .cloned()
        .ok_or("Completed output unavailable.")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TurnAccess {
    InputsOnly,
    PublicWebRead,
}

fn turn_access(state: &State, args: &Value, program: &Program) -> Result<Option<TurnAccess>, &'static str> {
    let access = args
        .get("turn_access")
        .map(|v| serde_json::from_value(v.clone()).map_err(|_| "Unknown turn access."))
        .transpose()?;
    // Only an explicit operator submission can release the static prompt.
    // No room feeds, splices, cached values or private upstream stages.
    if access == Some(TurnAccess::PublicWebRead) {
        if args.get("seed_cache").is_some()
            || !program.edges.is_empty()
            || !program
                .nodes
                .iter()
                .all(|node| node.inputs.is_empty() && matches!(node.kind, NodeKind::Turn { cache_key: None, .. }))
        {
            return Err("Public web reads require independent, uncached turns with only operator-supplied prompts.");
        }
        for node in &program.nodes {
            let NodeKind::Turn { model_hint, .. } = &node.kind else {
                continue;
            };
            let local_ready = match model_hint.as_deref() {
                Some(selector) => crate::providers::selection::choose(
                    &state.runtime,
                    crate::accounts::Chooser::Operator,
                    state.runtime.backend,
                    selector,
                )
                .ok()
                .filter(|chosen| {
                    chosen.backend.runs_control_loop()
                        && crate::providers::selection::admit(
                            &state.runtime,
                            crate::accounts::Chooser::Operator,
                            chosen,
                        )
                        .is_ok()
                })
                .is_some(),
                None => state.runtime.backend.runs_control_loop(),
            };
            if !local_ready {
                return Err(
                    "Public research requires a Control-managed local model (set model_hint or a tool-capable local default).",
                );
            }
        }
    }
    Ok(access)
}

/// A public read belongs to one live dispatch. Recheck at every broker boundary.
pub(crate) fn public_read(state: &State, run: &crate::runtime::Run, now: u64) -> bool {
    run.turn_access == Some(TurnAccess::PublicWebRead)
        && run.status == RunStatus::Running
        && run.actor == Actor::LocalOperator
        && run.action == Action::Task
        && run.resource_grants.is_empty()
        && run.delegation.is_none()
        && run.continuation.is_none()
        && run.attempts.last().is_some_and(|a| {
            a.backend.runs_control_loop()
                && a.workspace_id.is_some()
                && a.project.is_none()
                && a.project_read_only_mounts.is_empty()
                && a.parent_artifact.is_none()
                && a.github_source.is_none()
                && a.pre_turn_note.is_none()
        })
        && state.chats.iter().any(|chat| {
            Some(&chat.id) == run.chat_id.as_ref()
                && chat.project.is_none()
                && chat.parent_chat.is_none()
                && chat.workspace.is_none()
                && chat.improve_workspace.is_none()
                && chat.room.is_none()
                && chat.continuity.is_none()
                && chat.fork_context.is_none()
                && !chat.improve_mode
        })
        && state.programs.records.values().any(|record| {
            record.turn_access == run.turn_access
                && record.machine.state().status == ProgramStatus::Running
                && now >= record.created_unix
                && now - record.created_unix < crate::web_access::DEFAULT_LEASE_SECONDS
                && record
                    .active_turns
                    .values()
                    .any(|t| t.run_id == run.id().as_str() && Some(&t.chat_id) == run.chat_id.as_ref())
        })
}

/// Durable registry of active and retained workflow programs stored in `State::programs`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Programs {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) records: BTreeMap<String, ProgramRecord>,
}

impl Programs {
    pub(crate) fn is_empty(&self) -> bool {
        self.records.is_empty()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ProgramRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turn_access: Option<TurnAccess>,
    pub(crate) machine: ProgramMachine,
    lambda_pins: LambdaPins,
    pub(crate) created_unix: u64,
    pub(crate) updated_unix: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) pending_lambdas: Vec<PendingLambda>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) active_turns: BTreeMap<String, ActiveTurn>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) active_ganglia: BTreeMap<String, ActiveGanglion>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) outputs: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct PendingLambda {
    pub(crate) node: String,
    pub(crate) dispatch_id: u64,
    pub(crate) runtime: LambdaRuntime,
    pub(crate) code_ref: String,
    pub(crate) input: Value,
    pub(crate) timeout_seconds: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) memory_mb: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ActiveTurn {
    pub(crate) node: String,
    pub(crate) dispatch_id: u64,
    pub(crate) chat_id: String,
    pub(crate) run_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ActiveGanglion {
    pub(crate) watch_ref: String,
    #[serde(default)]
    pub(crate) room_cursor: usize,
}

fn turn_key(node: &str, dispatch_id: u64) -> String {
    format!("{node}:{dispatch_id}")
}

type InFlightKey = (String, String, u64);

fn in_flight_lambdas() -> &'static Mutex<HashMap<InFlightKey, Arc<AtomicBool>>> {
    static IN_FLIGHT: OnceLock<Mutex<HashMap<InFlightKey, Arc<AtomicBool>>>> = OnceLock::new();
    IN_FLIGHT.get_or_init(|| Mutex::new(HashMap::new()))
}

/// RAII claim guard for one in-flight workflow lambda dispatch. Held across the
/// full job lifetime (including spawn rejection, panics, and completion recording)
/// so duplicate launches cannot occur and claims never leak.
struct ClaimGuard {
    key: InFlightKey,
    abort: Arc<AtomicBool>,
}

impl ClaimGuard {
    fn try_claim(key: InFlightKey) -> Option<Self> {
        let mut guard = in_flight_lambdas()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.contains_key(&key) {
            return None;
        }
        let abort = Arc::new(AtomicBool::new(false));
        guard.insert(key.clone(), Arc::clone(&abort));
        Some(Self { key, abort })
    }
}

impl Drop for ClaimGuard {
    fn drop(&mut self) {
        let mut guard = in_flight_lambdas()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(&self.key);
    }
}

/// Capture the original claim, even if a program later reuses this dispatch key.
#[derive(Debug)]
pub(crate) struct LambdaAbort(Arc<AtomicBool>);

impl PartialEq for LambdaAbort {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for LambdaAbort {}

impl LambdaAbort {
    pub(crate) fn perform(self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn cancel_pending(id: &str, pending: &mut Vec<PendingLambda>, node: Option<&str>, effects: &mut Effects) {
    if pending.is_empty() {
        return;
    }
    let claims = in_flight_lambdas()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    pending.retain(|p| {
        if node.is_some_and(|n| n != p.node) {
            return true;
        }
        if let Some(flag) = claims.get(&(id.to_owned(), p.node.clone(), p.dispatch_id)) {
            effects.abort_lambda(LambdaAbort(Arc::clone(flag)));
        }
        false
    });
}

// ---------------------------------------------------------------------------
// MCP Tool Definitions
// ---------------------------------------------------------------------------

pub(crate) fn definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "control_program_submit",
            "description": concat!(
                "Validate, dry-run, or submit and start a typed port-graph workflow program ",
                "(control-program IR: Ganglion, Turn, Lambda, Parallel, Join, Branch, Dup, Erase, ",
                "Unfold, SpliceSlot). Lambda code_ref entries must reference existing named lambdas. ",
                "Pass dry_run=true to validate without mutating state."
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "program": {"type": "object"},
                    "turn_access": {"type":"string","enum":["inputs_only","public_web_read"],"description":"public_web_read releases all static prompts to public HTTPS for 15 minutes. Use only public data."},
                    "dry_run": {"type": "boolean", "default": false},
                    "seed_cache": {
                        "type": "array",
                        "description": "Optional pre-seeded memo entries ({cache_key, input, value, verdict}).",
                        "items": {
                            "type": "object",
                            "properties": {
                                "cache_key": {"type": "string"},
                                "input": {},
                                "value": {},
                                "verdict": {"type": "string", "enum": ["continue", "done", "reject"]}
                            },
                            "required": ["cache_key", "input", "value"]
                        }
                    }
                },
                "required": ["program"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
        }),
        json!({
            "name": "control_program_status",
            "description": concat!(
                "List all workflow programs or inspect one program's full runtime state ",
                "(status, node statuses, outputs, terminal_outputs, cache hits, unfolds, ",
                "active turns, pending lambdas, active ganglia, and failure reason)."
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "minLength": 1, "maxLength": 128}
                },
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        }),
        json!({
            "name": "control_program_control",
            "description": concat!(
                "Control a workflow program: cancel (program or single node), splice (attach a ",
                "validated subprogram into an active SpliceSlot), signal (inject a GanglionSignal ",
                "payload into an active Ganglion node), or remove (delete a terminal program record)."
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "minLength": 1, "maxLength": 128},
                    "action": {"type": "string", "enum": ["cancel", "splice", "signal", "remove"]},
                    "node": {"type": "string", "minLength": 1, "maxLength": 128},
                    "slot": {"type": "string", "minLength": 1, "maxLength": 128},
                    "subprogram": {"type": "object"},
                    "from_output": {"type":"object","properties":{"program":{"type":"string"},"node":{"type":"string"}},"required":["program","node"],"additionalProperties":false},
                    "payload": {}
                },
                "required": ["id", "action"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
        }),
    ]
}

// ---------------------------------------------------------------------------
// Validation & Read Operations
// ---------------------------------------------------------------------------

fn check_runtime(
    node: &str,
    code_ref: &str,
    expected: LambdaRuntime,
    named: &crate::hooks::NamedLambda,
) -> Result<(), String> {
    if named.runtime != expected {
        return Err(format!(
            "Program node '{node}' expects runtime '{}', but named lambda '{code_ref}' uses '{}'.",
            expected.as_str(),
            named.runtime.as_str()
        ));
    }
    Ok(())
}

type LambdaPins = BTreeMap<String, [u8; 32]>;

/// Commit to executable configuration and grant references, never resolved secret values.
fn lambda_digest(named: &crate::hooks::NamedLambda) -> Result<[u8; 32], &'static str> {
    let bytes = serde_json::to_vec(&(
        named.runtime,
        &named.code,
        named.timeout_seconds,
        named.memory_mb,
        &named.allowed_origins,
        &named.secret_headers,
    ))
    .map_err(|_| "Could not encode workflow lambda.")?;
    let mut digest = [0; 32];
    digest.copy_from_slice(ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref());
    Ok(digest)
}

fn verify_pin(expected: Option<&[u8; 32]>, named: &crate::hooks::NamedLambda) -> Result<(), String> {
    if expected != Some(&lambda_digest(named)?) {
        return Err(format!(
            "Workflow lambda '{}' changed or is unpinned. Resubmit the program.",
            named.name
        ));
    }
    Ok(())
}

fn validate_lambdas_in_state(state: &State, program: &Program) -> Result<LambdaPins, Cow<'static, str>> {
    let mut pins = LambdaPins::new();
    for node in &program.nodes {
        if let NodeKind::Lambda {
            runtime,
            code_ref,
            timeout_seconds,
            memory_mb,
            ..
        } = &node.kind
        {
            let Some(named) = state.hooks.lambdas.get(code_ref.as_str()) else {
                return Err(Cow::Owned(format!(
                    "Program node '{}' references unknown named lambda '{code_ref}'. Register it first via control_hooks_lambda_set or control apply.",
                    node.id
                )));
            };
            check_runtime(&node.id.0, code_ref, *runtime, named)?;
            if !pins.contains_key(code_ref) {
                pins.insert(code_ref.clone(), lambda_digest(named)?);
            }
            // Validate effective timeout & memory against the node's configurable budget.
            crate::lambdas::LambdaRequest {
                runtime: *runtime,
                code: named.code.clone(),
                input: Value::Null,
                timeout_seconds: Some(u64::from(*timeout_seconds)),
                memory_mb: memory_mb.map(u64::from).or(named.memory_mb),
            }
            .validate()
            .map_err(|err| Cow::Owned(format!("Program lambda node '{}': {err}", node.id)))?;
        }
    }
    Ok(pins)
}

/// Read-only dry-run validation for `control_program_submit` (`dry_run=true`).
pub(crate) fn submit_dry_run(state: &State, args: &Value) -> Result<Value, &'static str> {
    identity::authorize(&Actor::LocalOperator, Action::Task)?;
    let raw = args.get("program").ok_or("Missing program object.")?;
    let program: Program = serde_json::from_value(raw.clone()).map_err(|_| "Invalid workflow program JSON.")?;
    turn_access(state, args, &program)?;
    validate_program(&program).map_err(|_| "Workflow program failed static validation.")?;
    validate_lambdas_in_state(state, &program).map_err(|_| "Workflow program references unknown or invalid lambda.")?;
    if state.programs.records.contains_key(&program.id) {
        return Err("A workflow program with this id already exists.");
    }
    if state.programs.records.len() >= MAX_PROGRAMS {
        return Err("Maximum retained workflow programs (64) reached; remove completed programs first.");
    }
    Ok(json!({
        "dry_run": true,
        "valid": true,
        "id": program.id,
        "version": program.version,
        "nodes": program.nodes.len(),
        "edges": program.edges.len(),
        "budget": program.budget,
    }))
}

pub(crate) fn status_read(state: &State, args: &Value) -> Result<Value, &'static str> {
    identity::authorize(&Actor::LocalOperator, Action::Task)?;
    if let Some(id) = args.get("id").and_then(Value::as_str) {
        let record = state.programs.records.get(id).ok_or("Workflow program not found.")?;
        return Ok(record_detail(record));
    }
    let items: Vec<Value> = state.programs.records.values().map(record_summary).collect();
    Ok(json!({
        "count": items.len(),
        "programs": items,
    }))
}

fn record_summary(record: &ProgramRecord) -> Value {
    let prog = record.machine.program();
    let st = record.machine.state();
    json!({
        "id": prog.id,
        "version": prog.version,
        "turn_access": record.turn_access,
        "status": st.status,
        "nodes": prog.nodes.len(),
        "turns_dispatched": st.turns_dispatched,
        "lambdas_dispatched": st.lambdas_dispatched,
        "ganglion_ticks": st.ganglion_ticks,
        "splices_performed": st.splices_performed,
        "cache_hits": st.cache_hits,
        "active_turns": record.active_turns.len(),
        "pending_lambdas": record.pending_lambdas.len(),
        "active_ganglia": record.active_ganglia.len(),
        "created_unix": record.created_unix,
        "updated_unix": record.updated_unix,
        "failure_reason": st.failure_reason,
    })
}

fn record_detail(record: &ProgramRecord) -> Value {
    let prog = record.machine.program();
    let st = record.machine.state();
    json!({
        "id": prog.id,
        "version": prog.version,
        "status": st.status,
        "budget": prog.budget,
        "turns_dispatched": st.turns_dispatched,
        "lambdas_dispatched": st.lambdas_dispatched,
        "ganglion_ticks": st.ganglion_ticks,
        "splices_performed": st.splices_performed,
        "cache_hits": st.cache_hits,
        "node_status": st.node_status,
        "unfolds": st.unfolds,
        "outputs": record.outputs,
        "terminal_outputs": st.terminal_outputs,
        "active_turns": record.active_turns.values().collect::<Vec<_>>(),
        "pending_lambdas": record.pending_lambdas,
        "active_ganglia": record.active_ganglia,
        "created_unix": record.created_unix,
        "updated_unix": record.updated_unix,
        "failure_reason": st.failure_reason,
    })
}

// ---------------------------------------------------------------------------
// Write Operations (Submit & Control)
// ---------------------------------------------------------------------------

fn format_validation_errors(errs: &[ValidationError]) -> String {
    errs.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")
}

pub(crate) fn submit(state: &mut State, args: &Value, tx: Tx) -> Result<(Value, Effects), Cow<'static, str>> {
    identity::authorize(&Actor::LocalOperator, Action::Task).map_err(Cow::Borrowed)?;
    if args["dry_run"] == true {
        let value = submit_dry_run(state, args).map_err(Cow::Borrowed)?;
        return Ok((value, Effects::none()));
    }
    let raw = args.get("program").ok_or(Cow::Borrowed("Missing program object."))?;
    let program: Program =
        serde_json::from_value(raw.clone()).map_err(|err| Cow::Owned(format!("Invalid workflow program: {err}")))?;
    validate_program(&program).map_err(|errs| {
        Cow::Owned(format!(
            "Workflow program validation failed: {}",
            format_validation_errors(&errs)
        ))
    })?;
    let lambda_pins = validate_lambdas_in_state(state, &program)?;

    let id = program.id.clone();
    if state.programs.records.contains_key(&id) {
        return Err(Cow::Owned(format!(
            "Workflow program '{id}' already exists; remove it first or choose a new id."
        )));
    }
    if state.programs.records.len() >= MAX_PROGRAMS {
        return Err(Cow::Borrowed(
            "Maximum retained workflow programs (64) reached; remove completed programs first.",
        ));
    }

    let turn_access = turn_access(state, args, &program)?;
    let mut machine = ProgramMachine::new(program).map_err(|errs| {
        Cow::Owned(format!(
            "Could not initialize program: {}",
            format_validation_errors(&errs)
        ))
    })?;
    if let Some(entries) = args.get("seed_cache").and_then(Value::as_array) {
        #[derive(Deserialize)]
        struct SeedEntry {
            cache_key: String,
            input: Value,
            value: Value,
            #[serde(default)]
            verdict: Verdict,
        }
        for item in entries {
            let entry: SeedEntry = serde_json::from_value(item.clone())
                .map_err(|err| Cow::Owned(format!("Invalid seed_cache entry: {err}")))?;
            machine.seed_cache(&entry.cache_key, &entry.input, entry.value, entry.verdict);
        }
    }

    let now_unix = tx.unix_ms() / 1_000;
    let record = ProgramRecord {
        turn_access,
        machine,
        lambda_pins,
        created_unix: now_unix,
        updated_unix: now_unix,
        pending_lambdas: Vec::new(),
        active_turns: BTreeMap::new(),
        active_ganglia: BTreeMap::new(),
        outputs: BTreeMap::new(),
    };
    state.programs.records.insert(id.clone(), record);

    let effects = step_program(state, &id, Event::Start, tx)?;
    let detail = state
        .programs
        .records
        .get(&id)
        .map(record_detail)
        .expect("inserted program");
    Ok((detail, effects.and(Effects::wake())))
}

pub(crate) fn control(state: &mut State, args: &Value, tx: Tx) -> Result<(Value, Effects), Cow<'static, str>> {
    identity::authorize(&Actor::LocalOperator, Action::Task).map_err(Cow::Borrowed)?;
    let id = args["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(Cow::Borrowed("Missing workflow program id."))?
        .to_owned();
    let action = args["action"]
        .as_str()
        .ok_or(Cow::Borrowed("Missing workflow control action."))?;
    if !state.programs.records.contains_key(&id) {
        return Err(Cow::Borrowed("Workflow program not found."));
    }

    if state.programs.records[&id].turn_access == Some(TurnAccess::PublicWebRead)
        && !matches!(action, "cancel" | "remove")
    {
        return Err("Public web programs cannot receive additional inputs.".into());
    }
    match action {
        "cancel" => {
            let mut effects = Effects::none();
            if let Some(node) = args.get("node").and_then(Value::as_str) {
                effects = step_program(
                    state,
                    &id,
                    Event::Cancel {
                        node: NodeId(node.to_owned()),
                    },
                    tx,
                )?;
            } else {
                let nodes: Vec<NodeId> = state.programs.records[&id]
                    .machine
                    .program()
                    .nodes
                    .iter()
                    .filter(|n| {
                        matches!(
                            state.programs.records[&id].machine.state().node_status.get(&n.id),
                            Some(NodeStatus::Pending | NodeStatus::Queued | NodeStatus::Active)
                        )
                    })
                    .map(|n| n.id.clone())
                    .collect();
                for node in nodes {
                    if state.programs.records[&id].machine.state().status != ProgramStatus::Running {
                        break;
                    }
                    let e = step_program(state, &id, Event::Cancel { node }, tx)?;
                    effects = effects.and(e);
                }
            }
            let detail = record_detail(&state.programs.records[&id]);
            Ok((detail, effects.and(Effects::wake())))
        }
        "splice" => {
            let slot = args["slot"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or(Cow::Borrowed("Splice requires a slot node id."))?;
            let raw_sub = args
                .get("subprogram")
                .ok_or(Cow::Borrowed("Splice requires a subprogram object."))?;
            let subprogram: Program = serde_json::from_value(raw_sub.clone())
                .map_err(|err| Cow::Owned(format!("Invalid splice subprogram: {err}")))?;
            let pins = validate_lambdas_in_state(state, &subprogram)?;
            let existing = &state.programs.records[&id].lambda_pins;
            if pins
                .iter()
                .any(|(name, pin)| existing.get(name).is_some_and(|old| old != pin))
            {
                return Err(Cow::Borrowed("Splice would replace a pinned workflow lambda."));
            }
            state.programs.records[&id]
                .machine
                .validate_live_splice(&NodeId(slot.to_owned()), &subprogram)
                .map_err(|errs| Cow::Owned(format!("Splice validation failed: {}", format_validation_errors(&errs))))?;
            let effects = step_program(
                state,
                &id,
                Event::SpliceRequested {
                    slot: NodeId(slot.to_owned()),
                    subprogram,
                },
                tx,
            )?;
            let record = state.programs.records.get_mut(&id).expect("validated program");
            record.lambda_pins.extend(pins);
            let detail = record_detail(record);
            Ok((detail, effects.and(Effects::wake())))
        }
        "signal" => {
            let node = args["node"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or(Cow::Borrowed("Signal requires a ganglion node id."))?;
            let payload = signal_input(&state.programs, args)?;
            let effects = step_program(
                state,
                &id,
                Event::GanglionSignal {
                    node: NodeId(node.to_owned()),
                    payload,
                },
                tx,
            )?;
            let detail = record_detail(&state.programs.records[&id]);
            Ok((detail, effects.and(Effects::wake())))
        }
        "remove" => {
            let status = state.programs.records[&id].machine.state().status;
            if matches!(status, ProgramStatus::Running | ProgramStatus::Idle) {
                return Err(Cow::Borrowed("Cancel a running workflow program before removing it."));
            }
            // A new program with the same id may reuse node and dispatch numbers.
            if in_flight_lambdas()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .keys()
                .any(|(program, _, _)| program == &id)
            {
                return Err(Cow::Borrowed(
                    "Wait for workflow lambdas to stop before removing the program.",
                ));
            }
            state.programs.records.remove(&id);
            Ok((json!({"ok": true, "id": id, "removed": true}), Effects::none()))
        }
        _ => Err(Cow::Borrowed("Action must be cancel, splice, signal, or remove.")),
    }
}

// ---------------------------------------------------------------------------
// Core Machine Step & Effect Translation
// ---------------------------------------------------------------------------

fn step_program(state: &mut State, id: &str, event: Event, tx: Tx) -> Result<Effects, Cow<'static, str>> {
    use control_effect::machine::Machine;
    let now = Now(tx.unix_ms());
    let planned_effects = {
        let Some(record) = state.programs.records.get_mut(id) else {
            return Err(Cow::Borrowed("Workflow program not found."));
        };
        record.updated_unix = tx.unix_ms() / 1_000;
        let mut plans = record.machine.step(event, now);
        // A later transition in this same step may have cancelled an earlier dispatch.
        let live = record.machine.state();
        plans.retain(|plan| match &plan.effect {
            Effect::DispatchTurn { node, dispatch_id, .. } => {
                live.active_turn_dispatches.get(node) == Some(dispatch_id)
            }
            Effect::DispatchLambda { node, dispatch_id, .. } => {
                live.active_lambda_dispatches.get(node) == Some(dispatch_id)
            }
            _ => true,
        });
        plans
    };
    apply_program_effects(state, id, planned_effects, tx, |plan| {
        matches!(plan.effect, Effect::DispatchLambda { .. }).then(Effects::wake)
    })
}

type Plan = control_effect::machine::Planned<String, Effect>;

/// Observe each live plan in machine order before interpreting it. Hooks only
/// return work for the existing durable outbox. They cannot consume a plan,
/// replace its dispatch identity or suppress mandatory cancellation.
fn apply_program_effects(
    state: &mut State,
    id: &str,
    plans: Vec<Plan>,
    tx: Tx,
    mut before: impl FnMut(&Plan) -> Option<Effects>,
) -> Result<Effects, Cow<'static, str>> {
    let mut host_effects = Effects::none();
    for plan in plans {
        if let Some(extra) = before(&plan) {
            host_effects = host_effects.and(extra);
        }
        match plan.effect {
            Effect::StartGanglion { node, watch_ref } => {
                let cursor = state.collective.posts.len();
                if let Some(record) = state.programs.records.get_mut(id) {
                    record.active_ganglia.insert(
                        node.0,
                        ActiveGanglion {
                            watch_ref,
                            room_cursor: cursor,
                        },
                    );
                }
            }
            Effect::StopGanglion { node } => {
                if let Some(record) = state.programs.records.get_mut(id) {
                    record.active_ganglia.remove(&node.0);
                }
            }
            Effect::DispatchTurn {
                node,
                dispatch_id,
                role,
                prompt,
                model_hint,
                input,
            } => {
                let chat_id = crate::chat::create_from(state, &json!({})).map_err(Cow::Borrowed)?;
                let title = format!("wf:{id}:{}", node.0);
                let safe_title: String = title.chars().take(crate::callsigns::MAX_NAME).collect();
                if let Some(session) = state.chats.iter_mut().find(|c| c.id == chat_id) {
                    session.lifecycle = crate::chat::SessionLifecycle::Ephemeral;
                    session.title = safe_title;
                    if let Some(selector) = model_hint.as_deref()
                        && let Ok(chosen) = crate::providers::selection::choose(
                            &state.runtime,
                            crate::accounts::Chooser::Operator,
                            state.runtime.backend,
                            selector,
                        )
                        && crate::providers::selection::admit(
                            &state.runtime,
                            crate::accounts::Chooser::Operator,
                            &chosen,
                        )
                        .is_ok()
                    {
                        session.model = Some(chosen);
                    }
                }
                let input_json = serde_json::to_string_pretty(&input).unwrap_or_else(|_| "null".into());
                let body = format!(
                    "Workflow program `{id}` node `{}` (role: `{role}`, dispatch #{dispatch_id})\n\n\
                     {prompt}\n\n\
                     Input JSON:\n```json\n{input_json}\n```\n\n\
                     If returning a structured verdict for a branch or unfold node, end with a JSON object \
                     `{{\"verdict\":\"done\"|\"continue\"|\"reject\",\"output\":...}}`.",
                    node.0
                );
                let send_eff = crate::chat::send_queued(state, &chat_id, &body, PROGRAM_TURN_SOURCE, tx)?;
                host_effects = host_effects.and(send_eff);
                let run = state
                    .runtime
                    .runs
                    .last_mut()
                    .filter(|r| r.chat_id.as_ref() == Some(&chat_id))
                    .ok_or(Cow::Borrowed("Workflow turn was not queued."))?;
                run.turn_access = state.programs.records[id].turn_access;
                let run_id = run.id().to_string();
                if let Some(record) = state.programs.records.get_mut(id) {
                    record.active_turns.insert(
                        turn_key(&node.0, dispatch_id),
                        ActiveTurn {
                            node: node.0,
                            dispatch_id,
                            chat_id,
                            run_id,
                        },
                    );
                }
            }
            Effect::CancelTurn { node } => {
                let to_cancel: Vec<(String, String)> = state
                    .programs
                    .records
                    .get_mut(id)
                    .map(|record| {
                        let keys: Vec<String> = record
                            .active_turns
                            .iter()
                            .filter(|(_, t)| t.node == node.0)
                            .map(|(k, _)| k.clone())
                            .collect();
                        keys.into_iter()
                            .filter_map(|k| record.active_turns.remove(&k))
                            .map(|t| (t.chat_id, t.run_id))
                            .collect()
                    })
                    .unwrap_or_default();
                for (_, run_id) in to_cancel {
                    let _ = crate::lifecycle::request_cancel(&mut state.runtime, &run_id, &Actor::LocalOperator);
                }
            }
            Effect::DispatchLambda {
                node,
                dispatch_id,
                runtime,
                code_ref,
                input,
                timeout_seconds,
                memory_mb,
            } => {
                if let Some(record) = state.programs.records.get_mut(id) {
                    record.pending_lambdas.push(PendingLambda {
                        node: node.0,
                        dispatch_id,
                        runtime,
                        code_ref,
                        input,
                        timeout_seconds,
                        memory_mb: Some(memory_mb),
                    });
                }
            }
            Effect::CancelLambda { node } => {
                if let Some(record) = state.programs.records.get_mut(id) {
                    cancel_pending(id, &mut record.pending_lambdas, Some(&node.0), &mut host_effects);
                }
            }
            Effect::EmitOutput { node, value } => {
                if let Some(record) = state.programs.records.get_mut(id) {
                    record.outputs.insert(node.0, value);
                }
            }
            Effect::ProgramCompleted { .. } | Effect::ProgramFailed { .. } => {
                if let Some(record) = state.programs.records.get_mut(id) {
                    cancel_pending(id, &mut record.pending_lambdas, None, &mut host_effects);
                    record.active_ganglia.clear();
                }
            }
        }
    }
    Ok(host_effects)
}

// ---------------------------------------------------------------------------
// Background Reconciliation & Outside-Lock Lambda Driver
// ---------------------------------------------------------------------------

/// Reconcile active program turns and room-backed ganglia inside `worker.rs`.
pub(crate) fn reconcile(state: &mut State, mut save: impl Save) -> Result<(), &'static str> {
    if state.programs.is_empty() {
        return Ok(());
    }
    let tx = Tx::at(crate::ids::stamp());
    let program_ids: Vec<String> = state
        .programs
        .records
        .iter()
        .filter(|(_, r)| r.machine.state().status == ProgramStatus::Running)
        .map(|(id, _)| id.clone())
        .collect();

    let mut save_error = false;
    for id in program_ids {
        // 1. Check completed/failed/cancelled turns.
        let finished_turns: Vec<(String, ActiveTurn, RunStatus, String)> = {
            let Some(record) = state.programs.records.get(&id) else {
                continue;
            };
            record
                .active_turns
                .iter()
                .filter_map(|(key, turn)| {
                    let run = state.runtime.runs.iter().find(|r| r.id().as_str() == turn.run_id)?;
                    match run.status {
                        RunStatus::Completed | RunStatus::Failed | RunStatus::Cancelled | RunStatus::Blocked => {
                            Some((key.clone(), turn.clone(), run.status.clone(), run.result.to_string()))
                        }
                        _ => None,
                    }
                })
                .collect()
        };

        for (key, turn, status, result_text) in finished_turns {
            let before = state.clone();
            if let Some(record) = state.programs.records.get_mut(&id) {
                record.active_turns.remove(&key);
            }
            let event = match status {
                RunStatus::Completed => {
                    let (output, verdict) = parse_turn_result(&result_text);
                    Event::TurnCompleted {
                        node: NodeId(turn.node),
                        dispatch_id: turn.dispatch_id,
                        output,
                        verdict,
                    }
                }
                _ => Event::TurnFailed {
                    node: NodeId(turn.node),
                    dispatch_id: turn.dispatch_id,
                    error: if result_text.trim().is_empty() {
                        format!("Workflow turn ended with status {status:?}")
                    } else {
                        result_text
                    },
                },
            };
            if !step_program(state, &id, event, tx).is_ok_and(|effects| save.save_then(state, effects).is_ok()) {
                *state = before;
                save_error = true;
            }
        }

        // 2. Check room-backed ganglia (`watch_ref = "room:<name>"`).
        let room_signals: Vec<(String, usize, Value)> = {
            let Some(record) = state.programs.records.get(&id) else {
                continue;
            };
            let posts_len = state.collective.posts.len();
            let mut out = Vec::new();
            for (node, ganglion) in &record.active_ganglia {
                if let Some(room_name) = ganglion.watch_ref.strip_prefix("room:")
                    && ganglion.room_cursor < posts_len
                {
                    for (idx, post) in state.collective.posts.iter().enumerate().skip(ganglion.room_cursor) {
                        if post.room == room_name {
                            out.push((
                                node.clone(),
                                idx + 1,
                                json!({
                                    "room": post.room,
                                    "chat": post.chat,
                                    "text": post.text,
                                    "index": idx,
                                }),
                            ));
                        }
                    }
                }
            }
            out
        };

        for (node, next_cursor, payload) in room_signals {
            let before = state.clone();
            if let Some(record) = state.programs.records.get_mut(&id)
                && let Some(g) = record.active_ganglia.get_mut(&node)
            {
                g.room_cursor = g.room_cursor.max(next_cursor);
            }
            let event = Event::GanglionSignal {
                node: NodeId(node),
                payload,
            };
            if !step_program(state, &id, event, tx).is_ok_and(|effects| save.save_then(state, effects).is_ok()) {
                *state = before;
                save_error = true;
            }
        }
    }
    if save_error {
        Err("Could not record workflow program progress; it will be retried.")
    } else {
        Ok(())
    }
}

/// Launch unclaimed durable `PendingLambda` intents strictly outside the `Store` lock.
pub(crate) fn launch_pending_lambdas(shared: &Store, spawner: &Spawner) -> Vec<Start> {
    let Ok(pending_jobs) = shared.read(|state| {
        if state.programs.is_empty() {
            return Vec::new();
        }
        let mut jobs = Vec::new();
        for (prog_id, record) in &state.programs.records {
            if record.machine.state().status != ProgramStatus::Running {
                continue;
            }
            for pending in &record.pending_lambdas {
                jobs.push((prog_id.clone(), pending.node.clone(), pending.dispatch_id));
            }
        }
        jobs
    }) else {
        return Vec::new();
    };
    let mut tasks = Vec::new();
    for key in pending_jobs {
        let Some(claim) = ClaimGuard::try_claim(key) else {
            continue;
        };
        let store = shared.clone();
        let sp = spawner.clone();
        let thread_name = format!("wf-lambda-{}-{}", claim.key.1, claim.key.2);
        tasks.push(Start::service(Some(thread_name), move || {
            // Read input and definition together after claiming. Ordinary scans only copy keys.
            let (prog_id, node, dispatch_id) = &claim.key;
            let live = store.read_seen(|state| {
                let record = state.programs.records.get(prog_id)?;
                if record.machine.state().status != ProgramStatus::Running {
                    return None;
                }
                let pending = record
                    .pending_lambdas
                    .iter()
                    .find(|p| p.node == *node && p.dispatch_id == *dispatch_id)?;
                let pin = record.lambda_pins.get(&pending.code_ref).copied();
                let named = state.hooks.lambdas.get(&pending.code_ref).cloned();
                Some((pending.clone(), named, pin))
            });
            let Ok((Some((pending, named, pin)), seen)) = live else {
                return;
            };
            if !seen.wait_durable() || claim.abort.load(Ordering::SeqCst) {
                return;
            }
            let abort = Arc::clone(&claim.abort);
            let outcome = execute_pending_lambda(&sp, &store, &pending, named.as_ref(), pin.as_ref(), abort);
            if claim.abort.load(Ordering::SeqCst) {
                return;
            }
            let staged = store.staged(|state, mut stage| {
                let tx = Tx::at(crate::ids::stamp());
                let before = state.clone();
                if let Some(record) = state.programs.records.get_mut(prog_id) {
                    let had = record
                        .pending_lambdas
                        .iter()
                        .position(|p| p.node == pending.node && p.dispatch_id == pending.dispatch_id);
                    let Some(pos) = had else {
                        return;
                    };
                    record.pending_lambdas.remove(pos);
                } else {
                    return;
                }
                let event = match &outcome {
                    Ok((output, verdict)) => Event::LambdaCompleted {
                        node: NodeId(pending.node.clone()),
                        dispatch_id: pending.dispatch_id,
                        output: output.clone(),
                        verdict: *verdict,
                    },
                    Err(error) => Event::LambdaFailed {
                        node: NodeId(pending.node.clone()),
                        dispatch_id: pending.dispatch_id,
                        error: error.clone(),
                    },
                };
                let saved = step_program(state, prog_id, event, tx)
                    .is_ok_and(|effects| stage.save_then(state, effects.and(Effects::wake())).is_ok());
                if !saved {
                    *state = before;
                }
            });
            if let Ok(wait) = staged {
                let _ = wait.wait();
            }
        }));
    }
    tasks
}

fn execute_pending_lambda(
    spawner: &Spawner,
    shared: &Store,
    pending: &PendingLambda,
    named: Option<&crate::hooks::NamedLambda>,
    pin: Option<&[u8; 32]>,
    abort: Arc<AtomicBool>,
) -> Result<(Value, Verdict), String> {
    let named = named.ok_or_else(|| format!("Named lambda '{}' no longer exists.", pending.code_ref))?;
    check_runtime(&pending.node, &pending.code_ref, pending.runtime, named)?;
    verify_pin(pin, named)?;
    let image = crate::runtime::worker_image()
        .ok_or_else(|| "No pinned worker image configured for workflow lambda execution.".to_owned())?;
    let validated = crate::lambdas::LambdaRequest {
        runtime: pending.runtime,
        code: named.code.clone(),
        input: pending.input.clone(),
        timeout_seconds: Some(u64::from(pending.timeout_seconds)),
        memory_mb: pending.memory_mb.map(u64::from).or(named.memory_mb),
    }
    .validate()
    .map_err(|err| err.to_string())?;
    let network = crate::lambdas::NetworkPolicy {
        allowed_origins: named.allowed_origins.clone(),
        secret_headers: named.secret_headers.clone(),
        grant_scope: None,
    };
    let net = (!network.is_empty()).then(|| (Some(shared.clone()), network));
    let res = crate::lambdas::run_with_isolation_network_abort(
        spawner,
        crate::engine::isolation(),
        &image,
        validated,
        net,
        Some(abort),
    )
    .map_err(|err| err.to_string())?;
    if !res.ok {
        return Err(if res.stderr.trim().is_empty() {
            format!("Workflow lambda '{}' exited with {:?}", pending.code_ref, res.exit_code)
        } else {
            res.stderr.trim().to_owned()
        });
    }
    Ok(parse_lambda_result(res.json, res.stdout))
}

fn parse_lambda_result(json_val: Option<Value>, stdout: String) -> (Value, Verdict) {
    if let Some(val) = json_val {
        return extract_verdict(val);
    }
    (Value::String(stdout.trim().to_owned()), Verdict::Done)
}

fn parse_turn_result(reply: &str) -> (Value, Verdict) {
    let trimmed = reply.trim();
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        return extract_verdict(val);
    }
    // Check for a trailing fenced ```json ... ``` block.
    if let Some(start) = trimmed.rfind("```json")
        && let Some(rest) = trimmed.get(start + 7..)
        && let Some(end) = rest.find("```")
        && let Ok(val) = serde_json::from_str::<Value>(rest[..end].trim())
    {
        return extract_verdict(val);
    }
    (Value::String(trimmed.to_owned()), Verdict::Done)
}

fn extract_verdict(val: Value) -> (Value, Verdict) {
    if let Some(obj) = val.as_object()
        && let Some(v_str) = obj.get("verdict").and_then(Value::as_str)
    {
        let verdict = match v_str.trim().to_ascii_lowercase().as_str() {
            "continue" => Some(Verdict::Continue),
            "done" => Some(Verdict::Done),
            "reject" => Some(Verdict::Reject),
            _ => None,
        };
        if let Some(verdict) = verdict {
            let output = obj.get("output").cloned().unwrap_or(val);
            return (output, verdict);
        }
    }
    (val, Verdict::Done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use control_program::{Edge, Node, PortSpec, PortType, ProgramBudget};

    #[test]
    fn interception_observes_dispatch_and_cancellation_in_order_and_holds_effects() {
        use control_effect::machine::{Durability, Stamp};
        let node = NodeId::new("review");
        let plans = [
            Effect::DispatchLambda {
                node: node.clone(),
                dispatch_id: 7,
                runtime: LambdaRuntime::Sh,
                code_ref: "check".into(),
                input: Value::Null,
                timeout_seconds: 5,
                memory_mb: 128,
            },
            Effect::CancelLambda { node },
        ]
        .into_iter()
        .enumerate()
        .map(|(i, effect)| Plan {
            stamp: Stamp {
                resource: "example".into(),
                generation: 1,
                revision: i as u64 + 1,
            },
            durability: [Durability::Intent, Durability::None][i],
            effect,
        })
        .collect();
        let mut revisions = Vec::new();
        let effects = apply_program_effects(&mut State::default(), "example", plans, Tx::at(1), |plan| {
            revisions.push(plan.stamp.revision);
            (plan.durability == Durability::Intent).then(Effects::wake)
        })
        .unwrap();
        assert_eq!(revisions, [1, 2]);
        assert!(!effects.after_held_save(&Err::<(), _>("refused")).wake);
    }

    #[test]
    fn program_submit_reconciles_turn_and_lambda_and_ganglion_end_to_end() {
        let mut state = State::default();
        let tx = Tx::at(1_700_000_000_000_000_000);
        // Register named lambda referenced by the workflow.
        let _ = crate::hooks::lambda_set(
            &mut state,
            &json!({"name": "score_py", "runtime": "python", "code": "print('{\"verdict\":\"done\",\"output\":42}')"}),
        )
        .unwrap();

        let program = Program {
            id: "wf-demo".into(),
            version: 1,
            nodes: vec![
                Node {
                    id: NodeId("watch".into()),
                    kind: NodeKind::Ganglion {
                        watch_ref: "room:general".into(),
                        threshold: None,
                    },
                    inputs: vec![],
                    outputs: vec![PortSpec {
                        name: "event".into(),
                        ty: PortType::Json,
                    }],
                },
                Node {
                    id: NodeId("score".into()),
                    kind: NodeKind::Lambda {
                        runtime: LambdaRuntime::Python,
                        code_ref: "score_py".into(),
                        timeout_seconds: 15,
                        memory_mb: Some(128),
                        cache_key: None,
                    },
                    inputs: vec![PortSpec {
                        name: "in".into(),
                        ty: PortType::Json,
                    }],
                    outputs: vec![PortSpec {
                        name: "out".into(),
                        ty: PortType::Json,
                    }],
                },
                Node {
                    id: NodeId("review".into()),
                    kind: NodeKind::Turn {
                        role: "reviewer".into(),
                        prompt: "Review the scored payload".into(),
                        model_hint: None,
                        cache_key: None,
                    },
                    inputs: vec![PortSpec {
                        name: "in".into(),
                        ty: PortType::Json,
                    }],
                    outputs: vec![PortSpec {
                        name: "out".into(),
                        ty: PortType::Text,
                    }],
                },
            ],
            edges: vec![
                Edge {
                    from_node: NodeId("watch".into()),
                    from_port: "event".into(),
                    to_node: NodeId("score".into()),
                    to_port: "in".into(),
                },
                Edge {
                    from_node: NodeId("score".into()),
                    from_port: "out".into(),
                    to_node: NodeId("review".into()),
                    to_port: "in".into(),
                },
            ],
            budget: ProgramBudget {
                max_turns: 4,
                max_ganglion_ticks: 10,
                max_parallel: 2,
                max_splices: 1,
            },
        };

        // Dry-run validates without mutating state.
        let dry = submit_dry_run(&state, &json!({"program": program})).unwrap();
        assert_eq!(dry["valid"], true);
        assert!(state.programs.is_empty());

        // Submit starts the ganglion node.
        let (submitted, _) = submit(&mut state, &json!({"program": program}), tx).unwrap();
        assert_eq!(submitted["status"], "running");
        assert!(state.programs.records["wf-demo"].active_ganglia.contains_key("watch"));

        // Posting to #general triggers the room-backed ganglion during reconcile -> queues PendingLambda.
        crate::rooms::tool(
            &mut state,
            "control_room_post",
            &json!({"room": "general", "message": "new alert"}),
        )
        .unwrap();
        reconcile(&mut state, |_: &mut State| Ok(())).unwrap();
        let record = &state.programs.records["wf-demo"];
        assert_eq!(record.created_unix, 1_700_000_000);
        assert!(record.updated_unix >= record.created_unix);
        assert_eq!(record.pending_lambdas.len(), 1);
        let pending = state
            .programs
            .records
            .get_mut("wf-demo")
            .unwrap()
            .pending_lambdas
            .remove(0);
        assert_eq!(pending.code_ref, "score_py");
        let key = ("wf-demo".to_owned(), pending.node.clone(), pending.dispatch_id);
        let guard = ClaimGuard::try_claim(key.clone()).unwrap();
        let mut aborts = Effects::none();
        let mut intents = vec![pending.clone()];
        cancel_pending("wf-demo", &mut intents, Some("score"), &mut aborts);
        assert!(intents.is_empty());
        assert!(!guard.abort.load(Ordering::SeqCst));
        let original = guard.abort.clone();
        drop(guard);
        let replacement = ClaimGuard::try_claim(key).unwrap();
        crate::store::perform(aborts.after_held_save(&Ok::<_, ()>(())));
        assert!(original.load(Ordering::SeqCst));
        assert!(!replacement.abort.load(Ordering::SeqCst));
        drop(replacement);

        let mut replacement = state.hooks.lambdas["score_py"].clone();
        let serialized = serde_json::to_vec(&state.programs.records["wf-demo"]).unwrap();
        let restored: ProgramRecord = serde_json::from_slice(&serialized).unwrap();
        let pin = restored.lambda_pins.get("score_py");
        verify_pin(pin, &replacement).unwrap();
        assert!(verify_pin(None, &replacement).is_err());
        replacement.code.push_str("\nprint(1)");
        assert!(verify_pin(pin, &replacement).is_err());
        replacement = state.hooks.lambdas["score_py"].clone();
        let origin = crate::web_access::Origin::try_from("https://example.com".to_owned()).unwrap();
        replacement.allowed_origins.push(origin);
        assert!(verify_pin(pin, &replacement).is_err());
        replacement.runtime = LambdaRuntime::Sh;
        assert!(check_runtime(&pending.node, &pending.code_ref, pending.runtime, &replacement).is_err());

        // Completing the lambda dispatches the downstream Turn node.
        let _ = step_program(
            &mut state,
            "wf-demo",
            Event::LambdaCompleted {
                node: NodeId("score".into()),
                dispatch_id: pending.dispatch_id,
                output: json!({"score": 42}),
                verdict: Verdict::Done,
            },
            tx,
        )
        .unwrap();
        assert_eq!(state.programs.records["wf-demo"].active_turns.len(), 1);
        let active_turn = state.programs.records["wf-demo"]
            .active_turns
            .values()
            .next()
            .unwrap()
            .clone();

        // Mark the Control Run completed -> reconcile finishes the workflow program!
        let run_idx = state
            .runtime
            .runs
            .iter()
            .position(|r| r.id().as_str() == active_turn.run_id)
            .unwrap();
        let run = &mut state.runtime.runs[run_idx];
        run.status = RunStatus::Completed;
        run.result = r#"{"verdict":"done","output":"approved"}"#.into();

        reconcile(&mut state, |_: &mut State| Ok(())).unwrap();
        let detail = status_read(&state, &json!({"id": "wf-demo"})).unwrap();
        assert_eq!(detail["status"], "completed");
        assert_eq!(detail["outputs"]["review"], "approved");

        let source = json!({"from_output":{"program":"wf-demo","node":"review"}});
        assert_eq!(signal_input(&state.programs, &source).unwrap(), "approved");
        let mut ambiguous = source;
        ambiguous["payload"] = json!("override");
        assert!(signal_input(&state.programs, &ambiguous).is_err());

        // Do not reuse a workflow id while a completion could still arrive.
        let guard = ClaimGuard::try_claim(("wf-demo".into(), "score".into(), 7)).unwrap();
        let remove = json!({"id": "wf-demo", "action": "remove"});
        assert!(control(&mut state, &remove, tx).is_err());
        drop(guard);
        let (removed, _) = control(&mut state, &remove, tx).unwrap();
        assert_eq!(removed["removed"], true);
        assert!(state.programs.is_empty());
    }

    #[test]
    fn claim_guard_releases_on_drop_and_cancel_aborts_in_flight_lambda_and_waiting_turn() {
        let key = ("wf-cancel".to_owned(), "step".to_owned(), 7);
        let guard = ClaimGuard::try_claim(key.clone()).expect("first claim succeeds");
        assert!(ClaimGuard::try_claim(key.clone()).is_none());
        assert!(!guard.abort.load(Ordering::SeqCst));
        let mut effects = Effects::none();
        effects.abort_lambda(LambdaAbort(guard.abort.clone()));
        crate::store::perform(effects.after_held_save(&Err::<(), _>("refused")));
        assert!(!guard.abort.load(Ordering::SeqCst));
        let mut effects = Effects::none();
        effects.abort_lambda(LambdaAbort(guard.abort.clone()));
        let released = effects.after_held_save(&Ok::<_, ()>(()));
        assert!(!guard.abort.load(Ordering::SeqCst));
        crate::store::perform(released);
        assert!(guard.abort.load(Ordering::SeqCst));
        drop(guard);
        // After Drop (simulating spawn rejection, panic, or completion), key is immediately re-claimable.
        let second = ClaimGuard::try_claim(key).expect("released on drop");
        drop(second);

        // Waiting turn is cancelled cleanly via lifecycle::request_cancel.
        let mut state = State::default();
        let tx = Tx::at(1_700_000_000_000_000_000);
        let prog = Program {
            id: "wf-wait".into(),
            version: 1,
            nodes: vec![Node {
                id: NodeId("t1".into()),
                kind: NodeKind::Turn {
                    role: "worker".into(),
                    prompt: "Do work".into(),
                    model_hint: None,
                    cache_key: None,
                },
                inputs: vec![],
                outputs: vec![PortSpec {
                    name: "out".into(),
                    ty: PortType::Text,
                }],
            }],
            edges: vec![],
            budget: ProgramBudget {
                max_turns: 2,
                max_ganglion_ticks: 0,
                max_parallel: 1,
                max_splices: 0,
            },
        };
        let _ = submit(&mut state, &json!({"program": prog}), tx).unwrap();
        let run_id = state.programs.records["wf-wait"]
            .active_turns
            .values()
            .next()
            .unwrap()
            .run_id
            .clone();
        let run_idx = state
            .runtime
            .runs
            .iter()
            .position(|r| r.id().as_str() == run_id)
            .unwrap();
        state.runtime.runs[run_idx].status = RunStatus::Waiting;

        let _ = control(&mut state, &json!({"id": "wf-wait", "action": "cancel"}), tx).unwrap();
        assert_eq!(state.runtime.runs[run_idx].status, RunStatus::Cancelled);
    }
}
