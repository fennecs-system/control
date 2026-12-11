//! Two-tier typed hooks for Control:
//!
//! - **Tier A (in-process, ~0 ms):** Verified loop-free [`control_policy::PolicyBundle`]
//!   ("Control eBPF") checked against all 5 TCB safety invariants via
//!   [`control_policy::verify_bundle`] before admission, evaluated purely in Rust
//!   for provider routing, effort selection, and stop-check decisions.
//! - **Tier B (lifted effect, sandboxed):** Named reusable ephemeral lambdas
//!   bound to a chat's `pre_turn` and/or `post_turn` lifecycle points, executed
//!   strictly outside the [`crate::store::Store`] lock via [`crate::lambdas`].

use crate::State;
use crate::accounts::Chooser;
use crate::application::effects::Effects;
use crate::backend::Backend;
use crate::lambdas::{LambdaRequest, Runtime, ValidatedLambda};
use crate::providers::Target;
use crate::usage::{Activity, Attempt};
use control_effect::spawn::Spawner;
use control_isolation::Isolation;
use control_policy::{
    EffortContext, EffortLevel, PolicyBundle, ProviderChoice, ProviderContext, SafetyBounds, StopContext, StopDecision,
    VerificationReport, evaluate_choose_effort, evaluate_choose_provider, evaluate_stop_check, verify_bundle,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{borrow::Cow, collections::BTreeMap};

pub const MAX_NAMED_LAMBDAS: usize = 64;
pub const MAX_HOOK_NOTE_CHARS: usize = 4_000;
pub const MAX_HOOK_METRICS: usize = 32;
pub const MAX_DESCRIPTION_CHARS: usize = 240;
pub const MAX_SIGNAL_POSTS: usize = 8;
pub const MAX_SIGNAL_TEXT_CHARS: usize = 2_000;
pub const MAX_DEFER_SECONDS: u64 = 86_400;

pub fn valid_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=64).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_')
}

/// A named reusable lambda snippet persisted in node state and referenced by
/// chat hooks or declarative factory blueprints.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NamedLambda {
    pub name: String,
    pub runtime: Runtime,
    pub code: String,
    pub timeout_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mb: Option<u64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_origins: Vec<crate::web_access::Origin>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_headers: Vec<crate::lambdas::SecretHeader>,
}

impl NamedLambda {
    pub fn to_request(&self, input: Value) -> LambdaRequest {
        LambdaRequest {
            runtime: self.runtime,
            code: self.code.clone(),
            input,
            timeout_seconds: Some(self.timeout_seconds),
            memory_mb: self.memory_mb,
        }
    }

    pub(crate) fn summary(&self) -> Value {
        let mut obj = json!({
            "name": self.name,
            "runtime": self.runtime.as_str(),
            "timeout_seconds": self.timeout_seconds,
            "memory_mb": self.memory_mb.unwrap_or_else(|| u64::from(self.runtime.default_memory_mb())),
            "code_bytes": self.code.len(),
            "description": self.description,
        });
        if !self.allowed_origins.is_empty() {
            obj["allowed_origins"] = json!(
                self.allowed_origins
                    .iter()
                    .map(crate::web_access::Origin::as_str)
                    .collect::<Vec<_>>()
            );
        }
        if !self.secret_headers.is_empty() {
            obj["secret_headers"] = json!(
                self.secret_headers
                    .iter()
                    .map(crate::lambdas::SecretHeader::operator_summary)
                    .collect::<Vec<_>>()
            );
        }
        obj
    }

    /// Model-visible metadata for `control_lambda_run list_named=true`: never
    /// reveals source code or vault secret header bindings.
    pub(crate) fn worker_summary(&self) -> Value {
        let mut obj = json!({
            "name": self.name,
            "runtime": self.runtime.as_str(),
            "timeout_seconds": self.timeout_seconds,
            "description": self.description,
        });
        if !self.allowed_origins.is_empty() {
            obj["allowed_origins"] = json!(
                self.allowed_origins
                    .iter()
                    .map(crate::web_access::Origin::as_str)
                    .collect::<Vec<_>>()
            );
        }
        obj
    }
}

/// Node-wide hook registry persisted in [`State::hooks`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Registry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<PolicyBundle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_bounds: Option<SafetyBounds>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub lambdas: BTreeMap<String, NamedLambda>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_pre_turn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_post_turn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal_room: Option<String>,
}

impl Registry {
    pub fn is_empty(&self) -> bool {
        self.policy.is_none()
            && self.policy_bounds.is_none()
            && self.lambdas.is_empty()
            && self.default_pre_turn.is_none()
            && self.default_post_turn.is_none()
            && self.signal_room.is_none()
    }

    pub fn effective_bounds(&self) -> SafetyBounds {
        self.policy_bounds.unwrap_or_default()
    }

    pub fn references_default(&self, lambda: &str) -> bool {
        self.default_pre_turn.as_deref() == Some(lambda) || self.default_post_turn.as_deref() == Some(lambda)
    }
}

/// Per-chat hook bindings persisted on [`crate::application::conversations::Session`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ChatHooks {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_turn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_turn: Option<String>,
}

impl ChatHooks {
    pub fn is_empty(&self) -> bool {
        self.pre_turn.is_none() && self.post_turn.is_none()
    }

    pub fn references(&self, lambda: &str) -> bool {
        self.pre_turn.as_deref() == Some(lambda) || self.post_turn.as_deref() == Some(lambda)
    }
}

// ---------------------------------------------------------------------------
// Operator MCP read/write operations (Tier A policy + Tier B registry/bindings)
// ---------------------------------------------------------------------------

