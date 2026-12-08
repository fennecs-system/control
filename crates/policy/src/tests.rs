use crate::{
    CmpOp, CompactAction, CompactContext, EffortContext, EffortLevel, Expr, FieldType, HookKind, HookPolicy, Invariant,
    PolicyBundle, ProviderChoice, ProviderContext, Rule, SafetyBounds, SmtBackend, SmtOutcome, StopContext,
    StopDecision, ValidationBounds, ValidationError, emit_all_invariants_smt, emit_invariant_smt, encode_expr,
    eval_expr, evaluate_choose_effort, evaluate_choose_provider, evaluate_compact_action, evaluate_should_compact,
    evaluate_stop_check, parse_z3_output, validate_bounds, verify_bundle,
};
use std::collections::BTreeMap;

fn assert_balanced_parens(script: &str) {
    let mut depth: i32 = 0;
    for ch in script.chars() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                assert!(depth >= 0, "unbalanced closing paren in SMT-LIB2:\n{script}");
            }
            _ => {}
        }
    }
    assert_eq!(depth, 0, "unclosed parens in SMT-LIB2:\n{script}");
}

#[test]
fn default_safe_bundle_passes_all_five_invariants() {
    let bundle = PolicyBundle::default_safe();
    let bounds = SafetyBounds::default();

    assert_eq!(bundle.validate(), Ok(()));

    let report = verify_bundle(&bundle, &bounds);
    assert!(report.is_verified(), "expected default_safe to verify: {report:#?}");
    assert_eq!(report.validation_error, None);
    assert_eq!(report.results.len(), 5);
    assert_eq!(report.counterexamples().count(), 0);

    for inv in Invariant::ALL {
        let res = report.result(inv).expect("result present for invariant");
        assert!(res.passed, "invariant {inv} unexpectedly failed");
        assert!(res.counterexample.is_none());
        assert_balanced_parens(&res.smt2);
    }
}

#[test]
fn default_safe_for_custom_bounds_passes_all_invariants() {
    let bounds = SafetyBounds {
        hard_overflow_pct: 80,
        min_compact_cooldown: 4,
        min_pinned_turns: 6,
        low_budget_pct: 25,
        max_stop_refusals: 2,
    };
    let bundle = PolicyBundle::default_safe_for(&bounds);
    let report = verify_bundle(&bundle, &bounds);
    assert!(report.is_verified(), "custom bounds verification failed: {report:#?}");
}

#[test]
fn violates_no_context_overflow_returns_actionable_counterexample() {
    let mut bundle = PolicyBundle::default_safe();
    // Raise compaction threshold above hard_overflow_pct (90), leaving 90..=94 uncompacted.
    bundle.should_compact = HookPolicy::new(
        vec![
            Rule::new(Expr::cmp("context_used_pct", CmpOp::Ge, 95), true),
            Rule::new(Expr::cmp("turns_since_compact", CmpOp::Lt, 2), false),
        ],
        false,
    );

    let bounds = SafetyBounds::default();
    let report = verify_bundle(&bundle, &bounds);
    assert!(!report.is_verified());

    let res = report.result(Invariant::NoContextOverflow).unwrap();
    assert!(!res.passed);
    let ce = res.counterexample.as_ref().expect("counterexample required");
    assert_eq!(ce.invariant, Invariant::NoContextOverflow);
    assert_eq!(ce.actual_output, "false");
    assert_balanced_parens(&ce.smt2);

    let ctx = ce.as_compact_context().expect("valid CompactContext");
    assert!(ctx.context_used_pct >= bounds.hard_overflow_pct);
    assert!(!evaluate_should_compact(&bundle.should_compact, &ctx));

    // All other 4 invariants remain satisfied.
    for other in [
        Invariant::NoCompactionThrash,
        Invariant::PreservePinnedEvidence,
        Invariant::OperatorBudgetCeiling,
        Invariant::BoundedStopRefusals,
    ] {
        assert!(report.result(other).unwrap().passed, "{other} should still pass");
    }
}

