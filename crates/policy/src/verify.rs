//! Hermetic exact partition-point verifier for Control eBPF safety invariants.
//!
//! Because [`Expr`] predicates are boolean combinations of unary threshold
//! comparisons (`field <op> const`) and boolean fields over finite rectangular
//! domains, collecting all threshold constants from the policy and safety
//! invariant partitions each integer field's domain into finitely many exact
//! equivalence classes. Checking one canonical representative per equivalence
//! class (accelerated by sound 3-valued partial-evaluation pruning) is
//! mathematically equivalent to `QF_LIA` satisfiability while running in
//! sub-millisecond pure Rust with zero external binaries and zero I/O.
//!
//! External SMT solvers (such as `z3 -in`) can plug in outside this crate by
//! implementing [`crate::SmtBackend`] and parsing stdout with
//! [`crate::parse_z3_output`].

use crate::ast::{
    CmpOp, CompactAction, CompactContext, EffortContext, EffortLevel, Expr, FieldSpec, FieldType, HookPolicy,
    PolicyBundle, SafetyBounds, StopContext, StopDecision, ValidationBounds, ValidationError, validate_bounds,
};
use crate::smt::{Invariant, emit_invariant_smt};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Concrete counterexample proving that a policy violates a hard safety invariant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counterexample {
    pub invariant: Invariant,
    pub assignment: BTreeMap<String, i64>,
    pub actual_output: String,
    pub smt2: String,
}

impl Counterexample {
    /// Decodes the assignment as a [`CompactContext`] when applicable.
    pub fn as_compact_context(&self) -> Option<CompactContext> {
        CompactContext::from_assignment(&self.assignment)
    }

    /// Decodes the assignment as an [`EffortContext`] when applicable.
    pub fn as_effort_context(&self) -> Option<EffortContext> {
        EffortContext::from_assignment(&self.assignment)
    }

    /// Decodes the assignment as a [`StopContext`] when applicable.
    pub fn as_stop_context(&self) -> Option<StopContext> {
        StopContext::from_assignment(&self.assignment)
    }
}

/// Verification outcome for a single safety invariant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvariantResult {
    pub invariant: Invariant,
    pub passed: bool,
    pub counterexample: Option<Counterexample>,
    pub smt2: String,
}

/// Complete verification report for a [`PolicyBundle`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationReport {
    pub validation_error: Option<ValidationError>,
    pub results: Vec<InvariantResult>,
}

impl VerificationReport {
    /// Returns `true` iff static validation succeeded and all 5 safety invariants passed.
    pub fn is_verified(&self) -> bool {
        self.validation_error.is_none()
            && self.results.len() == Invariant::ALL.len()
            && self.results.iter().all(|r| r.passed)
    }

    /// Iterates over all concrete counterexamples produced by failed invariants.
    pub fn counterexamples(&self) -> impl Iterator<Item = &Counterexample> {
        self.results.iter().filter_map(|r| r.counterexample.as_ref())
    }

    /// Looks up the verification result for a specific [`Invariant`].
    pub fn result(&self, invariant: Invariant) -> Option<&InvariantResult> {
        self.results.iter().find(|r| r.invariant == invariant)
    }
}

/// Verifies `bundle` against all 5 hard safety invariants under `bounds`
/// using [`ValidationBounds::default()`].
pub fn verify_bundle(bundle: &PolicyBundle, bounds: &SafetyBounds) -> VerificationReport {
    verify_bundle_with_bounds(bundle, bounds, ValidationBounds::default())
}

/// Verifies `bundle` with explicit static [`ValidationBounds`] and TCB [`SafetyBounds`].
pub fn verify_bundle_with_bounds(
    bundle: &PolicyBundle,
    bounds: &SafetyBounds,
    validation_bounds: ValidationBounds,
) -> VerificationReport {
    if let Err(err) = validate_bounds(bundle, validation_bounds) {
        return VerificationReport {
            validation_error: Some(err),
            results: Vec::new(),
        };
    }

    let results = Invariant::ALL
        .into_iter()
        .map(|inv| verify_invariant(bundle, bounds, inv))
        .collect();

    VerificationReport {
        validation_error: None,
        results,
    }
}

