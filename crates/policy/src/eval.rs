//! Pure, deterministic evaluators for total [`HookPolicy`] rules.
//!
//! No I/O, no clocks, no panics: every valid hook policy produces a total
//! decision in bounded time proportional to its AST size.

use crate::ast::{
    CompactAction, CompactContext, EffortContext, EffortLevel, Expr, HookPolicy, MAX_PERCENT, PolicyBundle,
    ProviderChoice, ProviderContext, StopContext, StopDecision,
};

/// Projects a runtime `u8` percentage onto the verified `0..=100` domain so
/// runtime evaluation and formal verification operate over the exact same set.
const fn clamp_pct(value: u8) -> i64 {
    if value > MAX_PERCENT {
        MAX_PERCENT as i64
    } else {
        value as i64
    }
}

/// Read-only typed field lookup implemented by every hook context struct.
pub trait FieldLookup {
    fn int_field(&self, name: &str) -> Option<i64>;
    fn bool_field(&self, name: &str) -> Option<bool>;
}

impl FieldLookup for CompactContext {
    fn int_field(&self, name: &str) -> Option<i64> {
        match name {
            "context_used_pct" => Some(clamp_pct(self.context_used_pct)),
            "turns_since_compact" => Some(i64::from(self.turns_since_compact)),
            "total_turns" => Some(i64::from(self.total_turns)),
            "pinned_turns" => Some(i64::from(self.pinned_turns)),
            "artifact_bytes_kb" => Some(i64::from(self.artifact_bytes_kb)),
            _ => None,
        }
    }

    fn bool_field(&self, _name: &str) -> Option<bool> {
        None
    }
}

impl FieldLookup for EffortContext {
    fn int_field(&self, name: &str) -> Option<i64> {
        match name {
            "budget_remaining_pct" => Some(clamp_pct(self.budget_remaining_pct)),
            "retry_count" => Some(i64::from(self.retry_count)),
            "context_used_pct" => Some(clamp_pct(self.context_used_pct)),
            _ => None,
        }
    }

    fn bool_field(&self, name: &str) -> Option<bool> {
        match name {
            "is_critical_path" => Some(self.is_critical_path),
            _ => None,
        }
    }
}

impl FieldLookup for ProviderContext {
    fn int_field(&self, name: &str) -> Option<i64> {
        match name {
            "primary_headroom_pct" => Some(clamp_pct(self.primary_headroom_pct)),
            "budget_remaining_pct" => Some(clamp_pct(self.budget_remaining_pct)),
            _ => None,
        }
    }

    fn bool_field(&self, name: &str) -> Option<bool> {
        match name {
            "primary_cooling" => Some(self.primary_cooling),
            "fallback_available" => Some(self.fallback_available),
            _ => None,
        }
    }
}

impl FieldLookup for StopContext {
    fn int_field(&self, name: &str) -> Option<i64> {
        match name {
            "consecutive_stop_refusals" => Some(i64::from(self.consecutive_stop_refusals)),
            "open_claims" => Some(i64::from(self.open_claims)),
            "budget_remaining_pct" => Some(clamp_pct(self.budget_remaining_pct)),
            _ => None,
        }
    }

    fn bool_field(&self, name: &str) -> Option<bool> {
        match name {
            "pending_tests" => Some(self.pending_tests),
            _ => None,
        }
    }
}

/// Evaluates a loop-free predicate against a typed context.
///
/// Unknown fields evaluate to `false` (totality fallback); callers should run
/// [`crate::validate_bounds`] before activating untrusted policies so unknown
/// fields are rejected statically.
pub fn eval_expr<C: FieldLookup>(expr: &Expr, ctx: &C) -> bool {
    match expr {
        Expr::True => true,
        Expr::False => false,
        Expr::Cmp { field, op, value } => ctx.int_field(field).is_some_and(|lhs| op.eval(lhs, *value)),
        Expr::BoolField(field) => ctx.bool_field(field).unwrap_or(false),
        Expr::And(items) => items.iter().all(|item| eval_expr(item, ctx)),
        Expr::Or(items) => items.iter().any(|item| eval_expr(item, ctx)),
        Expr::Not(inner) => !eval_expr(inner, ctx),
    }
}

/// Evaluates an ordered [`HookPolicy`], returning the first matching rule's
/// outcome or `policy.default` when no rule matches.
pub fn eval_hook<'a, O, C: FieldLookup>(policy: &'a HookPolicy<O>, ctx: &C) -> &'a O {
    for rule in &policy.rules {
        if eval_expr(&rule.when, ctx) {
            return &rule.then;
        }
    }
    &policy.default
}

/// Evaluates the `should_compact` hook.
pub fn evaluate_should_compact(policy: &HookPolicy<bool>, ctx: &CompactContext) -> bool {
    *eval_hook(policy, ctx)
}

/// Evaluates the `compact_action` hook.
pub fn evaluate_compact_action(policy: &HookPolicy<CompactAction>, ctx: &CompactContext) -> CompactAction {
    *eval_hook(policy, ctx)
}

/// Evaluates the `choose_effort` hook.
pub fn evaluate_choose_effort(policy: &HookPolicy<EffortLevel>, ctx: &EffortContext) -> EffortLevel {
    *eval_hook(policy, ctx)
}

/// Evaluates the `choose_provider` hook.
pub fn evaluate_choose_provider(policy: &HookPolicy<ProviderChoice>, ctx: &ProviderContext) -> ProviderChoice {
    eval_hook(policy, ctx).clone()
}

/// Evaluates the `stop_check` hook.
pub fn evaluate_stop_check(policy: &HookPolicy<StopDecision>, ctx: &StopContext) -> StopDecision {
    eval_hook(policy, ctx).clone()
}

impl PolicyBundle {
    /// Evaluates the `should_compact` hook against `ctx`.
    pub fn should_compact(&self, ctx: &CompactContext) -> bool {
        evaluate_should_compact(&self.should_compact, ctx)
    }

    /// Evaluates the `compact_action` hook against `ctx`.
    pub fn compact_action(&self, ctx: &CompactContext) -> CompactAction {
        evaluate_compact_action(&self.compact_action, ctx)
    }

    /// Evaluates the `choose_effort` hook against `ctx`.
    pub fn choose_effort(&self, ctx: &EffortContext) -> EffortLevel {
        evaluate_choose_effort(&self.choose_effort, ctx)
    }

    /// Evaluates the `choose_provider` hook against `ctx`.
    pub fn choose_provider(&self, ctx: &ProviderContext) -> ProviderChoice {
        evaluate_choose_provider(&self.choose_provider, ctx)
    }

    /// Evaluates the `stop_check` hook against `ctx`.
    pub fn stop_check(&self, ctx: &StopContext) -> StopDecision {
        evaluate_stop_check(&self.stop_check, ctx)
    }
}
