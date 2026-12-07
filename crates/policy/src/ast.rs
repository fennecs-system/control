//! Total, loop-free Policy AST / JSON-IR and typed hook schemas.
//!
//! Every [`HookPolicy`] consists of an ordered list of guarded [`Rule`]s plus a
//! mandatory `default` outcome. Predicates ([`Expr`]) are strictly loop-free
//! boolean combinations of unary integer threshold comparisons and boolean
//! field lookups, bounded statically by [`ValidationBounds`].

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Comparison operator for unary integer threshold predicates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CmpOp {
    Lt,
    Le,
    Eq,
    Ne,
    Ge,
    Gt,
}

impl CmpOp {
    /// Evaluates `lhs <op> rhs`.
    pub const fn eval(self, lhs: i64, rhs: i64) -> bool {
        match self {
            Self::Lt => lhs < rhs,
            Self::Le => lhs <= rhs,
            Self::Eq => lhs == rhs,
            Self::Ne => lhs != rhs,
            Self::Ge => lhs >= rhs,
            Self::Gt => lhs > rhs,
        }
    }
}

/// Pure, loop-free boolean predicate over a hook's typed context fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Expr {
    True,
    False,
    Cmp { field: String, op: CmpOp, value: i64 },
    BoolField(String),
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
}

impl Expr {
    /// Constructs an integer comparison predicate `field <op> value`.
    pub fn cmp(field: impl Into<String>, op: CmpOp, value: i64) -> Self {
        Self::Cmp {
            field: field.into(),
            op,
            value,
        }
    }

    /// Constructs a boolean field lookup predicate.
    pub fn bool_field(field: impl Into<String>) -> Self {
        Self::BoolField(field.into())
    }

    /// Constructs a conjunction of predicates.
    pub fn and(exprs: impl Into<Vec<Expr>>) -> Self {
        Self::And(exprs.into())
    }

    /// Constructs a disjunction of predicates.
    pub fn or(exprs: impl Into<Vec<Expr>>) -> Self {
        Self::Or(exprs.into())
    }

    /// Constructs the negation of a predicate.
    pub fn negate(expr: Expr) -> Self {
        Self::Not(Box::new(expr))
    }
}

/// A single guarded rule in a [`HookPolicy`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule<O> {
    pub when: Expr,
    pub then: O,
}

impl<O> Rule<O> {
    pub fn new(when: Expr, then: O) -> Self {
        Self { when, then }
    }
}

/// Ordered guarded rules with a mandatory fallback guaranteeing totality.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(bound(deserialize = "O: Deserialize<'de>"))]
pub struct HookPolicy<O> {
    #[serde(default = "Vec::new")]
    pub rules: Vec<Rule<O>>,
    pub default: O,
}

impl<O> HookPolicy<O> {
    pub fn new(rules: Vec<Rule<O>>, default: O) -> Self {
        Self { rules, default }
    }
}

/// Maximum value for percentage fields (`0..=100`) shared identically by
/// runtime evaluation and formal verification.
pub const MAX_PERCENT: u8 = 100;

fn pct_from_assignment(values: &BTreeMap<String, i64>, field: &str) -> Option<u8> {
    let raw = *values.get(field)?;
    let pct = u8::try_from(raw).ok()?;
    (pct <= MAX_PERCENT).then_some(pct)
}

/// Context passed to `should_compact` and `compact_action`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactContext {
    pub context_used_pct: u8,
    pub turns_since_compact: u32,
    pub total_turns: u32,
    pub pinned_turns: u16,
    pub artifact_bytes_kb: u32,
}

impl CompactContext {
    /// Reconstructs a [`CompactContext`] from a solver / counterexample assignment.
    pub fn from_assignment(values: &BTreeMap<String, i64>) -> Option<Self> {
        Some(Self {
            context_used_pct: pct_from_assignment(values, "context_used_pct")?,
            turns_since_compact: u32::try_from(*values.get("turns_since_compact")?).ok()?,
            total_turns: u32::try_from(*values.get("total_turns")?).ok()?,
            pinned_turns: u16::try_from(*values.get("pinned_turns")?).ok()?,
            artifact_bytes_kb: u32::try_from(*values.get("artifact_bytes_kb")?).ok()?,
        })
    }
}