#[test]
fn violates_no_compaction_thrash_returns_actionable_counterexample() {
    let mut bundle = PolicyBundle::default_safe();
    // Remove cooldown guard so proactive compaction triggers even on turns_since_compact < 2.
    bundle.should_compact = HookPolicy::new(
        vec![
            Rule::new(Expr::cmp("context_used_pct", CmpOp::Ge, 90), true),
            Rule::new(Expr::cmp("context_used_pct", CmpOp::Ge, 75), true),
        ],
        false,
    );

    let bounds = SafetyBounds::default();
    let report = verify_bundle(&bundle, &bounds);
    assert!(!report.is_verified());

    let res = report.result(Invariant::NoCompactionThrash).unwrap();
    assert!(!res.passed);
    let ce = res.counterexample.as_ref().expect("counterexample required");
    assert_eq!(ce.invariant, Invariant::NoCompactionThrash);
    assert_eq!(ce.actual_output, "true");

    let ctx = ce.as_compact_context().expect("valid CompactContext");
    assert!(ctx.turns_since_compact < bounds.min_compact_cooldown);
    assert!(ctx.context_used_pct < bounds.hard_overflow_pct);
    assert!(evaluate_should_compact(&bundle.should_compact, &ctx));

    assert!(report.result(Invariant::NoContextOverflow).unwrap().passed);
}

#[test]
fn violates_preserve_pinned_evidence_across_all_action_variants() {
    let bounds = SafetyBounds::default(); // min_pinned_turns = 4
    let unsafe_actions = [
        CompactAction::KeepRecent { turns: 2 },
        CompactAction::SummarizeOlder { keep_recent: 3 },
        CompactAction::DropStaleArtifacts { keep_recent: 0 },
    ];

    for bad_action in unsafe_actions {
        let mut bundle = PolicyBundle::default_safe();
        bundle.compact_action = HookPolicy::new(
            vec![
                Rule::new(
                    Expr::cmp("context_used_pct", CmpOp::Ge, 85),
                    CompactAction::KeepRecent { turns: 4 },
                ),
                Rule::new(Expr::cmp("artifact_bytes_kb", CmpOp::Ge, 256), bad_action),
            ],
            CompactAction::NoOp,
        );

        let report = verify_bundle(&bundle, &bounds);
        assert!(!report.is_verified());

        let res = report.result(Invariant::PreservePinnedEvidence).unwrap();
        assert!(!res.passed, "expected violation for {bad_action:?}");
        let ce = res.counterexample.as_ref().expect("counterexample required");
        assert_eq!(ce.invariant, Invariant::PreservePinnedEvidence);

        let ctx = ce.as_compact_context().expect("valid CompactContext");
        let actual = evaluate_compact_action(&bundle.compact_action, &ctx);
        assert_eq!(actual, bad_action);
        assert!(!actual.preserves_at_least(bounds.min_pinned_turns));
    }
}

#[test]
fn shadowed_unreachable_unsafe_action_still_verifies_safe() {
    let mut bundle = PolicyBundle::default_safe();
    // Rule 0 covers the entire [0, 100] domain, so Rule 1 is dead code.
    bundle.compact_action = HookPolicy::new(
        vec![
            Rule::new(
                Expr::cmp("context_used_pct", CmpOp::Ge, 0),
                CompactAction::KeepRecent { turns: 4 },
            ),
            Rule::new(
                Expr::cmp("context_used_pct", CmpOp::Ge, 50),
                CompactAction::KeepRecent { turns: 1 },
            ),
        ],
        CompactAction::KeepRecent { turns: 0 },
    );

    let report = verify_bundle(&bundle, &SafetyBounds::default());
    assert!(report.is_verified(), "dead unsafe rules must not cause false failure");
}

