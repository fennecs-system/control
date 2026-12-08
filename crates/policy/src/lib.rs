//! Control eBPF: total, loop-free harness policy hooks with SMT-LIB2 encoding
//! and exact safety-invariant verification.
//!
//! Control's Rust runtime remains the Trusted Computing Base (TCB) owning
//! token/cost accounting, compaction execution, and sandbox boundaries. This
//! leaf crate defines the pure Policy AST / JSON-IR ([`PolicyBundle`],
//! [`HookPolicy`], [`Rule`], [`Expr`]), static complexity and schema validation
//! ([`validate_bounds`]), deterministic evaluators for all 5 harness hooks,
//! `QF_LIA` SMT-LIB2 emission ([`emit_invariant_smt`]), and a hermetic exact
//! partition-point verifier ([`verify_bundle`]) returning concrete
//! [`Counterexample`]s on any safety violation.

pub mod ast;
pub mod eval;
pub mod smt;
pub mod verify;

pub use ast::{
    COMPACT_SCHEMA, CmpOp, CompactAction, CompactContext, EFFORT_SCHEMA, EffortContext, EffortLevel, Expr, FieldSpec,
    FieldType, HookKind, HookPolicy, MAX_PERCENT, PROVIDER_SCHEMA, PolicyBundle, ProviderChoice, ProviderContext, Rule,
    STOP_SCHEMA, SafetyBounds, StopContext, StopDecision, ValidationBounds, ValidationError, validate_bounds,
    validate_hook,
};
pub use eval::{
    FieldLookup, eval_expr, eval_hook, evaluate_choose_effort, evaluate_choose_provider, evaluate_compact_action,
    evaluate_should_compact, evaluate_stop_check,
};
pub use smt::{
    Invariant, SmtBackend, SmtOutcome, emit_all_invariants_smt, emit_invariant_smt, encode_expr, parse_z3_output,
};
pub use verify::{Counterexample, InvariantResult, VerificationReport, verify_bundle, verify_bundle_with_bounds};

#[cfg(test)]
mod tests;