/// Compaction action chosen when compaction triggers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum CompactAction {
    KeepRecent { turns: u16 },
    SummarizeOlder { keep_recent: u16 },
    DropStaleArtifacts { keep_recent: u16 },
    NoOp,
}

impl CompactAction {
    /// Returns the number of recent turns preserved, or `None` for [`CompactAction::NoOp`]
    /// (which preserves all turns).
    pub const fn preserved_recent_turns(self) -> Option<u16> {
        match self {
            Self::KeepRecent { turns } => Some(turns),
            Self::SummarizeOlder { keep_recent } => Some(keep_recent),
            Self::DropStaleArtifacts { keep_recent } => Some(keep_recent),
            Self::NoOp => None,
        }
    }

    /// Returns whether this action preserves at least `min_pinned_turns` recent turns.
    pub const fn preserves_at_least(self, min_pinned_turns: u16) -> bool {
        match self.preserved_recent_turns() {
            Some(kept) => kept >= min_pinned_turns,
            None => true,
        }
    }
}

/// Context passed to `choose_effort`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffortContext {
    pub budget_remaining_pct: u8,
    pub retry_count: u32,
    pub context_used_pct: u8,
    pub is_critical_path: bool,
}

impl EffortContext {
    /// Reconstructs an [`EffortContext`] from a solver / counterexample assignment.
    pub fn from_assignment(values: &BTreeMap<String, i64>) -> Option<Self> {
        Some(Self {
            budget_remaining_pct: pct_from_assignment(values, "budget_remaining_pct")?,
            retry_count: u32::try_from(*values.get("retry_count")?).ok()?,
            context_used_pct: pct_from_assignment(values, "context_used_pct")?,
            is_critical_path: *values.get("is_critical_path")? != 0,
        })
    }
}

/// Reasoning effort tier selected by `choose_effort`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffortLevel {
    Low,
    Medium,
    High,
}

/// Context passed to `choose_provider`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderContext {
    pub primary_cooling: bool,
    pub primary_headroom_pct: u8,
    pub fallback_available: bool,
    pub budget_remaining_pct: u8,
}

impl ProviderContext {
    /// Reconstructs a [`ProviderContext`] from a solver / counterexample assignment.
    pub fn from_assignment(values: &BTreeMap<String, i64>) -> Option<Self> {
        Some(Self {
            primary_cooling: *values.get("primary_cooling")? != 0,
            primary_headroom_pct: pct_from_assignment(values, "primary_headroom_pct")?,
            fallback_available: *values.get("fallback_available")? != 0,
            budget_remaining_pct: pct_from_assignment(values, "budget_remaining_pct")?,
        })
    }
}

/// Provider selection outcome returned by `choose_provider`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderChoice {
    Prefer(String),
    Fallback,
    CheapestAvailable,
    LowestLatency,
}

/// Context passed to `stop_check`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopContext {
    pub consecutive_stop_refusals: u32,
    pub open_claims: u32,
    pub pending_tests: bool,
    pub budget_remaining_pct: u8,
}

impl StopContext {
    /// Reconstructs a [`StopContext`] from a solver / counterexample assignment.
    pub fn from_assignment(values: &BTreeMap<String, i64>) -> Option<Self> {
        Some(Self {
            consecutive_stop_refusals: u32::try_from(*values.get("consecutive_stop_refusals")?).ok()?,
            open_claims: u32::try_from(*values.get("open_claims")?).ok()?,
            pending_tests: *values.get("pending_tests")? != 0,
            budget_remaining_pct: pct_from_assignment(values, "budget_remaining_pct")?,
        })
    }
}

/// Stop-gate outcome returned by `stop_check`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum StopDecision {
    AllowStop,
    Continue { reason: String },
}