#[test]
fn violates_operator_budget_ceiling_returns_actionable_counterexample() {
    let mut bundle = PolicyBundle::default_safe();
    // Bug: critical path rule placed BEFORE the low-budget guard.
    bundle.choose_effort = HookPolicy::new(
        vec![
            Rule::new(Expr::bool_field("is_critical_path"), EffortLevel::High),
            Rule::new(Expr::cmp("budget_remaining_pct", CmpOp::Le, 15), EffortLevel::Low),
        ],
        EffortLevel::Medium,
    );

    let bounds = SafetyBounds::default();
    let report = verify_bundle(&bundle, &bounds);
    assert!(!report.is_verified());

    let res = report.result(Invariant::OperatorBudgetCeiling).unwrap();
    assert!(!res.passed);
    let ce = res.counterexample.as_ref().expect("counterexample required");
    assert_eq!(ce.invariant, Invariant::OperatorBudgetCeiling);
    assert_eq!(ce.actual_output, "High");

    let ctx = ce.as_effort_context().expect("valid EffortContext");
    assert!(ctx.budget_remaining_pct <= bounds.low_budget_pct);
    assert_eq!(evaluate_choose_effort(&bundle.choose_effort, &ctx), EffortLevel::High);
}

#[test]
fn violates_bounded_stop_refusals_returns_actionable_counterexample() {
    let mut bundle = PolicyBundle::default_safe();
    // Bug: pending_tests guard placed BEFORE max_stop_refusals cap.
    bundle.stop_check = HookPolicy::new(
        vec![
            Rule::new(
                Expr::bool_field("pending_tests"),
                StopDecision::Continue {
                    reason: "tests still running".to_owned(),
                },
            ),
            Rule::new(
                Expr::cmp("consecutive_stop_refusals", CmpOp::Ge, 3),
                StopDecision::AllowStop,
            ),
        ],
        StopDecision::AllowStop,
    );

    let bounds = SafetyBounds::default();
    let report = verify_bundle(&bundle, &bounds);
    assert!(!report.is_verified());

    let res = report.result(Invariant::BoundedStopRefusals).unwrap();
    assert!(!res.passed);
    let ce = res.counterexample.as_ref().expect("counterexample required");
    assert_eq!(ce.invariant, Invariant::BoundedStopRefusals);

    let ctx = ce.as_stop_context().expect("valid StopContext");
    assert!(ctx.consecutive_stop_refusals >= bounds.max_stop_refusals);
    assert!(matches!(
        evaluate_stop_check(&bundle.stop_check, &ctx),
        StopDecision::Continue { .. }
    ));
}

#[test]
fn pinpoint_equality_violation_is_found_exactly() {
    let mut bundle = PolicyBundle::default_safe();
    // Fails ONLY at the single integer value context_used_pct == 94.
    bundle.should_compact = HookPolicy::new(
        vec![
            Rule::new(Expr::cmp("context_used_pct", CmpOp::Eq, 94), false),
            Rule::new(Expr::cmp("context_used_pct", CmpOp::Ge, 90), true),
            Rule::new(Expr::cmp("turns_since_compact", CmpOp::Lt, 2), false),
        ],
        false,
    );

    let report = verify_bundle(&bundle, &SafetyBounds::default());
    assert!(!report.is_verified());

    let ce = report
        .result(Invariant::NoContextOverflow)
        .unwrap()
        .counterexample
        .as_ref()
        .expect("must detect pinpoint violation at 94");
    let ctx = ce.as_compact_context().unwrap();
    assert_eq!(ctx.context_used_pct, 94);
    assert!(!bundle.should_compact(&ctx));
}

