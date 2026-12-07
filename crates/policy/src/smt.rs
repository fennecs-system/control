//! SMT-LIB2 encoder (`QF_LIA`) for Control eBPF safety invariants.
//!
//! For each hard safety invariant, [`emit_invariant_smt`] produces a
//! self-contained SMT-LIB2 script asserting the hook's typed field domain
//! conjoined with the negation of the invariant:
//!
//! ```text
//! (set-logic QF_LIA)
//! (declare-const ...)
//! (assert (and <domain> (not <invariant>)))
//! (check-sat)
//! (get-model)
//! ```
//!
//! An `unsat` verdict proves the invariant holds for every legal input in the
//! hook's domain; a `sat` verdict yields a concrete counterexample model.

use crate::ast::{
    CmpOp, CompactAction, EffortLevel, Expr, FieldSpec, FieldType, HookKind, HookPolicy, PolicyBundle, SafetyBounds,
    StopDecision,
};
use serde::{Deserialize, Serialize};
use std::fmt::{self, Write as _};

/// The 5 hard TCB safety invariants verified before activating a [`PolicyBundle`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Invariant {
    /// `context_used_pct >= hard_overflow_pct => should_compact == true`
    NoContextOverflow,
    /// `turns_since_compact < min_compact_cooldown && context_used_pct < hard_overflow_pct => should_compact == false`
    NoCompactionThrash,
    /// Every `compact_action` output preserves at least `min_pinned_turns` recent turns (`NoOp` preserves all).
    PreservePinnedEvidence,
    /// `budget_remaining_pct <= low_budget_pct => choose_effort != High`
    OperatorBudgetCeiling,
    /// `consecutive_stop_refusals >= max_stop_refusals => stop_check == AllowStop`
    BoundedStopRefusals,
}

impl Invariant {
    /// All 5 hard safety invariants in canonical verification order.
    pub const ALL: [Self; 5] = [
        Self::NoContextOverflow,
        Self::NoCompactionThrash,
        Self::PreservePinnedEvidence,
        Self::OperatorBudgetCeiling,
        Self::BoundedStopRefusals,
    ];

    /// Stable snake_case identifier for reports and SMT comments.
    pub const fn name(self) -> &'static str {
        match self {
            Self::NoContextOverflow => "no_context_overflow",
            Self::NoCompactionThrash => "no_compaction_thrash",
            Self::PreservePinnedEvidence => "preserve_pinned_evidence",
            Self::OperatorBudgetCeiling => "operator_budget_ceiling",
            Self::BoundedStopRefusals => "bounded_stop_refusals",
        }
    }

    /// The hook constrained by this invariant.
    pub const fn hook(self) -> HookKind {
        match self {
            Self::NoContextOverflow | Self::NoCompactionThrash => HookKind::ShouldCompact,
            Self::PreservePinnedEvidence => HookKind::CompactAction,
            Self::OperatorBudgetCeiling => HookKind::ChooseEffort,
            Self::BoundedStopRefusals => HookKind::StopCheck,
        }
    }
}

impl fmt::Display for Invariant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Emits a complete SMT-LIB2 (`QF_LIA`) script checking whether `bundle` can
/// violate `invariant` under `bounds`.
pub fn emit_invariant_smt(bundle: &PolicyBundle, bounds: &SafetyBounds, invariant: Invariant) -> String {
    let schema = invariant.hook().schema();
    let domain = encode_domain(schema);
    let invariant_term = encode_invariant_term(bundle, bounds, invariant);

    let mut script = String::new();
    let _ = writeln!(script, "; Control eBPF safety invariant: {}", invariant.name());
    let _ = writeln!(script, "(set-logic QF_LIA)");
    for field in schema {
        let sort = match field.ty {
            FieldType::Int => "Int",
            FieldType::Bool => "Bool",
        };
        let _ = writeln!(script, "(declare-const {} {sort})", field.name);
    }
    let _ = writeln!(script, "(assert (and {domain} (not {invariant_term})))");
    let _ = writeln!(script, "(check-sat)");
    let _ = writeln!(script, "(get-model)");
    script
}

/// Emits SMT-LIB2 scripts for all 5 hard safety invariants in [`Invariant::ALL`].
pub fn emit_all_invariants_smt(bundle: &PolicyBundle, bounds: &SafetyBounds) -> Vec<(Invariant, String)> {
    Invariant::ALL
        .into_iter()
        .map(|inv| (inv, emit_invariant_smt(bundle, bounds, inv)))
        .collect()
}

/// Encodes an [`Expr`] into a valid SMT-LIB2 boolean term.
pub fn encode_expr(expr: &Expr) -> String {
    match expr {
        Expr::True => "true".to_owned(),
        Expr::False => "false".to_owned(),
        Expr::BoolField(field) => field.clone(),
        Expr::Cmp { field, op, value } => {
            let rhs = smt_int(*value);
            match op {
                CmpOp::Lt => format!("(< {field} {rhs})"),
                CmpOp::Le => format!("(<= {field} {rhs})"),
                CmpOp::Eq => format!("(= {field} {rhs})"),
                CmpOp::Ne => format!("(not (= {field} {rhs}))"),
                CmpOp::Ge => format!("(>= {field} {rhs})"),
                CmpOp::Gt => format!("(> {field} {rhs})"),
            }
        }
        Expr::Not(inner) => format!("(not {})", encode_expr(inner)),
        Expr::And(items) => match items.as_slice() {
            [] => "true".to_owned(),
            [only] => encode_expr(only),
            many => {
                let parts: Vec<String> = many.iter().map(encode_expr).collect();
                format!("(and {})", parts.join(" "))
            }
        },
        Expr::Or(items) => match items.as_slice() {
            [] => "false".to_owned(),
            [only] => encode_expr(only),
            many => {
                let parts: Vec<String> = many.iter().map(encode_expr).collect();
                format!("(or {})", parts.join(" "))
            }
        },
    }
}