/// Complete set of verified harness policy hooks ("Control eBPF").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyBundle {
    pub should_compact: HookPolicy<bool>,
    pub compact_action: HookPolicy<CompactAction>,
    pub choose_effort: HookPolicy<EffortLevel>,
    pub choose_provider: HookPolicy<ProviderChoice>,
    pub stop_check: HookPolicy<StopDecision>,
}

/// Operator-controlled Trusted Computing Base (TCB) safety thresholds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SafetyBounds {
    pub hard_overflow_pct: u8,
    pub min_compact_cooldown: u32,
    pub min_pinned_turns: u16,
    pub low_budget_pct: u8,
    pub max_stop_refusals: u32,
}

impl SafetyBounds {
    /// Returns `hard_overflow_pct` clamped to the percentage domain `0..=100`.
    pub const fn effective_hard_overflow_pct(self) -> u8 {
        if self.hard_overflow_pct > MAX_PERCENT {
            MAX_PERCENT
        } else {
            self.hard_overflow_pct
        }
    }

    /// Returns `low_budget_pct` clamped to the percentage domain `0..=100`.
    pub const fn effective_low_budget_pct(self) -> u8 {
        if self.low_budget_pct > MAX_PERCENT {
            MAX_PERCENT
        } else {
            self.low_budget_pct
        }
    }
}

impl Default for SafetyBounds {
    fn default() -> Self {
        Self {
            hard_overflow_pct: 90,
            min_compact_cooldown: 2,
            min_pinned_turns: 4,
            low_budget_pct: 15,
            max_stop_refusals: 3,
        }
    }
}

impl PolicyBundle {
    /// Returns a sensible default policy bundle that satisfies all 5 safety
    /// invariants under [`SafetyBounds::default()`].
    pub fn default_safe() -> Self {
        Self::default_safe_for(&SafetyBounds::default())
    }

    /// Returns a sensible default policy bundle parameterized by `bounds` so
    /// every safety invariant holds out of the box.
    pub fn default_safe_for(bounds: &SafetyBounds) -> Self {
        let hard_overflow = bounds.effective_hard_overflow_pct();
        let low_budget = bounds.effective_low_budget_pct();
        let proactive_pct = hard_overflow.saturating_sub(15);
        let artifact_pct = hard_overflow.saturating_sub(40);
        let safe_keep = bounds.min_pinned_turns;
        let generous_keep = bounds.min_pinned_turns.saturating_add(2);
        let critical_budget = low_budget.saturating_add(25).min(MAX_PERCENT);
        let retry_budget = low_budget.saturating_add(15).min(MAX_PERCENT);

        Self {
            should_compact: HookPolicy::new(
                vec![
                    Rule::new(Expr::cmp("context_used_pct", CmpOp::Ge, i64::from(hard_overflow)), true),
                    Rule::new(
                        Expr::cmp("turns_since_compact", CmpOp::Lt, i64::from(bounds.min_compact_cooldown)),
                        false,
                    ),
                    Rule::new(Expr::cmp("context_used_pct", CmpOp::Ge, i64::from(proactive_pct)), true),
                    Rule::new(
                        Expr::and(vec![
                            Expr::cmp("artifact_bytes_kb", CmpOp::Ge, 512),
                            Expr::cmp("context_used_pct", CmpOp::Ge, i64::from(artifact_pct)),
                        ]),
                        true,
                    ),
                ],
                false,
            ),
            compact_action: HookPolicy::new(
                vec![
                    Rule::new(
                        Expr::cmp("context_used_pct", CmpOp::Ge, i64::from(hard_overflow)),
                        CompactAction::KeepRecent { turns: safe_keep },
                    ),
                    Rule::new(
                        Expr::cmp("artifact_bytes_kb", CmpOp::Ge, 512),
                        CompactAction::DropStaleArtifacts {
                            keep_recent: generous_keep,
                        },
                    ),
                    Rule::new(
                        Expr::cmp("context_used_pct", CmpOp::Ge, i64::from(proactive_pct)),
                        CompactAction::SummarizeOlder {
                            keep_recent: generous_keep,
                        },
                    ),
                ],
                CompactAction::NoOp,
            ),
            choose_effort: HookPolicy::new(
                vec![
                    Rule::new(
                        Expr::cmp("budget_remaining_pct", CmpOp::Le, i64::from(low_budget)),
                        EffortLevel::Low,
                    ),
                    Rule::new(
                        Expr::and(vec![
                            Expr::bool_field("is_critical_path"),
                            Expr::cmp("budget_remaining_pct", CmpOp::Ge, i64::from(critical_budget)),
                        ]),
                        EffortLevel::High,
                    ),
                    Rule::new(
                        Expr::and(vec![
                            Expr::cmp("retry_count", CmpOp::Ge, 2),
                            Expr::cmp("budget_remaining_pct", CmpOp::Ge, i64::from(retry_budget)),
                        ]),
                        EffortLevel::High,
                    ),
                ],
                EffortLevel::Medium,
            ),
            choose_provider: HookPolicy::new(
                vec![
                    Rule::new(
                        Expr::and(vec![
                            Expr::bool_field("primary_cooling"),
                            Expr::bool_field("fallback_available"),
                        ]),
                        ProviderChoice::Fallback,
                    ),
                    Rule::new(
                        Expr::cmp("budget_remaining_pct", CmpOp::Le, i64::from(low_budget)),
                        ProviderChoice::CheapestAvailable,
                    ),
                    Rule::new(
                        Expr::and(vec![
                            Expr::cmp("primary_headroom_pct", CmpOp::Le, 10),
                            Expr::bool_field("fallback_available"),
                        ]),
                        ProviderChoice::Fallback,
                    ),
                ],
                ProviderChoice::LowestLatency,
            ),
            stop_check: HookPolicy::new(
                vec![
                    Rule::new(
                        Expr::cmp(
                            "consecutive_stop_refusals",
                            CmpOp::Ge,
                            i64::from(bounds.max_stop_refusals),
                        ),
                        StopDecision::AllowStop,
                    ),
                    Rule::new(Expr::cmp("budget_remaining_pct", CmpOp::Le, 5), StopDecision::AllowStop),
                    Rule::new(
                        Expr::bool_field("pending_tests"),
                        StopDecision::Continue {
                            reason: "pending tests".to_owned(),
                        },
                    ),
                    Rule::new(
                        Expr::cmp("open_claims", CmpOp::Gt, 0),
                        StopDecision::Continue {
                            reason: "open claims remain".to_owned(),
                        },
                    ),
                ],
                StopDecision::AllowStop,
            ),
        }
    }