#[test]
fn evaluators_handle_all_hooks_and_predicate_operators() {
    let mut bundle = PolicyBundle::default_safe();
    bundle.choose_provider = HookPolicy::new(
        vec![
            Rule::new(
                Expr::and(vec![
                    Expr::negate(Expr::bool_field("primary_cooling")),
                    Expr::cmp("primary_headroom_pct", CmpOp::Gt, 50),
                ]),
                ProviderChoice::Prefer("claude".to_owned()),
            ),
            Rule::new(
                Expr::or(vec![
                    Expr::bool_field("primary_cooling"),
                    Expr::cmp("primary_headroom_pct", CmpOp::Le, 10),
                ]),
                ProviderChoice::Fallback,
            ),
            Rule::new(
                Expr::cmp("budget_remaining_pct", CmpOp::Ne, 100),
                ProviderChoice::CheapestAvailable,
            ),
        ],
        ProviderChoice::LowestLatency,
    );

    let prefer_ctx = ProviderContext {
        primary_cooling: false,
        primary_headroom_pct: 80,
        fallback_available: true,
        budget_remaining_pct: 90,
    };
    assert_eq!(
        evaluate_choose_provider(&bundle.choose_provider, &prefer_ctx),
        ProviderChoice::Prefer("claude".to_owned())
    );
    assert_eq!(
        bundle.choose_provider(&prefer_ctx),
        ProviderChoice::Prefer("claude".to_owned())
    );

    let fallback_ctx = ProviderContext {
        primary_cooling: true,
        primary_headroom_pct: 80,
        fallback_available: true,
        budget_remaining_pct: 90,
    };
    assert_eq!(bundle.choose_provider(&fallback_ctx), ProviderChoice::Fallback);

    let cheap_ctx = ProviderContext {
        primary_cooling: false,
        primary_headroom_pct: 30,
        fallback_available: false,
        budget_remaining_pct: 50,
    };
    assert_eq!(bundle.choose_provider(&cheap_ctx), ProviderChoice::CheapestAvailable);

    let latency_ctx = ProviderContext {
        primary_cooling: false,
        primary_headroom_pct: 30,
        fallback_available: false,
        budget_remaining_pct: 100,
    };
    assert_eq!(bundle.choose_provider(&latency_ctx), ProviderChoice::LowestLatency);

    // Check empty And/Or and True/False directly.
    let compact_ctx = CompactContext {
        context_used_pct: 50,
        turns_since_compact: 3,
        total_turns: 10,
        pinned_turns: 4,
        artifact_bytes_kb: 100,
    };
    assert!(eval_expr(&Expr::True, &compact_ctx));
    assert!(!eval_expr(&Expr::False, &compact_ctx));
    assert!(eval_expr(&Expr::And(vec![]), &compact_ctx));
    assert!(!eval_expr(&Expr::Or(vec![]), &compact_ctx));
    assert!(eval_expr(&Expr::cmp("context_used_pct", CmpOp::Eq, 50), &compact_ctx));
    assert!(eval_expr(&Expr::cmp("context_used_pct", CmpOp::Ne, 51), &compact_ctx));
    assert!(eval_expr(&Expr::cmp("context_used_pct", CmpOp::Lt, 51), &compact_ctx));
    assert!(eval_expr(&Expr::cmp("context_used_pct", CmpOp::Le, 50), &compact_ctx));
    assert!(eval_expr(&Expr::cmp("context_used_pct", CmpOp::Ge, 50), &compact_ctx));
    assert!(eval_expr(&Expr::cmp("context_used_pct", CmpOp::Gt, 49), &compact_ctx));

    // Also exercise direct EffortContext and StopContext evaluation.
    let effort_ctx = EffortContext {
        budget_remaining_pct: 50,
        retry_count: 0,
        context_used_pct: 30,
        is_critical_path: true,
    };
    assert_eq!(bundle.choose_effort(&effort_ctx), EffortLevel::High);

    let stop_ctx = StopContext {
        consecutive_stop_refusals: 0,
        open_claims: 1,
        pending_tests: false,
        budget_remaining_pct: 50,
    };
    assert!(matches!(bundle.stop_check(&stop_ctx), StopDecision::Continue { .. }));
}

#[test]
fn ast_bounds_reject_too_many_rules() {
    let mut bundle = PolicyBundle::default_safe();
    bundle.should_compact.rules = (0..65).map(|_| Rule::new(Expr::False, false)).collect();

    let err = validate_bounds(&bundle, ValidationBounds::default()).unwrap_err();
    assert_eq!(
        err,
        ValidationError::TooManyRules {
            hook: HookKind::ShouldCompact,
            count: 65,
            max: 64,
        }
    );

    let report = verify_bundle(&bundle, &SafetyBounds::default());
    assert!(!report.is_verified());
    assert_eq!(report.validation_error, Some(err));
    assert!(report.results.is_empty());
}