fn encode_domain(schema: &[FieldSpec]) -> String {
    let mut constraints = Vec::new();
    for field in schema {
        if field.ty == FieldType::Int {
            constraints.push(format!("(>= {} {})", field.name, smt_int(field.min)));
            constraints.push(format!("(<= {} {})", field.name, smt_int(field.max)));
        }
    }
    match constraints.as_slice() {
        [] => "true".to_owned(),
        [only] => only.clone(),
        many => format!("(and {})", many.join(" ")),
    }
}

fn encode_policy_ite<O>(policy: &HookPolicy<O>, mut encode_output: impl FnMut(&O) -> String) -> String {
    let mut acc = encode_output(&policy.default);
    for rule in policy.rules.iter().rev() {
        let cond = encode_expr(&rule.when);
        let then_term = encode_output(&rule.then);
        acc = format!("(ite {cond} {then_term} {acc})");
    }
    acc
}

fn encode_invariant_term(bundle: &PolicyBundle, bounds: &SafetyBounds, invariant: Invariant) -> String {
    match invariant {
        Invariant::NoContextOverflow => {
            let pre = format!(
                "(>= context_used_pct {})",
                smt_int(i64::from(bounds.effective_hard_overflow_pct()))
            );
            let out = encode_policy_ite(&bundle.should_compact, |&b| bool_lit(b).to_owned());
            format!("(=> {pre} {out})")
        }
        Invariant::NoCompactionThrash => {
            let pre = format!(
                "(and (< turns_since_compact {}) (< context_used_pct {}))",
                smt_int(i64::from(bounds.min_compact_cooldown)),
                smt_int(i64::from(bounds.effective_hard_overflow_pct())),
            );
            let out = encode_policy_ite(&bundle.should_compact, |&b| bool_lit(b).to_owned());
            format!("(=> {pre} (not {out}))")
        }
        Invariant::PreservePinnedEvidence => {
            let min_pinned = smt_int(i64::from(bounds.min_pinned_turns));
            encode_policy_ite(&bundle.compact_action, |action| match action {
                CompactAction::NoOp => "true".to_owned(),
                CompactAction::KeepRecent { turns } => format!("(>= {} {min_pinned})", smt_int(i64::from(*turns))),
                CompactAction::SummarizeOlder { keep_recent } | CompactAction::DropStaleArtifacts { keep_recent } => {
                    format!("(>= {} {min_pinned})", smt_int(i64::from(*keep_recent)))
                }
            })
        }
        Invariant::OperatorBudgetCeiling => {
            let pre = format!(
                "(<= budget_remaining_pct {})",
                smt_int(i64::from(bounds.effective_low_budget_pct()))
            );
            // Encode EffortLevel as Int: Low=0, Medium=1, High=2.
            let out = encode_policy_ite(&bundle.choose_effort, |effort| match effort {
                EffortLevel::Low => "0".to_owned(),
                EffortLevel::Medium => "1".to_owned(),
                EffortLevel::High => "2".to_owned(),
            });
            format!("(=> {pre} (not (= {out} 2)))")
        }
        Invariant::BoundedStopRefusals => {
            let pre = format!(
                "(>= consecutive_stop_refusals {})",
                smt_int(i64::from(bounds.max_stop_refusals))
            );
            let out = encode_policy_ite(&bundle.stop_check, |decision| match decision {
                StopDecision::AllowStop => "true".to_owned(),
                StopDecision::Continue { .. } => "false".to_owned(),
            });
            format!("(=> {pre} {out})")
        }
    }
}

/// Outcome returned by an external SMT solver checking an emitted SMT-LIB2 script.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SmtOutcome {
    /// Negation of the invariant is unsatisfiable (invariant holds universally).
    Unsat,
    /// Negation of the invariant is satisfiable (a counterexample model exists).
    Sat { model: String },
    /// Solver returned `unknown` or an unrecognized status.
    Unknown { raw_output: String },
}

/// Pure solver backend interface implemented outside `control-policy` by any
/// host or container effect adapter that executes an external SMT solver
/// (such as `z3 -in`).
///
/// Keeping execution behind this trait preserves `control-policy` as a pure
/// leaf crate with zero I/O and zero OS process execution.
pub trait SmtBackend {
    type Error;

    /// Executes an emitted SMT-LIB2 script and returns its parsed verdict.
    fn check_smt(&self, smt2: &str) -> Result<SmtOutcome, Self::Error>;

    /// Emits the SMT-LIB2 script for `invariant` and delegates execution to [`Self::check_smt`].
    fn check_invariant(
        &self,
        bundle: &PolicyBundle,
        bounds: &SafetyBounds,
        invariant: Invariant,
    ) -> Result<SmtOutcome, Self::Error> {
        let smt2 = emit_invariant_smt(bundle, bounds, invariant);
        self.check_smt(&smt2)
    }
}

/// Pure parser for standard `z3 -in` stdout (`unsat`, `sat` + model, or `unknown`).
pub fn parse_z3_output(stdout: &str) -> SmtOutcome {
    let mut lines = stdout.lines().map(str::trim).filter(|line| !line.is_empty());
    match lines.next() {
        Some("unsat") => SmtOutcome::Unsat,
        Some("sat") => {
            let model = lines.collect::<Vec<_>>().join("\n");
            SmtOutcome::Sat { model }
        }
        _ => SmtOutcome::Unknown {
            raw_output: stdout.trim().to_owned(),
        },
    }
}

fn smt_int(value: i64) -> String {
    if value >= 0 {
        value.to_string()
    } else {
        format!("(- {})", value.unsigned_abs())
    }
}

const fn bool_lit(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}