    /// Validates all 5 hooks against [`ValidationBounds::default()`].
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_bounds(self, ValidationBounds::default())
    }
}

/// Identifies one of the 5 harness policy hooks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookKind {
    ShouldCompact,
    CompactAction,
    ChooseEffort,
    ChooseProvider,
    StopCheck,
}

impl HookKind {
    pub const fn name(self) -> &'static str {
        match self {
            Self::ShouldCompact => "should_compact",
            Self::CompactAction => "compact_action",
            Self::ChooseEffort => "choose_effort",
            Self::ChooseProvider => "choose_provider",
            Self::StopCheck => "stop_check",
        }
    }

    /// Returns the typed field schema (including exact integer domains) for this hook.
    pub const fn schema(self) -> &'static [FieldSpec] {
        match self {
            Self::ShouldCompact | Self::CompactAction => COMPACT_SCHEMA,
            Self::ChooseEffort => EFFORT_SCHEMA,
            Self::ChooseProvider => PROVIDER_SCHEMA,
            Self::StopCheck => STOP_SCHEMA,
        }
    }
}

impl fmt::Display for HookKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Field type inside a hook's typed context schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldType {
    Int,
    Bool,
}

impl fmt::Display for FieldType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Int => "int",
            Self::Bool => "bool",
        })
    }
}

/// Static schema entry for a single context field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldSpec {
    pub name: &'static str,
    pub ty: FieldType,
    pub min: i64,
    pub max: i64,
}

const PCT_MAX: i64 = 100;
const U16_MAX: i64 = u16::MAX as i64;
const U32_MAX: i64 = u32::MAX as i64;