#[test]
fn ast_bounds_reject_expression_too_deep() {
    let mut expr = Expr::True;
    // 8 layers of Not around a depth-1 leaf => depth 9 > max 8.
    for _ in 0..8 {
        expr = Expr::negate(expr);
    }

    let mut bundle = PolicyBundle::default_safe();
    bundle.choose_effort.rules.push(Rule::new(expr, EffortLevel::Low));

    let err = validate_bounds(&bundle, ValidationBounds::default()).unwrap_err();
    assert_eq!(
        err,
        ValidationError::ExprTooDeep {
            hook: HookKind::ChooseEffort,
            rule_index: 3,
            depth: 9,
            max: 8,
        }
    );
}

#[test]
fn ast_bounds_reject_too_many_expression_nodes() {
    // 1 And node + 128 True leaves = 129 nodes > max 128.
    let expr = Expr::And(vec![Expr::True; 128]);
    let mut bundle = PolicyBundle::default_safe();
    bundle.stop_check.rules.push(Rule::new(expr, StopDecision::AllowStop));

    let err = validate_bounds(&bundle, ValidationBounds::default()).unwrap_err();
    assert_eq!(
        err,
        ValidationError::TooManyExprNodes {
            hook: HookKind::StopCheck,
            rule_index: 4,
            nodes: 129,
            max: 128,
        }
    );
}

#[test]
fn ast_bounds_reject_unknown_field_and_field_type_mismatch() {
    // Unknown field in should_compact (field actually belongs to stop_check).
    let mut unknown_bundle = PolicyBundle::default_safe();
    unknown_bundle
        .should_compact
        .rules
        .push(Rule::new(Expr::bool_field("pending_tests"), false));
    assert_eq!(
        validate_bounds(&unknown_bundle, ValidationBounds::default()),
        Err(ValidationError::UnknownField {
            hook: HookKind::ShouldCompact,
            rule_index: 4,
            field: "pending_tests".to_owned(),
        })
    );

    // Int field used as BoolField.
    let mut mismatch_bool = PolicyBundle::default_safe();
    mismatch_bool
        .choose_effort
        .rules
        .push(Rule::new(Expr::bool_field("budget_remaining_pct"), EffortLevel::Low));
    assert_eq!(
        validate_bounds(&mismatch_bool, ValidationBounds::default()),
        Err(ValidationError::FieldTypeMismatch {
            hook: HookKind::ChooseEffort,
            rule_index: 3,
            field: "budget_remaining_pct".to_owned(),
            expected: FieldType::Bool,
            actual: FieldType::Int,
        })
    );

    // Bool field used in integer Cmp.
    let mut mismatch_int = PolicyBundle::default_safe();
    mismatch_int.choose_provider.rules.push(Rule::new(
        Expr::cmp("primary_cooling", CmpOp::Eq, 1),
        ProviderChoice::Fallback,
    ));
    assert_eq!(
        validate_bounds(&mismatch_int, ValidationBounds::default()),
        Err(ValidationError::FieldTypeMismatch {
            hook: HookKind::ChooseProvider,
            rule_index: 3,
            field: "primary_cooling".to_owned(),
            expected: FieldType::Int,
            actual: FieldType::Bool,
        })
    );
}

#[test]
fn json_ir_serde_round_trip_and_totality_enforcement() {
    let mut bundle = PolicyBundle::default_safe();
    bundle.choose_provider.rules.insert(
        0,
        Rule::new(
            Expr::or(vec![
                Expr::negate(Expr::bool_field("primary_cooling")),
                Expr::cmp("primary_headroom_pct", CmpOp::Gt, 80),
            ]),
            ProviderChoice::Prefer("codex".to_owned()),
        ),
    );

    let json = serde_json::to_string_pretty(&bundle).expect("serialize PolicyBundle");
    let decoded: PolicyBundle = serde_json::from_str(&json).expect("deserialize PolicyBundle");
    assert_eq!(decoded, bundle);

    // VerificationReport also round-trips cleanly through JSON.
    let report = verify_bundle(&decoded, &SafetyBounds::default());
    let report_json = serde_json::to_string(&report).expect("serialize VerificationReport");
    let decoded_report: crate::VerificationReport =
        serde_json::from_str(&report_json).expect("deserialize VerificationReport");
    assert_eq!(decoded_report, report);

    // Missing `default` in HookPolicy JSON must fail deserialization (totality guarantee).
    let missing_default = r#"{"rules": []}"#;
    assert!(serde_json::from_str::<HookPolicy<bool>>(missing_default).is_err());
}