pub(crate) fn policy_get(state: &State) -> Value {
    let bounds = state.hooks.effective_bounds();
    match &state.hooks.policy {
        Some(bundle) => {
            let report = verify_bundle(bundle, &bounds);
            json!({
                "active": true,
                "verified": report.is_verified(),
                "policy": bundle,
                "bounds": bounds,
                "invariants": report.results.iter().map(|r| json!({
                    "invariant": r.invariant,
                    "passed": r.passed,
                })).collect::<Vec<_>>(),
            })
        }
        None => json!({
            "active": false,
            "verified": true,
            "policy": Value::Null,
            "bounds": bounds,
            "invariants": [],
        }),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicySetArgs {
    policy: Option<PolicyBundle>,
    #[serde(default)]
    bounds: Option<SafetyBounds>,
}

pub(crate) fn policy_set(state: &mut State, args: &Value) -> Result<(Value, Effects), Cow<'static, str>> {
    let input: PolicySetArgs = serde_json::from_value(args.clone()).map_err(|err| {
        Cow::Owned(format!(
            "Invalid policy request (expected policy and optional bounds): {err}"
        ))
    })?;
    let Some(bundle) = input.policy else {
        state.hooks.policy = None;
        state.hooks.policy_bounds = input.bounds;
        return Ok((policy_get(state), Effects::none()));
    };
    let bounds = input.bounds.unwrap_or_default();
    let report = verify_bundle(&bundle, &bounds);
    if !report.is_verified() {
        return Err(Cow::Owned(format_verification_failure(&report)));
    }
    state.hooks.policy = Some(bundle);
    state.hooks.policy_bounds = input.bounds;
    Ok((policy_get(state), Effects::none()))
}

fn format_verification_failure(report: &VerificationReport) -> String {
    if let Some(err) = &report.validation_error {
        return format!("Policy rejected by static validation: {err}");
    }
    let failed: Vec<String> = report
        .counterexamples()
        .map(|ce| {
            format!(
                "{:?} violated (output={}, assignment={:?})",
                ce.invariant, ce.actual_output, ce.assignment
            )
        })
        .collect();
    format!("Policy rejected by safety verifier: {}", failed.join("; "))
}

pub(crate) fn hooks_list(state: &State) -> Value {
    let lambdas: Vec<Value> = state.hooks.lambdas.values().map(NamedLambda::summary).collect();
    let bindings: Vec<Value> = state
        .chats
        .iter()
        .filter_map(|chat| {
            let hooks = chat.hooks.as_ref().filter(|h| !h.is_empty())?;
            Some(json!({
                "chat_id": chat.id,
                "title": crate::callsigns::name_or_id(&state.chats, &chat.id),
                "pre_turn": hooks.pre_turn,
                "post_turn": hooks.post_turn,
            }))
        })
        .collect();
    json!({
        "lambdas": lambdas,
        "lambda_count": state.hooks.lambdas.len(),
        "lambda_limit": MAX_NAMED_LAMBDAS,
        "bindings": bindings,
        "defaults": {
            "pre_turn": state.hooks.default_pre_turn,
            "post_turn": state.hooks.default_post_turn,
            "signal_room": state.hooks.signal_room,
        },
        "policy_active": state.hooks.policy.is_some(),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LambdaSetArgs {
    name: String,
    #[serde(default)]
    runtime: Option<Runtime>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    timeout_seconds: Option<u64>,
    #[serde(default)]
    memory_mb: Option<u64>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    allowed_origins: Vec<String>,
    #[serde(default)]
    secret_headers: Vec<crate::lambdas::SecretHeader>,
}

pub(crate) fn lambda_set(state: &mut State, args: &Value) -> Result<(Value, Effects), Cow<'static, str>> {
    let input: LambdaSetArgs = serde_json::from_value(args.clone())
        .map_err(|err| Cow::Owned(format!("Invalid hook lambda payload: {err}")))?;
    if !valid_name(&input.name) {
        return Err(Cow::Borrowed(
            "Lambda name must be 1..=64 lowercase ASCII letters, digits, '-' or '_', starting with a letter.",
        ));
    }

    // Deleting when `code` is omitted or explicitly null.
    let Some(code) = input.code else {
        if input.runtime.is_some()
            || input.timeout_seconds.is_some()
            || input.memory_mb.is_some()
            || input.description.is_some()
        {
            return Err(Cow::Borrowed(
                "Removing a named lambda accepts only `name` (with `code: null`).",
            ));
        }
        if state.hooks.references_default(&input.name) {
            return Err(Cow::Owned(format!(
                "Cannot remove lambda '{}': bound as a node default hook. Clear it with control_hooks_defaults first.",
                input.name
            )));
        }
        let bound_chats: Vec<&str> = state
            .chats
            .iter()
            .filter(|chat| chat.hooks.as_ref().is_some_and(|h| h.references(&input.name)))
            .map(|chat| chat.id.as_str())
            .collect();
        if !bound_chats.is_empty() {
            return Err(Cow::Owned(format!(
                "Cannot remove lambda '{}': still bound on chat(s) {}. Unbind with control_chat_hooks first.",
                input.name,
                bound_chats.join(", ")
            )));
        }
        let removed = state.hooks.lambdas.remove(&input.name).is_some();
        return Ok((
            json!({"name": input.name, "removed": removed, "lambda_count": state.hooks.lambdas.len()}),
            Effects::none(),
        ));
    };

    let runtime = input.runtime.ok_or(Cow::Borrowed(
        "Registering a named lambda requires `runtime` and `code`.",
    ))?;
    let description = input.description.unwrap_or_default().trim().to_owned();
    if description.chars().count() > MAX_DESCRIPTION_CHARS {
        return Err(Cow::Owned(format!(
            "Lambda description must be at most {MAX_DESCRIPTION_CHARS} characters."
        )));
    }
    let validated = LambdaRequest {
        runtime,
        code,
        input: Value::Null,
        timeout_seconds: input.timeout_seconds,
        memory_mb: input.memory_mb,
    }
    .validate()
    .map_err(|err| Cow::Owned(err.to_string()))?;

    let network = crate::lambdas::NetworkPolicy::validate(&input.allowed_origins, input.secret_headers)
        .map_err(|err| Cow::Owned(err.to_string()))?;

    if !state.hooks.lambdas.contains_key(&input.name) && state.hooks.lambdas.len() >= MAX_NAMED_LAMBDAS {
        return Err(Cow::Owned(format!(
            "Named lambda limit reached ({MAX_NAMED_LAMBDAS}); remove an unused lambda first."
        )));
    }
    let stored = NamedLambda {
        name: input.name.clone(),
        runtime: validated.runtime,
        code: validated.code,
        timeout_seconds: validated.timeout_seconds,
        memory_mb: input.memory_mb,
        description,
        allowed_origins: network.allowed_origins,
        secret_headers: network.secret_headers,
    };
    let summary = stored.summary();
    state.hooks.lambdas.insert(input.name, stored);
    Ok((
        json!({"ok": true, "lambda": summary, "lambda_count": state.hooks.lambdas.len()}),
        Effects::none(),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DefaultsArgs {
    #[serde(default, deserialize_with = "deserialize_patch")]
    pre_turn: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    post_turn: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    signal_room: Option<Option<String>>,
}

pub(crate) fn defaults_set(state: &mut State, args: &Value) -> Result<(Value, Effects), Cow<'static, str>> {
    let input: DefaultsArgs = serde_json::from_value(args.clone())
        .map_err(|err| Cow::Owned(format!("Invalid hook defaults request: {err}")))?;
    if input.pre_turn.is_none() && input.post_turn.is_none() && input.signal_room.is_none() {
        return Err(Cow::Borrowed(
            "Specify at least one of `pre_turn`, `post_turn`, or `signal_room`.",
        ));
    }
    for requested in [
        input.pre_turn.as_ref().and_then(|v| v.as_deref()),
        input.post_turn.as_ref().and_then(|v| v.as_deref()),
    ]
    .into_iter()
    .flatten()
    {
        if !state.hooks.lambdas.contains_key(requested) {
            return Err(Cow::Owned(format!(
                "Unknown named lambda '{requested}'; register it with control_hooks_lambda_set first."
            )));
        }
    }
    if let Some(Some(room)) = &input.signal_room
        && !crate::rooms::valid(room)
    {
        return Err(Cow::Borrowed(
            "Invalid signal_room name; use 'general', 'engineering', 'research', or '<channel>/<chat_id>'.",
        ));
    }
    if let Some(pre) = input.pre_turn {
        state.hooks.default_pre_turn = pre;
    }
    if let Some(post) = input.post_turn {
        state.hooks.default_post_turn = post;
    }
    if let Some(room) = input.signal_room {
        state.hooks.signal_room = room;
    }
    Ok((
        json!({
            "ok": true,
            "defaults": {
                "pre_turn": state.hooks.default_pre_turn,
                "post_turn": state.hooks.default_post_turn,
                "signal_room": state.hooks.signal_room,
            }
        }),
        Effects::none(),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChatHooksArgs {
    id: String,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pre_turn: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    post_turn: Option<Option<String>>,
}

fn deserialize_patch<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

pub(crate) fn chat_hooks_set(state: &mut State, args: &Value) -> Result<(Value, Effects), Cow<'static, str>> {
    let input: ChatHooksArgs =
        serde_json::from_value(args.clone()).map_err(|err| Cow::Owned(format!("Invalid chat hooks request: {err}")))?;
    if input.pre_turn.is_none() && input.post_turn.is_none() {
        return Err(Cow::Borrowed("Specify at least one of `pre_turn` or `post_turn`."));
    }
    for requested in [
        input.pre_turn.as_ref().and_then(|v| v.as_deref()),
        input.post_turn.as_ref().and_then(|v| v.as_deref()),
    ]
    .into_iter()
    .flatten()
    {
        if !state.hooks.lambdas.contains_key(requested) {
            return Err(Cow::Owned(format!(
                "Unknown named lambda '{requested}'; register it with control_hooks_lambda_set first."
            )));
        }
    }
    let Some(chat) = state.chats.iter_mut().find(|c| c.id == input.id) else {
        return Err(Cow::Borrowed("Chat not found."));
    };
    let mut updated = chat.hooks.clone().unwrap_or_default();
    if let Some(pre) = input.pre_turn {
        updated.pre_turn = pre;
    }
    if let Some(post) = input.post_turn {
        updated.post_turn = post;
    }
    chat.hooks = (!updated.is_empty()).then_some(updated.clone());
    chat.revision = chat.revision.saturating_add(1);
    Ok((
        json!({
            "ok": true,
            "id": input.id,
            "pre_turn": updated.pre_turn,
            "post_turn": updated.post_turn,
        }),
        Effects::none(),
    ))
}

// ---------------------------------------------------------------------------
// Tier A pure evaluation helpers (in-process, ~0 ms)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PolicyPreTurn {
    pub provider_choice: ProviderChoice,
    pub effort: EffortLevel,
    pub target: Option<Target>,
}

pub(crate) fn evaluate_policy_pre_turn(
    state: &State,
    backend: Backend,
    account: &crate::accounts::AccountName,
    retry_count: u32,
    is_critical_path: bool,
) -> Option<PolicyPreTurn> {
    let bundle = state.hooks.policy.as_ref()?;
    let cooling = crate::providers::accounts::cooling(&state.runtime, backend);
    let primary_cooling = cooling(account);
    let fallback_available = resolve_policy_target(state, backend, &ProviderChoice::Fallback).is_some();
    let provider_ctx = ProviderContext {
        primary_cooling,
        primary_headroom_pct: if primary_cooling { 0 } else { 100 },
        fallback_available,
        budget_remaining_pct: 100,
    };
    let effort_ctx = EffortContext {
        budget_remaining_pct: 100,
        retry_count,
        context_used_pct: 0,
        is_critical_path,
    };
    let provider_choice = evaluate_choose_provider(&bundle.choose_provider, &provider_ctx);
    let effort = evaluate_choose_effort(&bundle.choose_effort, &effort_ctx);
    let target = resolve_policy_target(state, backend, &provider_choice);
    Some(PolicyPreTurn {
        provider_choice,
        effort,
        target,
    })
}

/// Maps a Tier A [`EffortLevel`] onto the local agent step cap (bounded by `1..=1024`).
pub(crate) fn apply_effort_step_budget(base_steps: usize, effort: Option<EffortLevel>) -> usize {
    match effort {
        None | Some(EffortLevel::Medium) => base_steps,
        Some(EffortLevel::Low) => (base_steps / 2).max(1),
        Some(EffortLevel::High) => base_steps.saturating_mul(3).saturating_div(2).min(1024),
    }
}

/// Composes the final model input with any Tier A effort directive and Tier B
/// `pre_turn` untrusted hook note so managed (`context_trace`) and unmanaged
/// turns both receive them.
pub(crate) fn compose_model_input(base: String, effort: Option<EffortLevel>, pre_turn_note: Option<&str>) -> String {
    let mut prefixes = Vec::new();
    match effort {
        Some(EffortLevel::Low) => {
            prefixes.push("[policy: effort=low — conserve tokens and conclude concisely]".to_owned());
        }
        Some(EffortLevel::High) => {
            prefixes.push("[policy: effort=high — verify thoroughly before concluding]".to_owned());
        }
        None | Some(EffortLevel::Medium) => {}
    }
    if let Some(note) = pre_turn_note.filter(|s| !s.trim().is_empty()) {
        prefixes.push(format!("[pre_turn hook note (untrusted)]\n{note}"));
    }
    if prefixes.is_empty() {
        base
    } else {
        format!("{}\n\n{base}", prefixes.join("\n\n"))
    }
}

/// Merges `pre_turn` / `post_turn` hook activity records into an attempt's
/// authoritative live activity list (updating by `id` if already present).
pub(crate) fn merge_hook_activity(live: &mut Vec<Activity>, hook_activity: Vec<Activity>) {
    for item in hook_activity {
        if let Some(existing) = live.iter_mut().find(|a| a.id == item.id) {
            *existing = item;
        } else {
            live.push(item);
        }
    }
}

/// Evaluates the active verified `stop_check` policy, if one is installed.
#[allow(dead_code)]
pub(crate) fn evaluate_policy_stop_check(
    state: &State,
    consecutive_stop_refusals: u32,
    open_claims: u32,
    pending_tests: bool,
    budget_remaining_pct: u8,
) -> Option<StopDecision> {
    let bundle = state.hooks.policy.as_ref()?;
    Some(evaluate_stop_check(
        &bundle.stop_check,
        &StopContext {
            consecutive_stop_refusals,
            open_claims,
            pending_tests,
            budget_remaining_pct: budget_remaining_pct.min(control_policy::MAX_PERCENT),
        },
    ))
}

fn target_ready(target: &Target) -> bool {
    #[cfg(test)]
    {
        let _ = target;
        true
    }
    #[cfg(not(test))]
    {
        target.backend == Backend::Local || target.backend.image().is_some()
    }
}

/// Validates and admits a hook-suggested model selector without bypassing
/// provider availability, account admission, or image readiness.
pub(crate) fn resolve_hook_target(state: &State, current_backend: Backend, selector: &str) -> Option<Target> {
    let chosen =
        crate::providers::selection::choose(&state.runtime, Chooser::Operator, current_backend, selector).ok()?;
    let target = crate::providers::selection::admit(&state.runtime, Chooser::Operator, &chosen).ok()?;
    target_ready(&target).then_some(target)
}

/// Resolves any Tier A [`ProviderChoice`] into a concrete admitted [`Target`].
pub(crate) fn resolve_policy_target(
    state: &State,
    current_backend: Backend,
    choice: &ProviderChoice,
) -> Option<Target> {
    match choice {
        ProviderChoice::Prefer(selector) => {
            let trimmed = selector.trim();
            (!trimmed.is_empty())
                .then(|| resolve_hook_target(state, current_backend, trimmed))
                .flatten()
        }
        ProviderChoice::Fallback => admit_ranked(state, |m| m.backend != current_backend, |_, idx| (idx, 0u64)),
        ProviderChoice::CheapestAvailable => {
            let stats = observed_model_stats(state);
            admit_ranked(
                state,
                |_| true,
                |m, idx| {
                    let key = (m.backend.id(), m.model.clone());
                    let avg_tokens = stats.get(&key).map_or(u64::MAX, ModelStats::avg_billed_tokens);
                    ((cost_tier(m), avg_tokens), idx)
                },
            )
        }
        ProviderChoice::LowestLatency => {
            let stats = observed_model_stats(state);
            admit_ranked(
                state,
                |_| true,
                |m, idx| {
                    let key = (m.backend.id(), m.model.clone());
                    let avg_ms = stats.get(&key).map_or(u64::MAX, ModelStats::avg_elapsed_ms);
                    let remote_tie = u8::from(m.backend != Backend::Local);
                    ((avg_ms, remote_tie), idx)
                },
            )
        }
    }
}

#[derive(Default)]
struct ModelStats {
    elapsed_samples: u64,
    total_elapsed_ms: u64,
    token_samples: u64,
    total_billed_tokens: u64,
}

impl ModelStats {
    fn avg_elapsed_ms(&self) -> u64 {
        self.total_elapsed_ms
            .checked_div(self.elapsed_samples)
            .unwrap_or(u64::MAX)
    }

    fn avg_billed_tokens(&self) -> u64 {
        self.total_billed_tokens
            .checked_div(self.token_samples)
            .unwrap_or(u64::MAX)
    }
}

fn observed_model_stats(state: &State) -> BTreeMap<(&'static str, String), ModelStats> {
    const WINDOW_RUNS: usize = 256;
    let mut stats: BTreeMap<(&'static str, String), ModelStats> = BTreeMap::new();
    let runs = &state.runtime.runs;
    let start = runs.len().saturating_sub(WINDOW_RUNS);
    if let Some(recent) = runs.range(start..) {
        recent.for_each(|run| {
            for attempt in &run.attempts {
                if attempt.status != crate::usage::AttemptStatus::Completed || attempt.model.is_empty() {
                    continue;
                }
                let entry = stats.entry((attempt.backend.id(), attempt.model.clone())).or_default();
                if attempt.elapsed_ms > 0 {
                    entry.elapsed_samples = entry.elapsed_samples.saturating_add(1);
                    entry.total_elapsed_ms = entry.total_elapsed_ms.saturating_add(attempt.elapsed_ms);
                }
                if let Some(tokens) = &attempt.tokens {
                    let uncached = tokens.input_tokens.saturating_sub(tokens.cached_input_tokens);
                    let weighted = uncached.saturating_add(tokens.output_tokens.saturating_mul(4));
                    entry.token_samples = entry.token_samples.saturating_add(1);
                    entry.total_billed_tokens = entry.total_billed_tokens.saturating_add(weighted);
                }
            }
        });
    }
    stats
}

fn cost_tier(model: &crate::providers::Model) -> u8 {
    if model.backend == Backend::Local {
        return 0;
    }
    let id = model.model.to_ascii_lowercase();
    if ["mini", "nano", "haiku", "flash", "lite", "small"]
        .iter()
        .any(|k| id.contains(k))
    {
        1
    } else if ["sonnet", "fast"].iter().any(|k| id.contains(k)) {
        2
    } else if ["opus", "pro", "max"].iter().any(|k| id.contains(k)) {
        4
    } else {
        3
    }
}

fn admit_ranked<K: Ord>(
    state: &State,
    predicate: impl Fn(&crate::providers::Model) -> bool,
    rank: impl Fn(&crate::providers::Model, usize) -> K,
) -> Option<Target> {
    let mut candidates: Vec<(K, crate::providers::Model)> = crate::providers::choices(&state.runtime)
        .into_iter()
        .enumerate()
        .filter(|(_, m)| crate::providers::agent_capable(&state.runtime, m) && predicate(m))
        .map(|(idx, m)| (rank(&m, idx), m))
        .collect();
    candidates.sort_by(|(a, _), (b, _)| a.cmp(b));
    candidates.into_iter().find_map(|(_, model)| {
        let target = crate::providers::selection::admit(&state.runtime, Chooser::Operator, &model).ok()?;
        target_ready(&target).then_some(target)
    })
}

// ---------------------------------------------------------------------------
// Tier B lifted pre_turn / post_turn execution (runs strictly outside Store lock)
// ---------------------------------------------------------------------------

/// One configured provider/account/model slot visible to a `pre_turn` hook
/// (metadata only; never includes credentials or secrets).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSlot {
    pub backend: String,
    pub account: String,
    pub model: String,
    pub cooling: bool,
    pub default: bool,
    pub agent_usable: bool,
}

/// Compact token usage snapshot passed to `pre_turn` hooks. `unknown` is true
/// when any recent attempt had unrecorded or partial token accounting so
/// fail-closed plugins can distinguish unknown usage from zero.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageSnapshot {
    pub unknown: bool,
    pub window_1h_tokens: BTreeMap<String, u64>,
    pub window_24h_tokens: BTreeMap<String, u64>,
}

/// One recent post from the configured `signal_room` passed to `pre_turn` hooks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SignalPost {
    pub room: String,
    pub author: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json: Option<Value>,
}

/// One related chat's model and role within the same task tree, passed to
/// `pre_turn` hooks for affinity / anti-affinity (e.g. reviewer != producer
/// provider, or spreading a parallel spawn batch across providers).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerModel {
    pub chat_id: String,
    pub relation: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persona: Option<String>,
    pub model: String,
    pub active: bool,
}

const MAX_TEAM_MODELS: usize = 16;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreTurnInput {
    pub chat_id: String,
    pub run_id: String,
    pub attempt_index: usize,
    pub objective: String,
    pub current_model: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persona: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub team_models: Vec<PeerModel>,
    pub lenses: Vec<String>,
    pub is_bot: bool,
    pub retry_count: u32,
    pub unix_seconds: u64,
    pub local_hour: u8,
    pub local_minute: u8,
    pub available_models: Vec<ModelSlot>,
    pub usage: UsageSnapshot,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signals: Vec<SignalPost>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreTurnDecision {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub skip_reason: Option<String>,
    #[serde(default)]
    pub defer_seconds: Option<u64>,
    #[serde(default)]
    pub defer_reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PostTurnInput {
    pub chat_id: String,
    pub run_id: String,
    pub ok: bool,
    pub status: String,
    pub elapsed_ms: u64,
    pub model: String,
    pub reply_preview: String,
    pub input_tokens: Option<u64>,
    pub cached_input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PostTurnDecision {
    #[serde(default)]
    pub metrics: BTreeMap<String, f64>,
    #[serde(default)]
    pub note: Option<String>,
}

pub(crate) struct PreTurnPlan {
    pub policy: Option<PolicyPreTurn>,
    pub lambda: Option<(String, ValidatedLambda, crate::lambdas::NetworkPolicy)>,
}

pub(crate) struct PreTurnOutcome {
    pub policy_target: Option<Target>,
    pub effort: Option<EffortLevel>,
    pub model_selector: Option<String>,
    pub note: Option<String>,
    pub skip_reason: Option<String>,
    pub defer_seconds: Option<u64>,
    pub defer_reason: Option<String>,
    pub activity: Option<Activity>,
}

pub(crate) struct PostTurnPlan {
    pub name: String,
    pub lambda: ValidatedLambda,
    pub network: crate::lambdas::NetworkPolicy,
}

fn format_target_selector(backend: Backend, account: &str, model: &str) -> String {
    if account == "default" {
        format!("{}:{model}", backend.id())
    } else {
        format!("{}+{account}:{model}", backend.id())
    }
}

fn chat_model_selector(state: &State, chat: &crate::application::conversations::Session) -> Option<String> {
    if let Some(run_model) = state
        .runtime
        .runs
        .iter()
        .rev()
        .find(|r| r.chat_id.as_deref() == Some(chat.id.as_str()))
        .map(|r| match r.attempts.last() {
            Some(a) => format_target_selector(a.backend, a.account.as_str(), &a.model),
            None => format_target_selector(
                r.target.backend,
                r.target.account.as_str(),
                &r.target.model_or_default(),
            ),
        })
    {
        return Some(run_model);
    }
    chat.model.as_ref().map(ToString::to_string)
}

fn role_label(run: &crate::runtime::Run) -> &'static str {
    match run.persona.as_ref() {
        Some(p) if p.role == crate::delegation::Role::Judge => "judge",
        Some(p) if p.parent.is_some() || p.depth > 0 => "worker",
        _ => "lead",
    }
}

fn persona_label(
    chat: &crate::application::conversations::Session,
    run: Option<&crate::runtime::Run>,
) -> Option<String> {
    run.and_then(|r| r.persona.as_ref()?.bundle.as_ref().map(|b| b.name.clone()))
        .or_else(|| chat.persona.clone())
}

fn parent_model_for(state: &State, chat: &crate::application::conversations::Session) -> Option<String> {
    let parent_id = chat.parent_chat.as_deref()?;
    let parent = state.chats.iter().find(|c| c.id == parent_id)?;
    chat_model_selector(state, parent)
}

fn team_models_for(state: &State, chat: &crate::application::conversations::Session) -> Vec<PeerModel> {
    let subtree = crate::chat::Lineage::of(&state.chats).team(&chat.id);
    let mut peers: Vec<(u8, PeerModel)> = Vec::new();
    for peer in state.chats.iter() {
        if peer.id == chat.id || !subtree.contains(peer.id.as_str()) {
            continue;
        }
        let Some(model) = chat_model_selector(state, peer) else {
            continue;
        };
        let (priority, relation) = if chat.parent_chat.as_deref() == Some(peer.id.as_str()) {
            (0u8, "parent")
        } else if chat.parent_chat.is_some() && peer.parent_chat == chat.parent_chat {
            (1u8, "sibling")
        } else if peer.parent_chat.as_deref() == Some(chat.id.as_str()) {
            (2u8, "child")
        } else {
            (3u8, "team")
        };
        let latest_run = state
            .runtime
            .runs
            .iter()
            .rev()
            .find(|r| r.chat_id.as_deref() == Some(peer.id.as_str()));
        let role = latest_run.map_or("chat", role_label).to_owned();
        let active = state
            .runtime
            .runs
            .iter()
            .any(|r| r.chat_id.as_deref() == Some(peer.id.as_str()) && r.status.is_active());
        peers.push((
            priority,
            PeerModel {
                chat_id: peer.id.clone(),
                relation: relation.to_owned(),
                role,
                persona: persona_label(peer, latest_run),
                model,
                active,
            },
        ));
    }
    // Prioritize parent, then siblings (producers/batch peers), then children, then active team members.
    peers.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.active.cmp(&a.1.active)));
    peers.into_iter().take(MAX_TEAM_MODELS).map(|(_, p)| p).collect()
}

fn available_models_for(state: &State) -> Vec<ModelSlot> {
    let mut slots = Vec::new();
    for backend in Backend::hosted() {
        if backend.image().is_none() && backend != state.runtime.backend {
            continue;
        }
        let cooling = crate::providers::accounts::cooling(&state.runtime, backend);
        let default_name = state.runtime.accounts.default_name(backend);
        let model = if backend == state.runtime.backend {
            state.runtime.configured_model()
        } else {
            backend.default_model()
        };
        for account in state.runtime.accounts.of(backend) {
            if !account.enabled {
                continue;
            }
            let agent_usable = account.kind != crate::accounts::AccountKind::ApiKey
                || account.agents == crate::accounts::AgentUse::Agents;
            slots.push(ModelSlot {
                backend: backend.id().to_owned(),
                account: account.id.name.as_str().to_owned(),
                model: model.clone(),
                cooling: cooling(&account.id.name),
                default: backend == state.runtime.backend && account.id.name == default_name,
                agent_usable,
            });
        }
    }
    for entry in &state.runtime.compaction.models {
        if entry.cli.is_none() {
            slots.push(ModelSlot {
                backend: Backend::Local.id().to_owned(),
                account: "default".to_owned(),
                model: entry.model.clone(),
                cooling: false,
                default: state.runtime.backend == Backend::Local && state.runtime.configured_model() == entry.model,
                agent_usable: entry.tools,
            });
        }
    }
    slots
}

fn usage_snapshot_for(state: &State, now_unix: u64) -> UsageSnapshot {
    let cutoff_1h = now_unix.saturating_sub(3_600);
    let cutoff_24h = now_unix.saturating_sub(86_400);
    let mut snap = UsageSnapshot::default();
    for run in state.runtime.runs.iter() {
        for attempt in &run.attempts {
            if attempt.started_unix < cutoff_24h {
                continue;
            }
            let total = match attempt.tokens {
                Some(tokens) => tokens.input_tokens.saturating_add(tokens.output_tokens),
                None => {
                    if attempt.accounting != crate::usage::Accounting::NotLaunched && !attempt.running() {
                        snap.unknown = true;
                    }
                    continue;
                }
            };
            if attempt.accounting == crate::usage::Accounting::Partial && !attempt.running() {
                snap.unknown = true;
            }
            let backend = attempt.backend.id();
            let account = attempt.account.as_str();
            let scoped = format!("{backend}+{account}");
            *snap.window_24h_tokens.entry(backend.to_owned()).or_default() += total;
            *snap.window_24h_tokens.entry(scoped.clone()).or_default() += total;
            if attempt.started_unix >= cutoff_1h {
                *snap.window_1h_tokens.entry(backend.to_owned()).or_default() += total;
                *snap.window_1h_tokens.entry(scoped).or_default() += total;
            }
        }
    }
    snap
}

fn signals_for(state: &State) -> Vec<SignalPost> {
    let Some(room) = state.hooks.signal_room.as_deref() else {
        return Vec::new();
    };
    let mut posts: Vec<SignalPost> = state
        .collective
        .posts
        .iter()
        .rev()
        .filter(|post| post.room == room)
        .take(MAX_SIGNAL_POSTS)
        .map(|post| {
            let trimmed = post.text.trim();
            let json = serde_json::from_str::<Value>(trimmed)
                .ok()
                .filter(|v| v.is_object() || v.is_array());
            let author = post
                .chat
                .as_deref()
                .map(|id| crate::callsigns::name_or_id(&state.chats, id).into_owned())
                .unwrap_or_else(|| "operator".to_owned());
            SignalPost {
                room: post.room.clone(),
                author,
                text: post.text.chars().take(MAX_SIGNAL_TEXT_CHARS).collect(),
                json,
            }
        })
        .collect();
    posts.reverse();
    posts
}

fn local_clock(now_unix: u64) -> (u8, u8) {
    let offset_minutes = i64::from(crate::config::local_utc_offset_minutes(now_unix));
    let local_minutes = ((now_unix / 60) as i64 + offset_minutes).rem_euclid(1440) as u16;
    ((local_minutes / 60) as u8, (local_minutes % 60) as u8)
}

pub(crate) fn build_pre_turn_input(
    state: &State,
    run_id: &str,
    attempt: &Attempt,
    attempt_index: usize,
    now_unix: u64,
) -> Option<PreTurnInput> {
    let run = state.runtime.runs.get(run_id)?;
    let chat_id = run.chat_id.as_deref()?;
    let chat = state.chats.iter().find(|c| c.id == chat_id)?;
    let retry_count = u32::try_from(attempt_index.saturating_sub(1)).unwrap_or(u32::MAX);
    let is_bot = state.bots.supervisor().definitions().any(|def| def.chat.0 == chat_id);
    let (local_hour, local_minute) = local_clock(now_unix);
    let current_model = format_target_selector(attempt.backend, attempt.account.as_str(), &attempt.model);
    Some(PreTurnInput {
        chat_id: chat_id.to_owned(),
        run_id: run_id.to_owned(),
        attempt_index,
        objective: run.objective.chars().take(4_000).collect(),
        current_model,
        role: role_label(run).to_owned(),
        persona: persona_label(chat, Some(run)),
        parent_model: parent_model_for(state, chat),
        team_models: team_models_for(state, chat),
        lenses: crate::chat::selected_lenses(chat),
        is_bot,
        retry_count,
        unix_seconds: now_unix,
        local_hour,
        local_minute,
        available_models: available_models_for(state),
        usage: usage_snapshot_for(state, now_unix),
        signals: signals_for(state),
    })
}

pub(crate) fn plan_pre_turn(
    state: &State,
    run_id: &str,
    attempt: &Attempt,
    attempt_index: usize,
) -> Option<PreTurnPlan> {
    let run = state.runtime.runs.get(run_id)?;
    let chat_id = run.chat_id.as_deref()?;
    let chat = state.chats.iter().find(|c| c.id == chat_id)?;
    let retry_count = u32::try_from(attempt_index.saturating_sub(1)).unwrap_or(u32::MAX);
    let is_bot = state.bots.supervisor().definitions().any(|def| def.chat.0 == chat_id);
    let policy = evaluate_policy_pre_turn(state, attempt.backend, &attempt.account, retry_count, !is_bot);
    let lambda_name = chat
        .hooks
        .as_ref()
        .and_then(|h| h.pre_turn.as_deref())
        .or(state.hooks.default_pre_turn.as_deref());
    let lambda = lambda_name
        .and_then(|name| state.hooks.lambdas.get(name))
        .and_then(|named| {
            let input_struct =
                build_pre_turn_input(state, run_id, attempt, attempt_index, crate::config::unix_seconds())?;
            let input = serde_json::to_value(input_struct).ok()?;
            let validated = named.to_request(input).validate().ok()?;
            let network = crate::lambdas::NetworkPolicy {
                allowed_origins: named.allowed_origins.clone(),
                secret_headers: named.secret_headers.clone(),
                grant_scope: None,
            };
            Some((named.name.clone(), validated, network))
        });
    if policy.is_none() && lambda.is_none() {
        return None;
    }
    Some(PreTurnPlan { policy, lambda })
}

pub(crate) fn run_pre_turn(
    spawner: &Spawner,
    isolation: &dyn Isolation,
    shared: &crate::store::Store,
    plan: PreTurnPlan,
) -> PreTurnOutcome {
    let policy_target = plan.policy.as_ref().and_then(|p| p.target.clone());
    let effort = plan.policy.as_ref().map(|p| p.effort);
    let mut model_selector = None;
    let mut note = None;
    let mut skip_reason = None;
    let mut defer_seconds = None;
    let mut defer_reason = None;
    let mut summary_parts = Vec::new();
    let mut status = "completed";

    if let Some(policy) = &plan.policy {
        let resolved = policy
            .target
            .as_ref()
            .map(|t| format!("{}:{}", t.backend.id(), t.model_or_default()));
        summary_parts.push(format!(
            "policy: effort={:?}, provider={:?}, target={}",
            policy.effort,
            policy.provider_choice,
            resolved.as_deref().unwrap_or("unchanged")
        ));
    }

    if let Some((name, validated, network)) = plan.lambda {
        let net = (!network.is_empty()).then(|| (Some(shared.clone()), network));
        match crate::runtime::worker_image() {
            Some(image) => match crate::lambdas::run_with_isolation_network(spawner, isolation, &image, validated, net)
            {
                Ok(res) if res.ok => {
                    if let Some(json_val) = res.json {
                        match serde_json::from_value::<PreTurnDecision>(json_val) {
                            Ok(decision) => {
                                if let Some(m) = decision.model.filter(|s| !s.trim().is_empty()) {
                                    model_selector = Some(m.trim().to_owned());
                                }
                                if let Some(n) = decision.note.filter(|s| !s.trim().is_empty()) {
                                    note = Some(n.trim().chars().take(MAX_HOOK_NOTE_CHARS).collect());
                                }
                                if let Some(s) = decision.skip_reason.filter(|s| !s.trim().is_empty()) {
                                    skip_reason = Some(s.trim().chars().take(500).collect());
                                }
                                if let Some(secs) = decision.defer_seconds.filter(|&s| s > 0) {
                                    defer_seconds = Some(secs.min(MAX_DEFER_SECONDS));
                                    defer_reason = decision
                                        .defer_reason
                                        .filter(|s| !s.trim().is_empty())
                                        .map(|s| s.trim().chars().take(500).collect());
                                    status = "held";
                                }
                                summary_parts.push(format!("pre_turn:{name} ok ({}ms)", res.elapsed_ms));
                            }
                            Err(err) => {
                                status = "failed";
                                summary_parts.push(format!("pre_turn:{name} invalid decision JSON: {err}"));
                            }
                        }
                    } else {
                        summary_parts.push(format!("pre_turn:{name} ok (no JSON decision, {}ms)", res.elapsed_ms));
                    }
                }
                Ok(res) => {
                    status = "failed";
                    let detail = if res.timed_out {
                        "timed out".to_owned()
                    } else {
                        format!("exit={:?} {}", res.exit_code, res.stderr.trim())
                    };
                    summary_parts.push(format!("pre_turn:{name} failed: {detail}"));
                }
                Err(err) => {
                    status = "failed";
                    summary_parts.push(format!("pre_turn:{name} error: {err}"));
                }
            },
            None => {
                status = "failed";
                summary_parts.push(format!("pre_turn:{name} skipped: no pinned worker image configured"));
            }
        }
    }

    let effective_model = model_selector.clone().or_else(|| {
        policy_target
            .as_ref()
            .map(|t| format!("{}:{}", t.backend.id(), t.model_or_default()))
    });
    let activity = (!summary_parts.is_empty()).then(|| Activity {
        id: "hook-pre-turn".into(),
        kind: "hook_pre_turn".into(),
        text: summary_parts.join(" · "),
        output: json!({
            "model": effective_model,
            "effort": effort,
            "skip_reason": skip_reason,
            "defer_seconds": defer_seconds,
            "defer_reason": defer_reason,
            "has_note": note.is_some(),
        })
        .to_string(),
        status: status.into(),
    });

    PreTurnOutcome {
        policy_target,
        effort,
        model_selector,
        note,
        skip_reason,
        defer_seconds,
        defer_reason,
        activity,
    }
}

pub(crate) fn plan_post_turn(
    state: &State,
    run_id: &str,
    attempt: &Attempt,
    ok: bool,
    reply_preview: &str,
) -> Option<PostTurnPlan> {
    let run = state.runtime.runs.get(run_id)?;
    let chat_id = run.chat_id.as_deref()?;
    let chat = state.chats.iter().find(|c| c.id == chat_id)?;
    let name = chat
        .hooks
        .as_ref()
        .and_then(|h| h.post_turn.as_deref())
        .or(state.hooks.default_post_turn.as_deref())?;
    let named = state.hooks.lambdas.get(name)?;
    let input = serde_json::to_value(PostTurnInput {
        chat_id: chat_id.to_owned(),
        run_id: run_id.to_owned(),
        ok,
        status: attempt.status.as_str().to_owned(),
        elapsed_ms: attempt.elapsed_ms,
        model: format!("{}:{}", attempt.backend.id(), attempt.model),
        reply_preview: reply_preview.chars().take(4_000).collect(),
        input_tokens: attempt.tokens.as_ref().map(|t| t.input_tokens),
        cached_input_tokens: attempt.tokens.as_ref().map(|t| t.cached_input_tokens),
        output_tokens: attempt.tokens.as_ref().map(|t| t.output_tokens),
    })
    .ok()?;
    let validated = named.to_request(input).validate().ok()?;
    let network = crate::lambdas::NetworkPolicy {
        allowed_origins: named.allowed_origins.clone(),
        secret_headers: named.secret_headers.clone(),
        grant_scope: None,
    };
    Some(PostTurnPlan {
        name: named.name.clone(),
        lambda: validated,
        network,
    })
}

pub(crate) fn run_post_turn(
    spawner: &Spawner,
    isolation: &dyn Isolation,
    shared: &crate::store::Store,
    plan: PostTurnPlan,
) -> Activity {
    let name = plan.name;
    let Some(image) = crate::runtime::worker_image() else {
        return Activity {
            id: "hook-post-turn".into(),
            kind: "hook_post_turn".into(),
            text: format!("post_turn:{name} skipped: no pinned worker image configured"),
            output: String::new(),
            status: "failed".into(),
        };
    };
    let net = (!plan.network.is_empty()).then(|| (Some(shared.clone()), plan.network));
    match crate::lambdas::run_with_isolation_network(spawner, isolation, &image, plan.lambda, net) {
        Ok(res) if res.ok => {
            if let Some(json_val) = res.json {
                match serde_json::from_value::<PostTurnDecision>(json_val) {
                    Ok(mut decision) => {
                        // Bound metrics map size and drop non-finite floats cleanly.
                        decision.metrics.retain(|_, v| v.is_finite());
                        while decision.metrics.len() > MAX_HOOK_METRICS {
                            if let Some(last_key) = decision.metrics.keys().next_back().cloned() {
                                decision.metrics.remove(&last_key);
                            }
                        }
                        if let Some(note) = decision.note.as_mut() {
                            *note = note.trim().chars().take(MAX_HOOK_NOTE_CHARS).collect();
                        }
                        Activity {
                            id: "hook-post-turn".into(),
                            kind: "hook_post_turn".into(),
                            text: format!(
                                "post_turn:{name} ok ({} metric(s), {}ms)",
                                decision.metrics.len(),
                                res.elapsed_ms
                            ),
                            output: serde_json::to_string(&decision).unwrap_or_default(),
                            status: "completed".into(),
                        }
                    }
                    Err(err) => Activity {
                        id: "hook-post-turn".into(),
                        kind: "hook_post_turn".into(),
                        text: format!("post_turn:{name} invalid decision JSON: {err}"),
                        output: String::new(),
                        status: "failed".into(),
                    },
                }
            } else {
                Activity {
                    id: "hook-post-turn".into(),
                    kind: "hook_post_turn".into(),
                    text: format!("post_turn:{name} ok ({}ms)", res.elapsed_ms),
                    output: res.stdout.chars().take(1_000).collect(),
                    status: "completed".into(),
                }
            }
        }
        Ok(res) => Activity {
            id: "hook-post-turn".into(),
            kind: "hook_post_turn".into(),
            text: format!("post_turn:{name} failed (exit={:?})", res.exit_code),
            output: res.stderr.chars().take(1_000).collect(),
            status: "failed".into(),
        },
        Err(err) => Activity {
            id: "hook-post-turn".into(),
            kind: "hook_post_turn".into(),
            text: format!("post_turn:{name} error: {err}"),
            output: String::new(),
            status: "failed".into(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use control_policy::{CmpOp, CompactAction, Expr, HookPolicy, Rule};

    fn safe_bundle() -> PolicyBundle {
        PolicyBundle {
            should_compact: HookPolicy::new(
                vec![
                    Rule::new(Expr::cmp("context_used_pct", CmpOp::Ge, 90), true),
                    Rule::new(
                        Expr::and(vec![
                            Expr::cmp("context_used_pct", CmpOp::Ge, 75),
                            Expr::cmp("turns_since_compact", CmpOp::Ge, 3),
                        ]),
                        true,
                    ),
                ],
                false,
            ),
            compact_action: HookPolicy::new(vec![], CompactAction::SummarizeOlder { keep_recent: 4 }),
            choose_effort: HookPolicy::new(
                vec![Rule::new(
                    Expr::cmp("budget_remaining_pct", CmpOp::Lt, 10),
                    EffortLevel::Low,
                )],
                EffortLevel::Medium,
            ),
            choose_provider: HookPolicy::new(
                vec![Rule::new(Expr::bool_field("primary_cooling"), ProviderChoice::Fallback)],
                ProviderChoice::Prefer("codex:gpt-6.1-sol".into()),
            ),
            stop_check: HookPolicy::new(
                vec![Rule::new(
                    Expr::cmp("consecutive_stop_refusals", CmpOp::Ge, 3),
                    StopDecision::AllowStop,
                )],
                StopDecision::AllowStop,
            ),
        }
    }

    #[test]
    fn policy_set_verifies_safety_invariants_and_rejects_unsafe_policies() {
        let mut state = State::default();
        assert_eq!(policy_get(&state)["active"], false);

        // Safe policy passes exact verifier and installs cleanly.
        let (ok, _) = policy_set(&mut state, &json!({"policy": safe_bundle()})).unwrap();
        assert_eq!(ok["active"], true);
        assert_eq!(ok["verified"], true);
        assert!(state.hooks.policy.is_some());

        // Evaluate Tier A in-process hooks against the installed policy.
        let pre = evaluate_policy_pre_turn(
            &state,
            Backend::Codex,
            &crate::accounts::AccountName::default(),
            0,
            true,
        )
        .unwrap();
        assert_eq!(pre.effort, EffortLevel::Medium);
        assert_eq!(pre.provider_choice, ProviderChoice::Prefer("codex:gpt-6.1-sol".into()));
        assert_eq!(
            evaluate_policy_stop_check(&state, 0, 0, false, 100),
            Some(StopDecision::AllowStop)
        );

        // When primary Codex account is cooling, `ProviderChoice::Fallback` resolves a concrete non-Codex target.
        state
            .runtime
            .models
            .push(crate::providers::Model::captured(Backend::Claude, "opus".into()));
        state
            .runtime
            .models
            .push(crate::providers::Model::captured(Backend::Claude, "haiku".into()));
        let fallback_target = resolve_policy_target(&state, Backend::Codex, &ProviderChoice::Fallback)
            .expect("fallback must resolve an alternate ready backend");
        assert_eq!(fallback_target.backend, Backend::Claude);

        // `CheapestAvailable` ranks lower-cost tiers ahead of earlier catalogue entries (`haiku` before `opus`).
        let cheapest = resolve_policy_target(&state, Backend::Codex, &ProviderChoice::CheapestAvailable)
            .expect("cheapest must resolve");
        assert_eq!(cheapest.backend, Backend::Claude);
        assert_eq!(cheapest.model_or_default(), "haiku");

        // `LowestLatency` ranks by real observed attempt `elapsed_ms` regardless of catalogue order.
        state
            .runtime
            .enqueue_for(
                "slow".into(),
                crate::runtime::RunKind::Chat,
                "k-slow",
                crate::identity::Actor::LocalOperator,
                crate::identity::Action::Task,
            )
            .unwrap();
        state.runtime.runs[0].attempts.push(Attempt {
            backend: Backend::Claude,
            model: "opus".into(),
            status: crate::usage::AttemptStatus::Completed,
            elapsed_ms: 9_000,
            ..Attempt::default()
        });
        state
            .runtime
            .enqueue_for(
                "fast".into(),
                crate::runtime::RunKind::Chat,
                "k-fast",
                crate::identity::Actor::LocalOperator,
                crate::identity::Action::Task,
            )
            .unwrap();
        state.runtime.runs[1].attempts.push(Attempt {
            backend: Backend::Claude,
            model: "haiku".into(),
            status: crate::usage::AttemptStatus::Completed,
            elapsed_ms: 600,
            ..Attempt::default()
        });
        let fastest = resolve_policy_target(&state, Backend::Codex, &ProviderChoice::LowestLatency)
            .expect("lowest latency must resolve");
        assert_eq!(fastest.backend, Backend::Claude);
        assert_eq!(fastest.model_or_default(), "haiku");

        // Merging hook activity preserves live tool calls and appends/updates hook records durably.
        let mut live = vec![Activity {
            id: "tool-1".into(),
            kind: "mcp_tool_call".into(),
            text: "control_room_read".into(),
            output: "{}".into(),
            status: "completed".into(),
        }];
        merge_hook_activity(
            &mut live,
            vec![
                Activity {
                    id: "hook-pre-turn".into(),
                    kind: "hook_pre_turn".into(),
                    text: "pre".into(),
                    output: "{}".into(),
                    status: "completed".into(),
                },
                Activity {
                    id: "hook-post-turn".into(),
                    kind: "hook_post_turn".into(),
                    text: "post".into(),
                    output: r#"{"metrics":{"blocks":42.0}}"#.into(),
                    status: "completed".into(),
                },
            ],
        );
        assert_eq!(live.len(), 3);
        assert!(
            live.iter()
                .any(|a| a.kind == "hook_post_turn" && a.output.contains("42.0"))
        );

        // Effort step budget scales deterministically and compose_model_input injects directives + pre_turn note.
        assert_eq!(apply_effort_step_budget(64, Some(EffortLevel::Low)), 32);
        assert_eq!(apply_effort_step_budget(64, Some(EffortLevel::Medium)), 64);
        assert_eq!(apply_effort_step_budget(64, Some(EffortLevel::High)), 96);
        let composed = compose_model_input(
            "captured context body".into(),
            Some(EffortLevel::Low),
            Some("focus on tests"),
        );
        assert!(composed.contains("effort=low"));
        assert!(composed.contains("focus on tests"));
        assert!(composed.ends_with("captured context body"));

        // Unsafe policy (never compacts even at 100% context!) is rejected fail-closed without mutating state.
        let mut unsafe_bundle = safe_bundle();
        unsafe_bundle.should_compact = HookPolicy::new(vec![], false);
        let err = policy_set(&mut state, &json!({"policy": unsafe_bundle}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("safety verifier"), "{err}");
        assert!(err.contains("NoContextOverflow"), "{err}");
        // Previous verified policy stayed intact!
        assert_eq!(policy_get(&state)["active"], true);

        // Clearing policy with null works cleanly.
        let (cleared, _) = policy_set(&mut state, &json!({"policy": null})).unwrap();
        assert_eq!(cleared["active"], false);
        assert!(state.hooks.is_empty());
    }

    #[test]
    fn named_lambdas_and_chat_hooks_enforce_validation_and_referential_integrity() {
        let mut state = State::default();
        state.chats.push(
            crate::application::conversations::Session {
                id: "chat-1".into(),
                actor: crate::identity::Actor::LocalOperator,
                title: "Test".into(),
                name: None,
                model: None,
                continuity: None,
                activity_order: 0,
                project: None,
                parent_chat: None,
                fork_context: None,
                improve_mode: false,
                queue_mode: false,
                improve_workspace: None,
                workspace: None,
                lenses: None,
                persona: None,
                design_context: None,
                room: None,
                lens: None,
                revision: 0,
                cancelled_through: None,
                memory: None,
                goal: None,
                scheduled_task: None,
                document_previews: Vec::new(),
                hooks: None,
                messages: Vec::new(),
            }
            .into(),
        );

        // Invalid lambda name fails closed.
        assert!(
            lambda_set(
                &mut state,
                &json!({"name": "Bad Name!", "runtime": "sh", "code": "echo ok"})
            )
            .is_err()
        );

        // Register valid named lambda.
        let (reg, _) = lambda_set(
            &mut state,
            &json!({
                "name": "route_model",
                "runtime": "sh",
                "code": "echo '{\"model\":\"claude:sonnet\"}'",
                "description": "Route complex prompts"
            }),
        )
        .unwrap();
        assert_eq!(reg["ok"], true);
        assert_eq!(reg["lambda_count"], 1);

        // Binding an unknown lambda fails closed.
        assert!(chat_hooks_set(&mut state, &json!({"id": "chat-1", "pre_turn": "does_not_exist"})).is_err());

        // Binding registered lambda succeeds.
        let (bound, _) = chat_hooks_set(&mut state, &json!({"id": "chat-1", "pre_turn": "route_model"})).unwrap();
        assert_eq!(bound["pre_turn"], "route_model");
        assert_eq!(hooks_list(&state)["bindings"].as_array().unwrap().len(), 1);

        // Removing a bound lambda is refused fail-closed.
        let err = lambda_set(&mut state, &json!({"name": "route_model", "code": null}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("still bound"), "{err}");

        // Unbinding then removing succeeds cleanly.
        let _ = chat_hooks_set(&mut state, &json!({"id": "chat-1", "pre_turn": null})).unwrap();
        assert!(state.chats[0].hooks.is_none());
        let (removed, _) = lambda_set(&mut state, &json!({"name": "route_model", "code": null})).unwrap();
        assert_eq!(removed["removed"], true);
        assert!(state.hooks.is_empty());
    }

    #[test]
    fn checkpoint_restores_hooks_registry_on_rollback() {
        let mut state = State::default();
        let checkpoint = crate::chat::Checkpoint::capture(&state, &std::collections::HashSet::new());
        let _ = policy_set(&mut state, &json!({"policy": safe_bundle()})).unwrap();
        let _ = lambda_set(
            &mut state,
            &json!({"name": "scorer", "runtime": "sh", "code": "echo '{\"metrics\":{\"score\":1}}'"}),
        )
        .unwrap();
        assert!(!state.hooks.is_empty());
        checkpoint.restore(&mut state);
        assert!(state.hooks.is_empty());
    }

    #[test]
    fn defaults_and_rich_pre_turn_input_cover_placement_usage_and_signals() {
        let mut state = State::default();
        let parent = crate::chat::create(&mut state);
        let producer = crate::chat::create(&mut state);
        let child = crate::chat::create(&mut state);
        let unrelated = crate::chat::create(&mut state);
        state.chats.iter_mut().find(|c| c.id == producer).unwrap().parent_chat = Some(parent.clone());
        state.chats.iter_mut().find(|c| c.id == child).unwrap().parent_chat = Some(parent.clone());
        crate::chat::send(&mut state, &parent, "Parent task", "test").unwrap();
        let now_unix = 1_800_000_000u64;
        state.runtime.runs[0].attempts.push(Attempt {
            backend: Backend::Codex,
            model: "gpt-6.1-sol".into(),
            started_unix: now_unix - 120,
            tokens: Some(crate::usage::Tokens {
                input_tokens: 1_000,
                cached_input_tokens: 0,
                output_tokens: 250,
            }),
            ..Default::default()
        });
        // Add one unrecorded finished attempt so `usage.unknown` is surfaced explicitly.
        state.runtime.runs[0].attempts.push(Attempt {
            backend: Backend::Codex,
            model: "gpt-6.1-sol".into(),
            started_unix: now_unix - 60,
            status: crate::usage::AttemptStatus::Completed,
            accounting: crate::usage::Accounting::Unrecorded,
            tokens: None,
            ..Default::default()
        });
        crate::chat::send(&mut state, &producer, "Implement feature", "test").unwrap();
        let producer_run = state.runtime.runs.last_mut().unwrap();
        producer_run.target.backend = Backend::Claude;
        producer_run.target.model = Some("sonnet".into());
        producer_run.persona = Some(crate::delegation::Persona {
            role: crate::delegation::Role::Worker,
            root: parent.clone(),
            depth: 1,
            parent: Some(parent.clone()),
            bundle: None,
        });
        crate::chat::send(&mut state, &unrelated, "Other task", "test").unwrap();
        crate::chat::send(&mut state, &child, "Review diff", "test").unwrap();
        let child_run_ref = state.runtime.runs.last_mut().unwrap();
        child_run_ref.persona = Some(crate::delegation::Persona {
            role: crate::delegation::Role::Judge,
            root: parent.clone(),
            depth: 1,
            parent: Some(parent.clone()),
            bundle: None,
        });
        let child_run = child_run_ref.id().as_str().to_owned();

        // Register a routing lambda and bind it as the node default with signal_room = engineering.
        let (_, _) = lambda_set(
            &mut state,
            &json!({"name": "router", "runtime": "sh", "code": "echo '{\"defer_seconds\":30,\"defer_reason\":\"quota\"}'"}),
        )
        .unwrap();
        let (defaults, _) =
            defaults_set(&mut state, &json!({"pre_turn": "router", "signal_room": "engineering"})).unwrap();
        assert_eq!(defaults["defaults"]["pre_turn"], "router");
        assert_eq!(defaults["defaults"]["signal_room"], "engineering");

        // Deleting a default-bound lambda must fail closed until cleared.
        assert!(lambda_set(&mut state, &json!({"name": "router", "code": null})).is_err());

        // Post a JSON pricing/routing signal into engineering.
        state.collective.posts.push(
            crate::rooms::Post {
                room: "engineering".into(),
                text: r#"{"prefer":"claude:sonnet","reason":"codex quota low"}"#.into(),
                chat: Some(parent.clone()),
                run: None,
                key: "sig-1".into(),
                delivery: crate::rooms::Delivery::Record,
            }
            .into(),
        );

        let attempt = Attempt {
            backend: Backend::Codex,
            model: "gpt-6.1-sol".into(),
            ..Default::default()
        };
        let input = build_pre_turn_input(&state, &child_run, &attempt, 1, now_unix).unwrap();
        assert_eq!(input.role, "judge");
        assert_eq!(input.parent_model.as_deref(), Some("codex:gpt-6.1-sol"));
        assert_eq!(input.team_models.len(), 2);
        assert_eq!(input.team_models[0].relation, "parent");
        assert_eq!(input.team_models[0].model, "codex:gpt-6.1-sol");
        assert_eq!(input.team_models[1].relation, "sibling");
        assert_eq!(input.team_models[1].role, "worker");
        assert_eq!(input.team_models[1].model, "claude:sonnet");
        assert!(input.team_models.iter().all(|p| p.chat_id != unrelated));
        assert!(input.usage.unknown);
        assert_eq!(input.usage.window_1h_tokens.get("codex"), Some(&1_250));
        assert_eq!(input.usage.window_24h_tokens.get("codex+default"), Some(&1_250));
        assert_eq!(input.signals.len(), 1);
        assert_eq!(
            input.signals[0].json.as_ref().and_then(|j| j["prefer"].as_str()),
            Some("claude:sonnet")
        );

        // Node default pre_turn resolves automatically for chats without a per-chat binding.
        let planned = plan_pre_turn(&state, &child_run, &attempt, 1).unwrap();
        assert_eq!(planned.lambda.as_ref().map(|(n, _, _)| n.as_str()), Some("router"));

        // Clear defaults and verify cleanup succeeds.
        let (_, _) = defaults_set(&mut state, &json!({"pre_turn": null, "signal_room": null})).unwrap();
        let (_, _) = lambda_set(&mut state, &json!({"name": "router", "code": null})).unwrap();
        assert!(state.hooks.is_empty());
    }
}