pub const COMPACT_SCHEMA: &[FieldSpec] = &[
    FieldSpec {
        name: "context_used_pct",
        ty: FieldType::Int,
        min: 0,
        max: PCT_MAX,
    },
    FieldSpec {
        name: "turns_since_compact",
        ty: FieldType::Int,
        min: 0,
        max: U32_MAX,
    },
    FieldSpec {
        name: "total_turns",
        ty: FieldType::Int,
        min: 0,
        max: U32_MAX,
    },
    FieldSpec {
        name: "pinned_turns",
        ty: FieldType::Int,
        min: 0,
        max: U16_MAX,
    },
    FieldSpec {
        name: "artifact_bytes_kb",
        ty: FieldType::Int,
        min: 0,
        max: U32_MAX,
    },
];

pub const EFFORT_SCHEMA: &[FieldSpec] = &[
    FieldSpec {
        name: "budget_remaining_pct",
        ty: FieldType::Int,
        min: 0,
        max: PCT_MAX,
    },
    FieldSpec {
        name: "retry_count",
        ty: FieldType::Int,
        min: 0,
        max: U32_MAX,
    },
    FieldSpec {
        name: "context_used_pct",
        ty: FieldType::Int,
        min: 0,
        max: PCT_MAX,
    },
    FieldSpec {
        name: "is_critical_path",
        ty: FieldType::Bool,
        min: 0,
        max: 1,
    },
];

pub const PROVIDER_SCHEMA: &[FieldSpec] = &[
    FieldSpec {
        name: "primary_cooling",
        ty: FieldType::Bool,
        min: 0,
        max: 1,
    },
    FieldSpec {
        name: "primary_headroom_pct",
        ty: FieldType::Int,
        min: 0,
        max: PCT_MAX,
    },
    FieldSpec {
        name: "fallback_available",
        ty: FieldType::Bool,
        min: 0,
        max: 1,
    },
    FieldSpec {
        name: "budget_remaining_pct",
        ty: FieldType::Int,
        min: 0,
        max: PCT_MAX,
    },
];

pub const STOP_SCHEMA: &[FieldSpec] = &[
    FieldSpec {
        name: "consecutive_stop_refusals",
        ty: FieldType::Int,
        min: 0,
        max: U32_MAX,
    },
    FieldSpec {
        name: "open_claims",
        ty: FieldType::Int,
        min: 0,
        max: U32_MAX,
    },
    FieldSpec {
        name: "pending_tests",
        ty: FieldType::Bool,
        min: 0,
        max: 1,
    },
    FieldSpec {
        name: "budget_remaining_pct",
        ty: FieldType::Int,
        min: 0,
        max: PCT_MAX,
    },
];

/// Hard static complexity limits enforced before evaluation or verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationBounds {
    pub max_rules: usize,
    pub max_expr_depth: usize,
    pub max_expr_nodes: usize,
}

impl Default for ValidationBounds {
    fn default() -> Self {
        Self {
            max_rules: 64,
            max_expr_depth: 8,
            max_expr_nodes: 128,
        }
    }
}

/// Static AST complexity or schema error returned by [`validate_bounds`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "error", rename_all = "snake_case")]
pub enum ValidationError {
    TooManyRules {
        hook: HookKind,
        count: usize,
        max: usize,
    },
    ExprTooDeep {
        hook: HookKind,
        rule_index: usize,
        depth: usize,
        max: usize,
    },
    TooManyExprNodes {
        hook: HookKind,
        rule_index: usize,
        nodes: usize,
        max: usize,
    },
    UnknownField {
        hook: HookKind,
        rule_index: usize,
        field: String,
    },
    FieldTypeMismatch {
        hook: HookKind,
        rule_index: usize,
        field: String,
        expected: FieldType,
        actual: FieldType,
    },
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyRules { hook, count, max } => {
                write!(f, "hook `{hook}` has {count} rules, exceeding limit of {max}")
            }
            Self::ExprTooDeep {
                hook,
                rule_index,
                depth,
                max,
            } => write!(
                f,
                "hook `{hook}` rule {rule_index} expression depth {depth} exceeds limit of {max}"
            ),
            Self::TooManyExprNodes {
                hook,
                rule_index,
                nodes,
                max,
            } => write!(
                f,
                "hook `{hook}` rule {rule_index} has {nodes} expression nodes, exceeding limit of {max}"
            ),
            Self::UnknownField {
                hook,
                rule_index,
                field,
            } => write!(f, "hook `{hook}` rule {rule_index} references unknown field `{field}`"),
            Self::FieldTypeMismatch {
                hook,
                rule_index,
                field,
                expected,
                actual,
            } => write!(
                f,
                "hook `{hook}` rule {rule_index} uses field `{field}` as {expected}, but schema declares {actual}"
            ),
        }
    }
}