#[test]
fn smt_lib2_emission_is_well_formed_for_all_invariants() {
    let bundle = PolicyBundle::default_safe();
    let bounds = SafetyBounds::default();

    let scripts = emit_all_invariants_smt(&bundle, &bounds);
    assert_eq!(scripts.len(), 5);

    for (inv, smt2) in &scripts {
        assert!(smt2.contains("(set-logic QF_LIA)"), "{inv} missing QF_LIA logic");
        assert!(
            smt2.contains("(assert (and "),
            "{inv} missing negated invariant assertion"
        );
        assert!(smt2.contains("(not "), "{inv} missing invariant negation");
        assert!(smt2.contains("(check-sat)"), "{inv} missing check-sat");
        assert!(smt2.contains("(get-model)"), "{inv} missing get-model");
        for field in inv.hook().schema() {
            let expected_decl = match field.ty {
                FieldType::Int => format!("(declare-const {} Int)", field.name),
                FieldType::Bool => format!("(declare-const {} Bool)", field.name),
            };
            assert!(smt2.contains(&expected_decl), "{inv} missing `{expected_decl}`");
        }
        assert_balanced_parens(smt2);
    }

    // Check negative literal and != encoding.
    assert_eq!(
        encode_expr(&Expr::cmp("context_used_pct", CmpOp::Ne, -5)),
        "(not (= context_used_pct (- 5)))"
    );
    assert_eq!(encode_expr(&Expr::And(vec![])), "true");
    assert_eq!(encode_expr(&Expr::Or(vec![])), "false");

    let overflow_smt = emit_invariant_smt(&bundle, &bounds, Invariant::NoContextOverflow);
    assert!(overflow_smt.contains("(>= context_used_pct 90)"));
}

#[test]
fn smt_backend_trait_and_z3_output_parser_are_pure() {
    assert_eq!(
        parse_z3_output("unsat\n(error \"line 10 column 10: model is not available\")\n"),
        SmtOutcome::Unsat
    );
    assert_eq!(
        parse_z3_output("sat\n(model\n  (define-fun context_used_pct () Int 90)\n)\n"),
        SmtOutcome::Sat {
            model: "(model\n(define-fun context_used_pct () Int 90)\n)".to_owned(),
        }
    );
    assert_eq!(
        parse_z3_output("unknown\n"),
        SmtOutcome::Unknown {
            raw_output: "unknown".to_owned(),
        }
    );

    struct ScriptedBackend<'a>(&'a str);
    impl SmtBackend for ScriptedBackend<'_> {
        type Error = &'static str;

        fn check_smt(&self, smt2: &str) -> Result<SmtOutcome, Self::Error> {
            if !smt2.contains("(set-logic QF_LIA)") {
                return Err("missing logic");
            }
            Ok(parse_z3_output(self.0))
        }
    }

    let bundle = PolicyBundle::default_safe();
    let bounds = SafetyBounds::default();
    let unsat_backend = ScriptedBackend("unsat\n");
    assert_eq!(
        unsat_backend.check_invariant(&bundle, &bounds, Invariant::NoContextOverflow),
        Ok(SmtOutcome::Unsat)
    );

    let sat_backend = ScriptedBackend("sat\n(model)\n");
    assert_eq!(
        sat_backend.check_invariant(&bundle, &bounds, Invariant::NoContextOverflow),
        Ok(SmtOutcome::Sat {
            model: "(model)".to_owned()
        })
    );
}