fn verify_invariant(bundle: &PolicyBundle, bounds: &SafetyBounds, invariant: Invariant) -> InvariantResult {
    let smt2 = emit_invariant_smt(bundle, bounds, invariant);
    let schema = invariant.hook().schema();

    let violation = match invariant {
        Invariant::NoContextOverflow => {
            let pre = Expr::cmp(
                "context_used_pct",
                CmpOp::Ge,
                i64::from(bounds.effective_hard_overflow_pct()),
            );
            find_counterexample(
                schema,
                &pre,
                &bundle.should_compact,
                |&compact| compact,
                |&compact| compact.to_string(),
            )
        }
        Invariant::NoCompactionThrash => {
            let pre = Expr::and(vec![
                Expr::cmp("turns_since_compact", CmpOp::Lt, i64::from(bounds.min_compact_cooldown)),
                Expr::cmp(
                    "context_used_pct",
                    CmpOp::Lt,
                    i64::from(bounds.effective_hard_overflow_pct()),
                ),
            ]);
            find_counterexample(
                schema,
                &pre,
                &bundle.should_compact,
                |&compact| !compact,
                |&compact| compact.to_string(),
            )
        }
        Invariant::PreservePinnedEvidence => {
            let min_pinned = bounds.min_pinned_turns;
            find_counterexample(
                schema,
                &Expr::True,
                &bundle.compact_action,
                |action: &CompactAction| action.preserves_at_least(min_pinned),
                |action| format!("{action:?}"),
            )
        }
        Invariant::OperatorBudgetCeiling => {
            let pre = Expr::cmp(
                "budget_remaining_pct",
                CmpOp::Le,
                i64::from(bounds.effective_low_budget_pct()),
            );
            find_counterexample(
                schema,
                &pre,
                &bundle.choose_effort,
                |&effort| effort != EffortLevel::High,
                |effort| format!("{effort:?}"),
            )
        }
        Invariant::BoundedStopRefusals => {
            let pre = Expr::cmp(
                "consecutive_stop_refusals",
                CmpOp::Ge,
                i64::from(bounds.max_stop_refusals),
            );
            find_counterexample(
                schema,
                &pre,
                &bundle.stop_check,
                |decision| matches!(decision, StopDecision::AllowStop),
                |decision| format!("{decision:?}"),
            )
        }
    };

    match violation {
        Some((assignment, actual_output)) => InvariantResult {
            invariant,
            passed: false,
            counterexample: Some(Counterexample {
                invariant,
                assignment,
                actual_output,
                smt2: smt2.clone(),
            }),
            smt2,
        },
        None => InvariantResult {
            invariant,
            passed: true,
            counterexample: None,
            smt2,
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TriBool {
    True,
    False,
    Unknown,
}

struct SearchVar {
    slot: usize,
    points: Vec<i64>,
}

fn find_counterexample<O>(
    schema: &[FieldSpec],
    precondition: &Expr,
    policy: &HookPolicy<O>,
    is_safe: impl Fn(&O) -> bool,
    format_output: impl Fn(&O) -> String,
) -> Option<(BTreeMap<String, i64>, String)> {
    let mut pre_referenced = vec![false; schema.len()];
    let mut any_referenced = vec![false; schema.len()];
    let mut thresholds: Vec<BTreeSet<i64>> = vec![BTreeSet::new(); schema.len()];

    collect_expr_info(schema, precondition, &mut pre_referenced, &mut thresholds);
    for (slot, flag) in pre_referenced.iter().enumerate() {
        if *flag {
            any_referenced[slot] = true;
        }
    }
    for rule in &policy.rules {
        collect_expr_info(schema, &rule.when, &mut any_referenced, &mut thresholds);
    }

    // Pre-assign unreferenced fields to their canonical domain minimum so they
    // never branch while still yielding a complete typed context assignment.
    let mut slots: Vec<Option<i64>> = vec![None; schema.len()];
    let mut pre_vars = Vec::new();
    let mut other_vars = Vec::new();

    for (slot, spec) in schema.iter().enumerate() {
        if !any_referenced[slot] {
            slots[slot] = Some(spec.min);
            continue;
        }
        let points = match spec.ty {
            FieldType::Bool => vec![0, 1],
            FieldType::Int => partition_points(spec.min, spec.max, &thresholds[slot]),
        };
        let var = SearchVar { slot, points };
        if pre_referenced[slot] {
            pre_vars.push(var);
        } else {
            other_vars.push(var);
        }
    }

    // Explore precondition-relevant variables first (smallest branching first)
    // so branches outside the invariant precondition prune immediately.
    pre_vars.sort_by_key(|v| v.points.len());
    other_vars.sort_by_key(|v| v.points.len());
    let mut search_vars = pre_vars;
    search_vars.extend(other_vars);

    let ctx = SearchContext {
        schema,
        precondition,
        policy,
        is_safe,
        format_output,
        search_vars,
    };
    ctx.search(0, &mut slots)
}

struct SearchContext<'a, O, S, F> {
    schema: &'a [FieldSpec],
    precondition: &'a Expr,
    policy: &'a HookPolicy<O>,
    is_safe: S,
    format_output: F,
    search_vars: Vec<SearchVar>,
}

impl<O, S, F> SearchContext<'_, O, S, F>
where
    S: Fn(&O) -> bool,
    F: Fn(&O) -> String,
{
    fn search(&self, depth: usize, slots: &mut [Option<i64>]) -> Option<(BTreeMap<String, i64>, String)> {
        let pre = eval_expr_partial(self.precondition, self.schema, slots);
        if pre == TriBool::False {
            return None;
        }

        let mut any_unknown = false;
        let mut any_reachable_unsafe = false;
        let mut hit_true_rule = false;

        for rule in &self.policy.rules {
            match eval_expr_partial(&rule.when, self.schema, slots) {
                TriBool::False => continue,
                TriBool::Unknown => {
                    any_unknown = true;
                    if !(self.is_safe)(&rule.then) {
                        any_reachable_unsafe = true;
                    }
                }
                TriBool::True => {
                    hit_true_rule = true;
                    if !any_unknown {
                        // Every earlier rule is definitely False, so this rule definitely fires.
                        if (self.is_safe)(&rule.then) {
                            return None;
                        }
                        if pre == TriBool::True {
                            return Some((build_assignment(self.schema, slots), (self.format_output)(&rule.then)));
                        }
                        // Precondition is still Unknown; continue branching, but later rules are dead.
                        any_reachable_unsafe = true;
                    } else if !(self.is_safe)(&rule.then) {
                        any_reachable_unsafe = true;
                    }
                    break;
                }
            }
        }

        if !hit_true_rule {
            if !any_unknown {
                // Every rule is definitely False, so default definitely fires.
                if (self.is_safe)(&self.policy.default) {
                    return None;
                }
                if pre == TriBool::True {
                    return Some((
                        build_assignment(self.schema, slots),
                        (self.format_output)(&self.policy.default),
                    ));
                }
                any_reachable_unsafe = true;
            } else if !(self.is_safe)(&self.policy.default) {
                any_reachable_unsafe = true;
            }
        }

        if !any_reachable_unsafe {
            return None;
        }

        let var = self.search_vars.get(depth)?;
        for &val in &var.points {
            slots[var.slot] = Some(val);
            if let Some(found) = self.search(depth + 1, slots) {
                return Some(found);
            }
        }
        slots[var.slot] = None;
        None
    }
}

fn build_assignment(schema: &[FieldSpec], slots: &[Option<i64>]) -> BTreeMap<String, i64> {
    schema
        .iter()
        .enumerate()
        .map(|(idx, spec)| (spec.name.to_owned(), slots[idx].unwrap_or(spec.min)))
        .collect()
}

fn field_slot(schema: &[FieldSpec], name: &str) -> Option<usize> {
    schema.iter().position(|spec| spec.name == name)
}

fn collect_expr_info(schema: &[FieldSpec], expr: &Expr, referenced: &mut [bool], thresholds: &mut [BTreeSet<i64>]) {
    match expr {
        Expr::True | Expr::False => {}
        Expr::Cmp { field, value, .. } => {
            if let Some(slot) = field_slot(schema, field) {
                referenced[slot] = true;
                thresholds[slot].insert(*value);
            }
        }
        Expr::BoolField(field) => {
            if let Some(slot) = field_slot(schema, field) {
                referenced[slot] = true;
            }
        }
        Expr::Not(inner) => collect_expr_info(schema, inner, referenced, thresholds),
        Expr::And(items) | Expr::Or(items) => {
            for item in items {
                collect_expr_info(schema, item, referenced, thresholds);
            }
        }
    }
}

/// Computes one canonical representative per exact threshold equivalence class
/// over `[min, max]` induced by `thresholds`.
fn partition_points(min: i64, max: i64, thresholds: &BTreeSet<i64>) -> Vec<i64> {
    let mut points = Vec::new();
    let mut cursor = min;
    for &c in thresholds.range(min..=max) {
        if cursor < c {
            points.push(cursor);
        }
        points.push(c);
        match c.checked_add(1) {
            Some(next) if next <= max => cursor = next,
            _ => return points,
        }
    }
    if cursor <= max {
        points.push(cursor);
    }
    points
}

fn eval_expr_partial(expr: &Expr, schema: &[FieldSpec], slots: &[Option<i64>]) -> TriBool {
    match expr {
        Expr::True => TriBool::True,
        Expr::False => TriBool::False,
        Expr::Cmp { field, op, value } => {
            let Some(slot) = field_slot(schema, field) else {
                return TriBool::False;
            };
            match slots[slot] {
                Some(lhs) => {
                    if op.eval(lhs, *value) {
                        TriBool::True
                    } else {
                        TriBool::False
                    }
                }
                None => TriBool::Unknown,
            }
        }
        Expr::BoolField(field) => {
            let Some(slot) = field_slot(schema, field) else {
                return TriBool::False;
            };
            match slots[slot] {
                Some(v) => {
                    if v != 0 {
                        TriBool::True
                    } else {
                        TriBool::False
                    }
                }
                None => TriBool::Unknown,
            }
        }
        Expr::Not(inner) => match eval_expr_partial(inner, schema, slots) {
            TriBool::True => TriBool::False,
            TriBool::False => TriBool::True,
            TriBool::Unknown => TriBool::Unknown,
        },
        Expr::And(items) => {
            let mut saw_unknown = false;
            for item in items {
                match eval_expr_partial(item, schema, slots) {
                    TriBool::False => return TriBool::False,
                    TriBool::Unknown => saw_unknown = true,
                    TriBool::True => {}
                }
            }
            if saw_unknown { TriBool::Unknown } else { TriBool::True }
        }
        Expr::Or(items) => {
            let mut saw_unknown = false;
            for item in items {
                match eval_expr_partial(item, schema, slots) {
                    TriBool::True => return TriBool::True,
                    TriBool::Unknown => saw_unknown = true,
                    TriBool::False => {}
                }
            }
            if saw_unknown { TriBool::Unknown } else { TriBool::False }
        }
    }
}