impl std::error::Error for ValidationError {}

/// Validates every hook in `bundle` against `bounds` and its typed field schema.
pub fn validate_bounds(bundle: &PolicyBundle, bounds: ValidationBounds) -> Result<(), ValidationError> {
    validate_hook(&bundle.should_compact, HookKind::ShouldCompact, bounds)?;
    validate_hook(&bundle.compact_action, HookKind::CompactAction, bounds)?;
    validate_hook(&bundle.choose_effort, HookKind::ChooseEffort, bounds)?;
    validate_hook(&bundle.choose_provider, HookKind::ChooseProvider, bounds)?;
    validate_hook(&bundle.stop_check, HookKind::StopCheck, bounds)?;
    Ok(())
}

/// Validates a single [`HookPolicy`] against `bounds` and `hook`'s typed field schema.
pub fn validate_hook<O>(
    policy: &HookPolicy<O>,
    hook: HookKind,
    bounds: ValidationBounds,
) -> Result<(), ValidationError> {
    if policy.rules.len() > bounds.max_rules {
        return Err(ValidationError::TooManyRules {
            hook,
            count: policy.rules.len(),
            max: bounds.max_rules,
        });
    }
    let schema = hook.schema();
    for (rule_index, rule) in policy.rules.iter().enumerate() {
        let mut nodes = 0usize;
        validate_expr(&rule.when, hook, rule_index, schema, bounds, 1, &mut nodes)?;
    }
    Ok(())
}

fn validate_expr(
    expr: &Expr,
    hook: HookKind,
    rule_index: usize,
    schema: &[FieldSpec],
    bounds: ValidationBounds,
    depth: usize,
    nodes: &mut usize,
) -> Result<(), ValidationError> {
    if depth > bounds.max_expr_depth {
        return Err(ValidationError::ExprTooDeep {
            hook,
            rule_index,
            depth,
            max: bounds.max_expr_depth,
        });
    }
    *nodes = nodes.saturating_add(1);
    if *nodes > bounds.max_expr_nodes {
        return Err(ValidationError::TooManyExprNodes {
            hook,
            rule_index,
            nodes: *nodes,
            max: bounds.max_expr_nodes,
        });
    }

    match expr {
        Expr::True | Expr::False => Ok(()),
        Expr::Cmp { field, .. } => check_field(field, FieldType::Int, hook, rule_index, schema),
        Expr::BoolField(field) => check_field(field, FieldType::Bool, hook, rule_index, schema),
        Expr::Not(inner) => validate_expr(inner, hook, rule_index, schema, bounds, depth + 1, nodes),
        Expr::And(items) | Expr::Or(items) => {
            for item in items {
                validate_expr(item, hook, rule_index, schema, bounds, depth + 1, nodes)?;
            }
            Ok(())
        }
    }
}

fn check_field(
    field: &str,
    expected: FieldType,
    hook: HookKind,
    rule_index: usize,
    schema: &[FieldSpec],
) -> Result<(), ValidationError> {
    let Some(spec) = schema.iter().find(|spec| spec.name == field) else {
        return Err(ValidationError::UnknownField {
            hook,
            rule_index,
            field: field.to_owned(),
        });
    };
    if spec.ty != expected {
        return Err(ValidationError::FieldTypeMismatch {
            hook,
            rule_index,
            field: field.to_owned(),
            expected,
            actual: spec.ty,
        });
    }
    Ok(())
}