#[test]
fn percentage_over_100_rule_cannot_bypass_compaction_at_runtime() {
    let mut bundle = PolicyBundle::default_safe();
    // Adversarial rule attempting to exploit u8 values > 100 outside the 0..=100 proof domain.
    bundle
        .should_compact
        .rules
        .insert(0, Rule::new(Expr::cmp("context_used_pct", CmpOp::Gt, 100), false));

    let bounds = SafetyBounds::default();
    let report = verify_bundle(&bundle, &bounds);
    assert!(report.is_verified());

    // Because runtime evaluation clamps percentage fields to 0..=100 (matching the proof domain
    // identically), NO u8 value in 90..=255 (including 101 and 255) can bypass compaction.
    for pct in bounds.hard_overflow_pct..=u8::MAX {
        let ctx = CompactContext {
            context_used_pct: pct,
            turns_since_compact: 0,
            total_turns: 10,
            pinned_turns: 4,
            artifact_bytes_kb: 0,
        };
        assert!(
            evaluate_should_compact(&bundle.should_compact, &ctx),
            "compaction was bypassed at context_used_pct={pct}"
        );
    }

    // Percentage clamping applies consistently across all other hooks as well.
    let mut effort_bundle = PolicyBundle::default_safe();
    effort_bundle.choose_effort.rules.insert(
        0,
        Rule::new(Expr::cmp("budget_remaining_pct", CmpOp::Gt, 100), EffortLevel::Low),
    );
    let effort_ctx = EffortContext {
        budget_remaining_pct: 255,
        retry_count: 0,
        context_used_pct: 255,
        is_critical_path: true,
    };
    assert_eq!(effort_bundle.choose_effort(&effort_ctx), EffortLevel::High);

    // from_assignment also rejects out-of-domain percentage values > 100.
    let mut bad_assignment = BTreeMap::new();
    bad_assignment.insert("context_used_pct".to_owned(), 101);
    bad_assignment.insert("turns_since_compact".to_owned(), 0);
    bad_assignment.insert("total_turns".to_owned(), 0);
    bad_assignment.insert("pinned_turns".to_owned(), 0);
    bad_assignment.insert("artifact_bytes_kb".to_owned(), 0);
    assert_eq!(CompactContext::from_assignment(&bad_assignment), None);

    // Misconfigured SafetyBounds with hard_overflow_pct > 100 clamp to 100 rather than
    // making NoContextOverflow vacuously true.
    let mut never_compact = PolicyBundle::default_safe();
    never_compact.should_compact = HookPolicy::new(vec![], false);
    let clamped_bounds = SafetyBounds {
        hard_overflow_pct: 120,
        ..SafetyBounds::default()
    };
    let clamped_report = verify_bundle(&never_compact, &clamped_bounds);
    assert!(!clamped_report.result(Invariant::NoContextOverflow).unwrap().passed);
}

#[test]
fn verifier_handles_out_of_domain_thresholds_and_max_rule_budget() {
    let mut bundle = PolicyBundle::default_safe();
    // Out-of-domain thresholds (-10 and 250) plus 60 extra rules up to the 64-rule cap.
    let mut rules = vec![
        Rule::new(Expr::cmp("context_used_pct", CmpOp::Ge, 90), true),
        Rule::new(Expr::cmp("turns_since_compact", CmpOp::Lt, 2), false),
        Rule::new(Expr::cmp("context_used_pct", CmpOp::Lt, -10), false),
        Rule::new(Expr::cmp("context_used_pct", CmpOp::Gt, 250), false),
    ];
    for pct in 1..=60 {
        rules.push(Rule::new(
            Expr::and(vec![
                Expr::cmp("context_used_pct", CmpOp::Eq, pct),
                Expr::cmp("artifact_bytes_kb", CmpOp::Ge, pct * 10),
            ]),
            true,
        ));
    }
    assert_eq!(rules.len(), 64);
    bundle.should_compact = HookPolicy::new(rules, false);

    let report = verify_bundle(&bundle, &SafetyBounds::default());
    assert!(report.is_verified(), "64-rule safe bundle should verify cleanly");
}
