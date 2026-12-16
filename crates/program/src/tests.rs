use crate::ir::{Edge, LambdaRuntime, Node, NodeId, NodeKind, PortSpec, PortType, Program, ProgramBudget, Verdict};
use crate::machine::{Effect, Event, NodeStatus, ProgramMachine, ProgramState, ProgramStatus, content_cache_key};
use crate::validate::{PortDirection, ValidationError, validate_program, validate_splice};
use control_effect::machine::{Durability, Machine, Now};
use serde_json::{Value, json};

fn default_budget() -> ProgramBudget {
    ProgramBudget {
        max_turns: 10,
        max_ganglion_ticks: 100,
        max_parallel: 4,
        max_splices: 2,
    }
}

#[test]
fn validator_rejects_port_type_mismatch_and_cycles() {
    // 1. Port type mismatch: Signal -> Text
    let mismatch = Program {
        id: "mismatch".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "g",
                NodeKind::Ganglion {
                    watch_ref: "watch/hp".to_owned(),
                    threshold: Some("hp < 20".to_owned()),
                },
                vec![],
                vec![PortSpec::new("sig", PortType::Signal)],
            ),
            Node::new(
                "t",
                NodeKind::Turn {
                    role: "worker".to_owned(),
                    prompt: "react".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![PortSpec::new("in", PortType::Text)],
                vec![PortSpec::new("out", PortType::Text)],
            ),
        ],
        edges: vec![Edge::new("g", "sig", "t", "in")],
        budget: default_budget(),
    };

    let errs = validate_program(&mismatch).expect_err("type mismatch must fail validation");
    assert!(errs.iter().any(|err| matches!(
        err,
        ValidationError::PortTypeMismatch {
            from_ty: PortType::Signal,
            to_ty: PortType::Text,
            ..
        }
    )));
    assert!(ProgramMachine::new(mismatch).is_err());

    // 2. Cycle rejection: a -> b -> a
    let cyclic = Program {
        id: "cyclic".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "a",
                NodeKind::Turn {
                    role: "r1".to_owned(),
                    prompt: "step a".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![PortSpec::new("in", PortType::Text)],
                vec![PortSpec::new("out", PortType::Text)],
            ),
            Node::new(
                "b",
                NodeKind::Turn {
                    role: "r2".to_owned(),
                    prompt: "step b".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![PortSpec::new("in", PortType::Text)],
                vec![PortSpec::new("out", PortType::Text)],
            ),
        ],
        edges: vec![Edge::new("a", "out", "b", "in"), Edge::new("b", "out", "a", "in")],
        budget: default_budget(),
    };

    let errs = validate_program(&cyclic).expect_err("cycles must fail validation");
    assert!(errs.iter().any(|err| matches!(
        err,
        ValidationError::CycleDetected { nodes }
            if nodes == &vec![NodeId::from("a"), NodeId::from("b")]
    )));
}

#[test]
fn validator_enforces_budgets_unfold_bounds_and_splice_slot_ports() {
    let bad = Program {
        id: "bad-constraints".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "u",
                NodeKind::Unfold {
                    max_steps: 0,
                    body_node: NodeId::from("body"),
                },
                vec![],
                vec![PortSpec::new("out", PortType::Text)],
            ),
            Node::new(
                "body",
                NodeKind::Turn {
                    role: "worker".to_owned(),
                    prompt: "iterate".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![],
                vec![PortSpec::new("out", PortType::Text)],
            ),
            Node::new(
                "slot",
                NodeKind::SpliceSlot {
                    expected_in: vec![PortType::Json],
                    expected_out: vec![PortType::Artifact],
                },
                vec![PortSpec::new("in", PortType::Text)],
                vec![PortSpec::new("out", PortType::Artifact)],
            ),
        ],
        edges: vec![],
        budget: ProgramBudget {
            max_turns: 0,
            max_ganglion_ticks: 0,
            max_parallel: 0,
            max_splices: 0,
        },
    };

    let errs = validate_program(&bad).expect_err("invalid constraints must fail validation");
    assert!(
        errs.iter()
            .any(|e| matches!(e, ValidationError::InvalidBudget { field, .. } if field == "max_turns"))
    );
    assert!(
        errs.iter()
            .any(|e| matches!(e, ValidationError::InvalidBudget { field, .. } if field == "max_parallel"))
    );
    assert!(
        errs.iter()
            .any(|e| matches!(e, ValidationError::ZeroUnfoldMaxSteps { node } if node.as_str() == "u"))
    );
    assert!(errs.iter().any(|e| matches!(
        e,
        ValidationError::SpliceSlotPortMismatch {
            node,
            direction: PortDirection::Input,
            ..
        } if node.as_str() == "slot"
    )));
}

#[test]
fn dual_speed_ganglion_feeds_turn_without_polling() {
    let program = Program {
        id: "dual-speed".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "reflex",
                NodeKind::Ganglion {
                    watch_ref: "service/minecraft/health".to_owned(),
                    threshold: Some("hp < 6".to_owned()),
                },
                vec![],
                vec![PortSpec::new("alert", PortType::Signal)],
            ),
            Node::new(
                "strategist",
                NodeKind::Turn {
                    role: "lead".to_owned(),
                    prompt: "Respond to health threshold alert".to_owned(),
                    model_hint: Some("claude".to_owned()),
                    cache_key: None,
                },
                vec![PortSpec::new("signal", PortType::Signal)],
                vec![PortSpec::new("decision", PortType::Text)],
            ),
        ],
        edges: vec![Edge::new("reflex", "alert", "strategist", "signal")],
        budget: default_budget(),
    };

    let mut machine = ProgramMachine::new(program).expect("valid dual-speed program");

    // Start: activates Ganglion only, ZERO Turn dispatches (no polling).
    let started = machine.step(Event::Start, Now(1_000));
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].durability, Durability::Intent);
    assert_eq!(started[0].stamp.resource, "dual-speed");
    assert_eq!(started[0].stamp.generation, 1);
    assert_eq!(started[0].stamp.revision, 1);
    assert_eq!(
        started[0].effect,
        Effect::StartGanglion {
            node: NodeId::from("reflex"),
            watch_ref: "service/minecraft/health".to_owned(),
        }
    );
    assert_eq!(machine.state().turns_dispatched, 0);

    // Ganglion fires threshold signal -> immediately dispatches deliberative Turn.
    let signaled = machine.step_effects(
        Event::GanglionSignal {
            node: NodeId::from("reflex"),
            payload: json!({"hp": 4, "hostile": "creeper"}),
        },
        Now(1_050),
    );
    assert_eq!(
        signaled,
        vec![Effect::DispatchTurn {
            node: NodeId::from("strategist"),
            dispatch_id: 1,
            role: "lead".to_owned(),
            prompt: "Respond to health threshold alert".to_owned(),
            model_hint: Some("claude".to_owned()),
            input: json!({"hp": 4, "hostile": "creeper"}),
        }]
    );
    assert_eq!(machine.state().ganglion_ticks, 1);
    assert_eq!(machine.state().turns_dispatched, 1);

    // Turn completes with Verdict::Done -> emits output, stops ganglion, completes program.
    let done = machine.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("strategist"),
            dispatch_id: 1,
            output: json!("retreat and eat"),
            verdict: Verdict::Done,
        },
        Now(2_500),
    );
    assert_eq!(done.len(), 3);
    assert_eq!(
        done[0],
        Effect::EmitOutput {
            node: NodeId::from("strategist"),
            value: json!("retreat and eat"),
        }
    );
    assert_eq!(
        done[1],
        Effect::StopGanglion {
            node: NodeId::from("reflex"),
        }
    );
    assert!(matches!(
        &done[2],
        Effect::ProgramCompleted { outputs } if outputs.get(&NodeId::from("strategist")) == Some(&json!("retreat and eat"))
    ));
    assert_eq!(machine.state().status, ProgramStatus::Completed);
}

#[test]
fn dup_content_addressed_memoization_skips_redundant_dispatch_turn() {
    let program = Program {
        id: "memo-sharing".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "watcher",
                NodeKind::Ganglion {
                    watch_ref: "watch/diff".to_owned(),
                    threshold: None,
                },
                vec![],
                vec![PortSpec::new("sig", PortType::Json)],
            ),
            Node::new(
                "memo",
                NodeKind::Dup {
                    cache_key: "review-diff".to_owned(),
                },
                vec![PortSpec::new("in", PortType::Json)],
                vec![PortSpec::new("out", PortType::Json)],
            ),
            Node::new(
                "reviewer",
                NodeKind::Turn {
                    role: "reviewer".to_owned(),
                    prompt: "Analyze diff".to_owned(),
                    model_hint: Some("codex".to_owned()),
                    cache_key: Some("review-diff".to_owned()),
                },
                vec![PortSpec::new("in", PortType::Json)],
                vec![PortSpec::new("out", PortType::Text)],
            ),
        ],
        edges: vec![
            Edge::new("watcher", "sig", "memo", "in"),
            Edge::new("memo", "out", "reviewer", "in"),
        ],
        budget: default_budget(),
    };

    let mut machine = ProgramMachine::new(program).expect("valid memo program");
    let _ = machine.step_effects(Event::Start, Now(100));

    // First signal: cache miss -> dispatches Turn once.
    let first = machine.step_effects(
        Event::GanglionSignal {
            node: NodeId::from("watcher"),
            payload: json!({"file": "lib.rs", "hash": "abc123"}),
        },
        Now(200),
    );
    assert!(matches!(first.as_slice(), [Effect::DispatchTurn { node, .. }] if node.as_str() == "reviewer"));
    assert_eq!(machine.state().turns_dispatched, 1);
    assert_eq!(machine.state().cache_hits, 0);

    // Complete with Verdict::Continue so the ganglion remains watching.
    let completed = machine.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("reviewer"),
            dispatch_id: 1,
            output: json!("LGTM: clean patch"),
            verdict: Verdict::Continue,
        },
        Now(300),
    );
    assert_eq!(
        completed,
        vec![Effect::EmitOutput {
            node: NodeId::from("reviewer"),
            value: json!("LGTM: clean patch"),
        }]
    );
    assert_eq!(machine.state().status, ProgramStatus::Running);

    // Second signal with semantically identical JSON (reordered keys):
    // Dup hits content-addressed memo table -> ZERO DispatchTurn emitted!
    let second = machine.step_effects(
        Event::GanglionSignal {
            node: NodeId::from("watcher"),
            payload: json!({"hash": "abc123", "file": "lib.rs"}),
        },
        Now(400),
    );
    assert!(
        !second
            .iter()
            .any(|effect| matches!(effect, Effect::DispatchTurn { .. })),
        "cached Dup hit must emit zero DispatchTurn effects, got {second:?}"
    );
    assert_eq!(
        second,
        vec![Effect::EmitOutput {
            node: NodeId::from("reviewer"),
            value: json!("LGTM: clean patch"),
        }]
    );
    assert_eq!(machine.state().turns_dispatched, 1);
    assert_eq!(machine.state().cache_hits, 1);

    // Third signal with different payload: cache miss -> dispatches Turn #2.
    let third = machine.step_effects(
        Event::GanglionSignal {
            node: NodeId::from("watcher"),
            payload: json!({"file": "lib.rs", "hash": "def456"}),
        },
        Now(500),
    );
    assert!(matches!(third.as_slice(), [Effect::DispatchTurn { node, .. }] if node.as_str() == "reviewer"));
    assert_eq!(machine.state().turns_dispatched, 2);
}

#[test]
fn erase_and_cancel_cascade_cancellation_cleanly() {
    // 1. Explicit Event::Cancel cascades from active Ganglion -> active Turn -> pending Turn.
    let program = Program {
        id: "cancel-cascade".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "g",
                NodeKind::Ganglion {
                    watch_ref: "watch/events".to_owned(),
                    threshold: None,
                },
                vec![],
                vec![PortSpec::new("sig", PortType::Signal)],
            ),
            Node::new(
                "t1",
                NodeKind::Turn {
                    role: "worker".to_owned(),
                    prompt: "stage 1".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![PortSpec::new("in", PortType::Signal)],
                vec![PortSpec::new("out", PortType::Text)],
            ),
            Node::new(
                "t2",
                NodeKind::Turn {
                    role: "reviewer".to_owned(),
                    prompt: "stage 2".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![PortSpec::new("in", PortType::Text)],
                vec![PortSpec::new("out", PortType::Text)],
            ),
        ],
        edges: vec![Edge::new("g", "sig", "t1", "in"), Edge::new("t1", "out", "t2", "in")],
        budget: default_budget(),
    };

    let mut machine = ProgramMachine::new(program).expect("valid program");
    let _ = machine.step_effects(Event::Start, Now(10));
    let _ = machine.step_effects(
        Event::GanglionSignal {
            node: NodeId::from("g"),
            payload: json!("ping"),
        },
        Now(20),
    );
    assert_eq!(machine.state().node_status[&NodeId::from("g")], NodeStatus::Active);
    assert_eq!(machine.state().node_status[&NodeId::from("t1")], NodeStatus::Active);

    let cancelled = machine.step_effects(
        Event::Cancel {
            node: NodeId::from("g"),
        },
        Now(30),
    );
    assert_eq!(
        cancelled,
        vec![
            Effect::StopGanglion {
                node: NodeId::from("g")
            },
            Effect::CancelTurn {
                node: NodeId::from("t1"),
            },
        ]
    );
    assert_eq!(machine.state().node_status[&NodeId::from("g")], NodeStatus::Cancelled);
    assert_eq!(machine.state().node_status[&NodeId::from("t1")], NodeStatus::Cancelled);
    assert_eq!(machine.state().node_status[&NodeId::from("t2")], NodeStatus::Cancelled);
    assert_eq!(machine.state().status, ProgramStatus::Cancelled);

    // Late completion after cancellation is ignored.
    let stale = machine.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("t1"),
            dispatch_id: 1,
            output: json!("stale"),
            verdict: Verdict::Done,
        },
        Now(40),
    );
    assert!(stale.is_empty());

    // 2. Erase node triggered mid-graph cascades StopGanglion to downstream watcher.
    let erase_program = Program {
        id: "erase-sink".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "trigger",
                NodeKind::Turn {
                    role: "judge".to_owned(),
                    prompt: "check".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![],
                vec![PortSpec::new("out", PortType::Signal)],
            ),
            Node::new(
                "erase",
                NodeKind::Erase,
                vec![PortSpec::new("in", PortType::Signal)],
                vec![PortSpec::new("cancel", PortType::Signal)],
            ),
            Node::new(
                "bg_watch",
                NodeKind::Ganglion {
                    watch_ref: "watch/bg".to_owned(),
                    threshold: None,
                },
                vec![PortSpec::new("stop", PortType::Signal)],
                vec![],
            ),
        ],
        edges: vec![
            Edge::new("trigger", "out", "erase", "in"),
            Edge::new("erase", "cancel", "bg_watch", "stop"),
        ],
        budget: default_budget(),
    };
    let mut erase_machine = ProgramMachine::new(erase_program).expect("valid erase graph");
    let _ = erase_machine.step_effects(Event::Start, Now(10));
    // Simulate bg_watch being active when trigger routes into Erase.
    let mut restored_state = erase_machine.state().clone();
    restored_state
        .node_status
        .insert(NodeId::from("bg_watch"), NodeStatus::Active);
    let mut erase_machine = ProgramMachine::from_parts(erase_machine.program().clone(), restored_state).unwrap();

    let after_erase = erase_machine.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("trigger"),
            dispatch_id: 1,
            output: json!("abort"),
            verdict: Verdict::Reject,
        },
        Now(20),
    );
    assert!(after_erase.contains(&Effect::StopGanglion {
        node: NodeId::from("bg_watch"),
    }));
    assert_eq!(
        erase_machine.state().node_status[&NodeId::from("erase")],
        NodeStatus::Cancelled
    );
    assert_eq!(
        erase_machine.state().node_status[&NodeId::from("bg_watch")],
        NodeStatus::Cancelled
    );
}

#[test]
fn bounded_unfold_stops_on_verdict_done_and_at_max_steps() {
    let make_unfold = |max_steps: u32| Program {
        id: format!("unfold-{max_steps}"),
        version: 1,
        nodes: vec![
            Node::new(
                "loop",
                NodeKind::Unfold {
                    max_steps,
                    body_node: NodeId::from("refine"),
                },
                vec![],
                vec![PortSpec::new("result", PortType::Text)],
            ),
            Node::new(
                "refine",
                NodeKind::Turn {
                    role: "builder".to_owned(),
                    prompt: "Improve draft until ready".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![PortSpec::new("draft", PortType::Text)],
                vec![PortSpec::new("draft", PortType::Text)],
            ),
        ],
        edges: vec![],
        budget: default_budget(),
    };

    // Case A: stops early when body returns Verdict::Done on step 2 of 5.
    let mut early = ProgramMachine::new(make_unfold(5)).expect("valid unfold");
    let e1 = early.step_effects(Event::Start, Now(100));
    assert!(matches!(
        e1.as_slice(),
        [Effect::DispatchTurn { node, dispatch_id: 1, .. }] if node.as_str() == "refine"
    ));

    let e2 = early.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("refine"),
            dispatch_id: 1,
            output: json!("draft-1"),
            verdict: Verdict::Continue,
        },
        Now(200),
    );
    assert_eq!(
        e2,
        vec![Effect::DispatchTurn {
            node: NodeId::from("refine"),
            dispatch_id: 2,
            role: "builder".to_owned(),
            prompt: "Improve draft until ready".to_owned(),
            model_hint: None,
            input: json!("draft-1"),
        }]
    );
    assert_eq!(early.state().unfolds[&NodeId::from("loop")].steps, 2);

    let e3 = early.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("refine"),
            dispatch_id: 2,
            output: json!("draft-final"),
            verdict: Verdict::Done,
        },
        Now(300),
    );
    assert_eq!(e3.len(), 2);
    assert_eq!(
        e3[0],
        Effect::EmitOutput {
            node: NodeId::from("loop"),
            value: json!("draft-final"),
        }
    );
    assert!(matches!(e3[1], Effect::ProgramCompleted { .. }));
    assert_eq!(early.state().turns_dispatched, 2);
    assert_eq!(early.state().status, ProgramStatus::Completed);

    // Case B: stops cleanly at max_steps = 3 even when every turn returns Verdict::Continue.
    let mut bounded = ProgramMachine::new(make_unfold(3)).expect("valid bounded unfold");
    let _ = bounded.step_effects(Event::Start, Now(100));

    let s1 = bounded.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("refine"),
            dispatch_id: 1,
            output: json!("v1"),
            verdict: Verdict::Continue,
        },
        Now(200),
    );
    assert!(matches!(s1.as_slice(), [Effect::DispatchTurn { dispatch_id: 2, .. }]));

    let s2 = bounded.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("refine"),
            dispatch_id: 2,
            output: json!("v2"),
            verdict: Verdict::Continue,
        },
        Now(300),
    );
    assert!(matches!(s2.as_slice(), [Effect::DispatchTurn { dispatch_id: 3, .. }]));

    // Step 3 reaches max_steps == 3 -> halts with ZERO 4th DispatchTurn!
    let s3 = bounded.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("refine"),
            dispatch_id: 3,
            output: json!("v3-capped"),
            verdict: Verdict::Continue,
        },
        Now(400),
    );
    assert!(
        !s3.iter().any(|effect| matches!(effect, Effect::DispatchTurn { .. })),
        "unfold must not exceed max_steps, got {s3:?}"
    );
    assert_eq!(
        s3[0],
        Effect::EmitOutput {
            node: NodeId::from("loop"),
            value: json!("v3-capped"),
        }
    );
    assert!(matches!(s3[1], Effect::ProgramCompleted { .. }));
    assert_eq!(bounded.state().turns_dispatched, 3);
    assert_eq!(bounded.state().status, ProgramStatus::Completed);
}

#[test]
fn live_splice_accepts_valid_subprogram_and_rejects_type_or_budget_violations_without_mutation() {
    let parent = Program {
        id: "parent-plan".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "planner",
                NodeKind::Turn {
                    role: "lead".to_owned(),
                    prompt: "Produce plan".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![],
                vec![PortSpec::new("plan", PortType::Json)],
            ),
            Node::new(
                "expand_here",
                NodeKind::SpliceSlot {
                    expected_in: vec![PortType::Json],
                    expected_out: vec![PortType::Text],
                },
                vec![PortSpec::new("in", PortType::Json)],
                vec![PortSpec::new("out", PortType::Text)],
            ),
            Node::new(
                "summarizer",
                NodeKind::Turn {
                    role: "lead".to_owned(),
                    prompt: "Summarize outcome".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![PortSpec::new("report", PortType::Text)],
                vec![PortSpec::new("final", PortType::Text)],
            ),
        ],
        edges: vec![
            Edge::new("planner", "plan", "expand_here", "in"),
            Edge::new("expand_here", "out", "summarizer", "report"),
        ],
        budget: ProgramBudget {
            max_turns: 6,
            max_ganglion_ticks: 20,
            max_parallel: 2,
            max_splices: 1,
        },
    };

    let mut machine = ProgramMachine::new(parent).expect("valid parent program");
    let _ = machine.step_effects(Event::Start, Now(100));
    let after_plan = machine.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("planner"),
            dispatch_id: 1,
            output: json!({"steps": ["build", "verify"]}),
            verdict: Verdict::Done,
        },
        Now(200),
    );
    // Input is buffered at `expand_here`; program remains running waiting for splice.
    assert!(after_plan.is_empty());
    assert_eq!(machine.state().status, ProgramStatus::Running);

    let snapshot_program = machine.program().clone();
    let snapshot_state = machine.state().clone();

    // 1. Reject mismatched boundary port type (`Signal` instead of `Json`) with zero state mutation.
    let bad_type_sub = Program {
        id: "bad-type-sub".to_owned(),
        version: 1,
        nodes: vec![Node::new(
            "sub_bad",
            NodeKind::Turn {
                role: "worker".to_owned(),
                prompt: "wrong type".to_owned(),
                model_hint: None,
                cache_key: None,
            },
            vec![PortSpec::new("in", PortType::Signal)],
            vec![PortSpec::new("out", PortType::Text)],
        )],
        edges: vec![],
        budget: ProgramBudget {
            max_turns: 2,
            max_ganglion_ticks: 0,
            max_parallel: 1,
            max_splices: 0,
        },
    };
    let type_errs = validate_splice(machine.program(), &NodeId::from("expand_here"), &bad_type_sub)
        .expect_err("type mismatch splice must fail");
    assert!(type_errs.iter().any(|e| matches!(
        e,
        ValidationError::SpliceBoundaryMismatch {
            direction: PortDirection::Input,
            ..
        }
    )));
    let rejected_effects = machine.step_effects(
        Event::SpliceRequested {
            slot: NodeId::from("expand_here"),
            subprogram: bad_type_sub,
        },
        Now(250),
    );
    assert!(rejected_effects.is_empty());
    assert_eq!(machine.program(), &snapshot_program);
    assert_eq!(machine.state(), &snapshot_state);

    // 2. Reject over-budget sub-program (1 turn already spent + 6 requested > 6 parent max_turns) with zero mutation.
    let over_budget_sub = Program {
        id: "over-budget-sub".to_owned(),
        version: 1,
        nodes: vec![Node::new(
            "sub_heavy",
            NodeKind::Turn {
                role: "worker".to_owned(),
                prompt: "too expensive".to_owned(),
                model_hint: None,
                cache_key: None,
            },
            vec![PortSpec::new("in", PortType::Json)],
            vec![PortSpec::new("out", PortType::Text)],
        )],
        edges: vec![],
        budget: ProgramBudget {
            max_turns: 6,
            max_ganglion_ticks: 0,
            max_parallel: 1,
            max_splices: 0,
        },
    };
    let budget_errs = machine
        .validate_live_splice(&NodeId::from("expand_here"), &over_budget_sub)
        .expect_err("remaining budget overflow must fail");
    assert!(
        budget_errs
            .iter()
            .any(|e| matches!(e, ValidationError::SpliceBudgetExceeded { field, .. } if field == "max_turns"))
    );
    let rejected_budget = machine.step_effects(
        Event::SpliceRequested {
            slot: NodeId::from("expand_here"),
            subprogram: over_budget_sub,
        },
        Now(260),
    );
    assert!(rejected_budget.is_empty());
    assert_eq!(machine.program(), &snapshot_program);
    assert_eq!(machine.state(), &snapshot_state);

    // 3. Accept valid 2-node sub-program (`build -> verify`) matching `[Json] -> [Text]` within budget.
    let valid_sub = Program {
        id: "sub-build-verify".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "sub_build",
                NodeKind::Turn {
                    role: "builder".to_owned(),
                    prompt: "Build from plan".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![PortSpec::new("plan_in", PortType::Json)],
                vec![PortSpec::new("artifact", PortType::Artifact)],
            ),
            Node::new(
                "sub_verify",
                NodeKind::Turn {
                    role: "tester".to_owned(),
                    prompt: "Verify artifact".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![PortSpec::new("artifact", PortType::Artifact)],
                vec![PortSpec::new("summary", PortType::Text)],
            ),
        ],
        edges: vec![Edge::new("sub_build", "artifact", "sub_verify", "artifact")],
        budget: ProgramBudget {
            max_turns: 3,
            max_ganglion_ticks: 0,
            max_parallel: 2,
            max_splices: 0,
        },
    };

    let spliced = machine.step(
        Event::SpliceRequested {
            slot: NodeId::from("expand_here"),
            subprogram: valid_sub,
        },
        Now(300),
    );
    assert_eq!(machine.state().generation, 2);
    assert_eq!(machine.state().splices_performed, 1);
    assert_eq!(spliced.len(), 1);
    assert_eq!(spliced[0].stamp.generation, 2);
    assert_eq!(
        spliced[0].effect,
        Effect::DispatchTurn {
            node: NodeId::from("sub_build"),
            dispatch_id: 2,
            role: "builder".to_owned(),
            prompt: "Build from plan".to_owned(),
            model_hint: None,
            input: json!({"steps": ["build", "verify"]}),
        }
    );

    // Drive spliced chain to completion into parent's downstream `summarizer`.
    let file = crate::ir::FileRef {
        artifact: "build-1".into(),
        path: "bin/output".into(),
    };
    let step_verify = machine.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("sub_build"),
            dispatch_id: 2,
            output: json!(file),
            verdict: Verdict::Done,
        },
        Now(400),
    );
    assert!(matches!(
        step_verify.as_slice(),
        [Effect::DispatchTurn { node, dispatch_id: 3, input, .. }]
            if node.as_str() == "sub_verify" && input == &json!({"artifact":"build-1","path":"bin/output"})
    ));

    let step_summary = machine.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("sub_verify"),
            dispatch_id: 3,
            output: json!("all 12 checks passed"),
            verdict: Verdict::Done,
        },
        Now(500),
    );
    assert_eq!(
        step_summary,
        vec![Effect::DispatchTurn {
            node: NodeId::from("summarizer"),
            dispatch_id: 4,
            role: "lead".to_owned(),
            prompt: "Summarize outcome".to_owned(),
            model_hint: None,
            input: json!("all 12 checks passed"),
        }]
    );

    let finished = machine.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("summarizer"),
            dispatch_id: 4,
            output: json!("shipped"),
            verdict: Verdict::Done,
        },
        Now(600),
    );
    assert_eq!(finished.len(), 2);
    assert_eq!(
        finished[0],
        Effect::EmitOutput {
            node: NodeId::from("summarizer"),
            value: json!("shipped"),
        }
    );
    assert!(matches!(finished[1], Effect::ProgramCompleted { .. }));
    assert_eq!(machine.state().status, ProgramStatus::Completed);
}

#[test]
fn parallel_join_respects_max_parallel_cap() {
    let program = Program {
        id: "swarm-fanout".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "fanout",
                NodeKind::Parallel {
                    branches: vec![NodeId::from("b1"), NodeId::from("b2"), NodeId::from("b3")],
                },
                vec![],
                vec![PortSpec::new("out", PortType::Unit)],
            ),
            Node::new(
                "b1",
                NodeKind::Turn {
                    role: "worker".to_owned(),
                    prompt: "task 1".to_owned(),
                    model_hint: Some("claude".to_owned()),
                    cache_key: None,
                },
                vec![PortSpec::new("in", PortType::Unit)],
                vec![PortSpec::new("out", PortType::Text)],
            ),
            Node::new(
                "b2",
                NodeKind::Turn {
                    role: "worker".to_owned(),
                    prompt: "task 2".to_owned(),
                    model_hint: Some("codex".to_owned()),
                    cache_key: None,
                },
                vec![PortSpec::new("in", PortType::Unit)],
                vec![PortSpec::new("out", PortType::Text)],
            ),
            Node::new(
                "b3",
                NodeKind::Turn {
                    role: "worker".to_owned(),
                    prompt: "task 3".to_owned(),
                    model_hint: Some("grok".to_owned()),
                    cache_key: None,
                },
                vec![PortSpec::new("in", PortType::Unit)],
                vec![PortSpec::new("out", PortType::Text)],
            ),
            Node::new(
                "join",
                NodeKind::Join { expected: 3 },
                vec![PortSpec::new("in", PortType::Text)],
                vec![PortSpec::new(
                    "all",
                    PortType::Product(vec![PortType::Text, PortType::Text, PortType::Text]),
                )],
            ),
        ],
        edges: vec![
            Edge::new("fanout", "out", "b1", "in"),
            Edge::new("fanout", "out", "b2", "in"),
            Edge::new("fanout", "out", "b3", "in"),
            Edge::new("b1", "out", "join", "in"),
            Edge::new("b2", "out", "join", "in"),
            Edge::new("b3", "out", "join", "in"),
        ],
        budget: ProgramBudget {
            max_turns: 5,
            max_ganglion_ticks: 0,
            max_parallel: 2,
            max_splices: 0,
        },
    };

    let mut machine = ProgramMachine::new(program).expect("valid parallel-join program");
    let start_effects = machine.step_effects(Event::Start, Now(10));
    // Only 2 of 3 branches dispatch concurrently due to `max_parallel = 2`.
    assert_eq!(start_effects.len(), 2);
    assert_eq!(machine.state().node_status[&NodeId::from("b3")], NodeStatus::Queued);

    // Completing b1 frees a parallel slot -> b3 immediately dispatches!
    let after_b1 = machine.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("b1"),
            dispatch_id: 1,
            output: json!("r1"),
            verdict: Verdict::Done,
        },
        Now(20),
    );
    assert!(matches!(
        after_b1.as_slice(),
        [Effect::DispatchTurn { node, dispatch_id: 3, .. }] if node.as_str() == "b3"
    ));

    let after_b2 = machine.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("b2"),
            dispatch_id: 2,
            output: json!("r2"),
            verdict: Verdict::Done,
        },
        Now(30),
    );
    assert!(after_b2.is_empty());

    let after_b3 = machine.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("b3"),
            dispatch_id: 3,
            output: json!("r3"),
            verdict: Verdict::Done,
        },
        Now(40),
    );
    assert_eq!(after_b3.len(), 2);
    assert_eq!(
        after_b3[0],
        Effect::EmitOutput {
            node: NodeId::from("join"),
            value: json!(["r1", "r2", "r3"]),
        }
    );
    assert!(matches!(after_b3[1], Effect::ProgramCompleted { .. }));
}

#[test]
fn program_and_program_state_json_round_trip() {
    let program = Program {
        id: "round-trip-ir".to_owned(),
        version: 3,
        nodes: vec![
            Node::new(
                "g",
                NodeKind::Ganglion {
                    watch_ref: "watch/cpu".to_owned(),
                    threshold: Some("> 90%".to_owned()),
                },
                vec![],
                vec![PortSpec::new("metric", PortType::Metric)],
            ),
            Node::new(
                "dup",
                NodeKind::Dup {
                    cache_key: "cpu-spike".to_owned(),
                },
                vec![PortSpec::new("in", PortType::Metric)],
                vec![PortSpec::new("out", PortType::Metric)],
            ),
            Node::new(
                "branch",
                NodeKind::Branch { on_verdict: true },
                vec![PortSpec::new("in", PortType::Metric)],
                vec![
                    PortSpec::new("done", PortType::Metric),
                    PortSpec::new("else", PortType::Metric),
                ],
            ),
            Node::new(
                "erase",
                NodeKind::Erase,
                vec![PortSpec::new("drop", PortType::Metric)],
                vec![],
            ),
            Node::new(
                "unfold",
                NodeKind::Unfold {
                    max_steps: 4,
                    body_node: NodeId::from("step"),
                },
                vec![PortSpec::new("seed", PortType::Metric)],
                vec![PortSpec::new(
                    "pair",
                    PortType::Product(vec![PortType::Text, PortType::Verdict]),
                )],
            ),
            Node::new(
                "step",
                NodeKind::Turn {
                    role: "ops".to_owned(),
                    prompt: "Mitigate spike".to_owned(),
                    model_hint: Some("local".to_owned()),
                    cache_key: Some("mitigate".to_owned()),
                },
                vec![PortSpec::new("in", PortType::Metric)],
                vec![PortSpec::new(
                    "out",
                    PortType::Product(vec![PortType::Text, PortType::Verdict]),
                )],
            ),
            Node::new(
                "slot",
                NodeKind::SpliceSlot {
                    expected_in: vec![PortType::Product(vec![PortType::Text, PortType::Verdict])],
                    expected_out: vec![PortType::Artifact],
                },
                vec![PortSpec::new(
                    "in",
                    PortType::Product(vec![PortType::Text, PortType::Verdict]),
                )],
                vec![PortSpec::new("out", PortType::Artifact)],
            ),
        ],
        edges: vec![
            Edge::new("g", "metric", "dup", "in"),
            Edge::new("dup", "out", "branch", "in"),
            Edge::new("branch", "done", "unfold", "seed"),
            Edge::new("branch", "else", "erase", "drop"),
            Edge::new("unfold", "pair", "slot", "in"),
        ],
        budget: default_budget(),
    };

    // Round-trip `Program`
    let program_json = serde_json::to_string_pretty(&program).expect("serialize program");
    let decoded_program: Program = serde_json::from_str(&program_json).expect("deserialize program");
    assert_eq!(decoded_program, program);

    // Advance machine mid-flight and round-trip `ProgramState` + `ProgramMachine`.
    let mut machine = ProgramMachine::new(decoded_program).expect("valid program");
    machine.seed_cache("extra", &json!({"k": 1}), json!("v"), Verdict::Done);
    let _ = machine.step_effects(Event::Start, Now(1_000));
    let _ = machine.step_effects(
        Event::GanglionSignal {
            node: NodeId::from("g"),
            payload: json!({"cpu": 95}),
        },
        Now(1_200),
    );

    let state_json = serde_json::to_string(machine.state()).expect("serialize state");
    let decoded_state: ProgramState = serde_json::from_str(&state_json).expect("deserialize state");
    assert_eq!(&decoded_state, machine.state());

    let machine_json = serde_json::to_string(&machine).expect("serialize machine");
    let decoded_machine: ProgramMachine = serde_json::from_str(&machine_json).expect("deserialize machine");
    assert_eq!(decoded_machine, machine);
}

#[test]
fn turn_failed_and_ganglion_budget_overflow_fail_program_cleanly() {
    // 1. TurnFailed cancels active ganglion and emits ProgramFailed.
    let program = Program {
        id: "fail-propagation".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "g",
                NodeKind::Ganglion {
                    watch_ref: "watch/alerts".to_owned(),
                    threshold: None,
                },
                vec![],
                vec![PortSpec::new("sig", PortType::Signal)],
            ),
            Node::new(
                "t",
                NodeKind::Turn {
                    role: "worker".to_owned(),
                    prompt: "handle".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![PortSpec::new("in", PortType::Signal)],
                vec![PortSpec::new("out", PortType::Text)],
            ),
        ],
        edges: vec![Edge::new("g", "sig", "t", "in")],
        budget: ProgramBudget {
            max_turns: 4,
            max_ganglion_ticks: 1,
            max_parallel: 2,
            max_splices: 0,
        },
    };

    let mut m1 = ProgramMachine::new(program.clone()).expect("valid program");
    let _ = m1.step_effects(Event::Start, Now(10));
    let _ = m1.step_effects(
        Event::GanglionSignal {
            node: NodeId::from("g"),
            payload: json!("tick-1"),
        },
        Now(20),
    );
    let failed = m1.step_effects(
        Event::TurnFailed {
            node: NodeId::from("t"),
            dispatch_id: 1,
            error: "provider timeout".to_owned(),
        },
        Now(30),
    );
    assert_eq!(
        failed,
        vec![
            Effect::StopGanglion {
                node: NodeId::from("g")
            },
            Effect::ProgramFailed {
                reason: "turn `t` failed: provider timeout".to_owned(),
            },
        ]
    );
    assert_eq!(m1.state().status, ProgramStatus::Failed);

    // 2. Exceeding max_ganglion_ticks cancels active work and fails the program.
    let mut m2 = ProgramMachine::new(program).expect("valid program");
    let _ = m2.step_effects(Event::Start, Now(10));
    let _ = m2.step_effects(
        Event::GanglionSignal {
            node: NodeId::from("g"),
            payload: json!("tick-1"),
        },
        Now(20),
    );
    let _ = m2.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("t"),
            dispatch_id: 1,
            output: json!("ok"),
            verdict: Verdict::Continue,
        },
        Now(30),
    );
    let overflow = m2.step_effects(
        Event::GanglionSignal {
            node: NodeId::from("g"),
            payload: json!("tick-2"),
        },
        Now(40),
    );
    assert_eq!(
        overflow,
        vec![
            Effect::StopGanglion {
                node: NodeId::from("g")
            },
            Effect::ProgramFailed {
                reason: "ganglion tick budget exceeded".to_owned(),
            },
        ]
    );
    assert_eq!(m2.state().status, ProgramStatus::Failed);
}

#[test]
fn splice_rejects_node_id_collision_and_branch_routes_verdicts() {
    let parent = Program {
        id: "collision-parent".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "shared_id",
                NodeKind::Turn {
                    role: "lead".to_owned(),
                    prompt: "start".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![],
                vec![PortSpec::new("out", PortType::Text)],
            ),
            Node::new(
                "slot",
                NodeKind::SpliceSlot {
                    expected_in: vec![PortType::Text],
                    expected_out: vec![PortType::Text],
                },
                vec![PortSpec::new("in", PortType::Text)],
                vec![PortSpec::new("out", PortType::Text)],
            ),
        ],
        edges: vec![Edge::new("shared_id", "out", "slot", "in")],
        budget: default_budget(),
    };
    let colliding_sub = Program {
        id: "colliding-sub".to_owned(),
        version: 1,
        nodes: vec![Node::new(
            "shared_id",
            NodeKind::Turn {
                role: "worker".to_owned(),
                prompt: "collide".to_owned(),
                model_hint: None,
                cache_key: None,
            },
            vec![PortSpec::new("in", PortType::Text)],
            vec![PortSpec::new("out", PortType::Text)],
        )],
        edges: vec![],
        budget: default_budget(),
    };
    let errs = validate_splice(&parent, &NodeId::from("slot"), &colliding_sub)
        .expect_err("colliding node IDs must be rejected");
    assert!(
        errs.iter()
            .any(|e| matches!(e, ValidationError::SpliceNodeIdCollision { node } if node.as_str() == "shared_id"))
    );

    // Branch routes Verdict::Reject to the false/else arm and never dispatches the true arm.
    let branch_program = Program {
        id: "branch-verdict".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "check",
                NodeKind::Turn {
                    role: "judge".to_owned(),
                    prompt: "evaluate".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![],
                vec![PortSpec::new("out", PortType::Text)],
            ),
            Node::new(
                "router",
                NodeKind::Branch { on_verdict: true },
                vec![PortSpec::new("in", PortType::Text)],
                vec![
                    PortSpec::new("done", PortType::Text),
                    PortSpec::new("else", PortType::Text),
                ],
            ),
            Node::new(
                "ship",
                NodeKind::Turn {
                    role: "deployer".to_owned(),
                    prompt: "deploy".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![PortSpec::new("in", PortType::Text)],
                vec![PortSpec::new("out", PortType::Text)],
            ),
            Node::new(
                "fix",
                NodeKind::Turn {
                    role: "builder".to_owned(),
                    prompt: "fix issues".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![PortSpec::new("in", PortType::Text)],
                vec![PortSpec::new("out", PortType::Text)],
            ),
        ],
        edges: vec![
            Edge::new("check", "out", "router", "in"),
            Edge::new("router", "done", "ship", "in"),
            Edge::new("router", "else", "fix", "in"),
        ],
        budget: default_budget(),
    };
    let mut machine = ProgramMachine::new(branch_program).expect("valid branch program");
    let _ = machine.step_effects(Event::Start, Now(10));
    let routed = machine.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("check"),
            dispatch_id: 1,
            output: json!("needs fix"),
            verdict: Verdict::Reject,
        },
        Now(20),
    );
    assert!(matches!(routed.as_slice(), [Effect::DispatchTurn { node, .. }] if node.as_str() == "fix"));
    assert_eq!(machine.state().node_status[&NodeId::from("ship")], NodeStatus::Pending);
}

#[test]
fn unfold_ignores_stale_turn_completed_and_turn_failed_from_earlier_dispatch() {
    let program = Program {
        id: "unfold-dispatch-fence".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "loop",
                NodeKind::Unfold {
                    max_steps: 4,
                    body_node: NodeId::from("refine"),
                },
                vec![],
                vec![PortSpec::new("result", PortType::Text)],
            ),
            Node::new(
                "refine",
                NodeKind::Turn {
                    role: "builder".to_owned(),
                    prompt: "Refine solution".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![PortSpec::new("in", PortType::Text)],
                vec![PortSpec::new("out", PortType::Text)],
            ),
        ],
        edges: vec![],
        budget: default_budget(),
    };

    let mut machine = ProgramMachine::new(program).expect("valid unfold program");

    // Iteration 1 dispatches with dispatch_id = 1.
    let iter1 = machine.step_effects(Event::Start, Now(100));
    assert!(matches!(
        iter1.as_slice(),
        [Effect::DispatchTurn { node, dispatch_id: 1, .. }] if node.as_str() == "refine"
    ));

    // Iteration 1 completes with Continue -> iteration 2 dispatches with dispatch_id = 2.
    let iter2 = machine.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("refine"),
            dispatch_id: 1,
            output: json!("v1"),
            verdict: Verdict::Continue,
        },
        Now(200),
    );
    assert!(matches!(
        iter2.as_slice(),
        [Effect::DispatchTurn { node, dispatch_id: 2, .. }] if node.as_str() == "refine"
    ));
    assert_eq!(machine.state().unfolds[&NodeId::from("loop")].steps, 2);
    assert_eq!(
        machine.state().active_turn_dispatches.get(&NodeId::from("refine")),
        Some(&2)
    );

    // Delayed replay of TurnCompleted from iteration 1 (dispatch_id = 1) must be ignored!
    let stale_complete = machine.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("refine"),
            dispatch_id: 1,
            output: json!("stale-from-iter-1"),
            verdict: Verdict::Done,
        },
        Now(250),
    );
    assert!(stale_complete.is_empty());
    assert_eq!(machine.state().status, ProgramStatus::Running);
    assert_eq!(machine.state().unfolds[&NodeId::from("loop")].steps, 2);
    assert_eq!(machine.state().node_status[&NodeId::from("refine")], NodeStatus::Active);
    assert_eq!(
        machine.state().active_turn_dispatches.get(&NodeId::from("refine")),
        Some(&2)
    );

    // Delayed replay of TurnFailed from iteration 1 (dispatch_id = 1) must NOT fail the program!
    let stale_fail = machine.step_effects(
        Event::TurnFailed {
            node: NodeId::from("refine"),
            dispatch_id: 1,
            error: "stale timeout from iteration 1".to_owned(),
        },
        Now(260),
    );
    assert!(stale_fail.is_empty());
    assert_eq!(machine.state().status, ProgramStatus::Running);
    assert_eq!(machine.state().node_status[&NodeId::from("refine")], NodeStatus::Active);
    assert_eq!(
        machine.state().active_turn_dispatches.get(&NodeId::from("refine")),
        Some(&2)
    );

    // Out-of-range future dispatch_id is also ignored.
    let bogus = machine.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("refine"),
            dispatch_id: 99,
            output: json!("bogus"),
            verdict: Verdict::Done,
        },
        Now(270),
    );
    assert!(bogus.is_empty());
    assert_eq!(machine.state().status, ProgramStatus::Running);

    // Matching completion for iteration 2 (dispatch_id = 2) completes the unfold cleanly.
    let finished = machine.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("refine"),
            dispatch_id: 2,
            output: json!("v2-final"),
            verdict: Verdict::Done,
        },
        Now(300),
    );
    assert_eq!(finished.len(), 2);
    assert_eq!(
        finished[0],
        Effect::EmitOutput {
            node: NodeId::from("loop"),
            value: json!("v2-final"),
        }
    );
    assert!(matches!(finished[1], Effect::ProgramCompleted { .. }));
    assert_eq!(machine.state().status, ProgramStatus::Completed);
    assert!(machine.state().active_turn_dispatches.is_empty());
}

#[test]
fn unfold_advances_and_terminates_for_synchronous_dup_and_memoized_turn_bodies() {
    // 1. Synchronous `Dup` body inside `Unfold` with seeded Continue chain terminates cleanly at max_steps.
    let dup_unfold = Program {
        id: "unfold-sync-dup".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "loop",
                NodeKind::Unfold {
                    max_steps: 3,
                    body_node: NodeId::from("sync_dup"),
                },
                vec![],
                vec![PortSpec::new("out", PortType::Text)],
            ),
            Node::new(
                "sync_dup",
                NodeKind::Dup {
                    cache_key: "sync-step".to_owned(),
                },
                vec![PortSpec::new("in", PortType::Text)],
                vec![PortSpec::new("out", PortType::Text)],
            ),
        ],
        edges: vec![],
        budget: default_budget(),
    };

    let mut dup_machine = ProgramMachine::new(dup_unfold.clone()).expect("valid dup unfold");
    dup_machine.seed_cache("sync-step", &json!(null), json!("s1"), Verdict::Continue);
    dup_machine.seed_cache("sync-step", &json!("s1"), json!("s2"), Verdict::Continue);
    dup_machine.seed_cache("sync-step", &json!("s2"), json!("s3-max"), Verdict::Continue);

    let dup_effects = dup_machine.step_effects(Event::Start, Now(100));
    assert_eq!(dup_effects.len(), 2);
    assert_eq!(
        dup_effects[0],
        Effect::EmitOutput {
            node: NodeId::from("loop"),
            value: json!("s3-max"),
        }
    );
    assert!(matches!(dup_effects[1], Effect::ProgramCompleted { .. }));
    assert_eq!(dup_machine.state().status, ProgramStatus::Completed);
    assert_eq!(
        dup_machine.state().node_status[&NodeId::from("loop")],
        NodeStatus::Completed
    );
    assert_eq!(dup_machine.state().unfolds[&NodeId::from("loop")].steps, 3);
    assert_eq!(dup_machine.state().cache_hits, 3);

    // 1b. Uncached synchronous `Dup` body inside `Unfold` also terminates cleanly (never hangs Active).
    let mut uncached_dup = ProgramMachine::new(dup_unfold).expect("valid dup unfold");
    let uncached_effects = uncached_dup.step_effects(Event::Start, Now(100));
    assert!(matches!(
        uncached_effects.as_slice(),
        [Effect::EmitOutput { node, .. }, Effect::ProgramCompleted { .. }] if node.as_str() == "loop"
    ));
    assert_eq!(uncached_dup.state().status, ProgramStatus::Completed);
    assert_eq!(
        uncached_dup.state().node_status[&NodeId::from("loop")],
        NodeStatus::Completed
    );

    // 2. Synchronous memoized `Turn` body inside `Unfold` advances across multiple hits and stops on Verdict::Done.
    let memo_turn_unfold = Program {
        id: "unfold-memo-turn".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "loop",
                NodeKind::Unfold {
                    max_steps: 5,
                    body_node: NodeId::from("worker"),
                },
                vec![],
                vec![PortSpec::new("out", PortType::Text)],
            ),
            Node::new(
                "worker",
                NodeKind::Turn {
                    role: "builder".to_owned(),
                    prompt: "Compute step".to_owned(),
                    model_hint: None,
                    cache_key: Some("memo-iter".to_owned()),
                },
                vec![PortSpec::new("in", PortType::Text)],
                vec![PortSpec::new("out", PortType::Text)],
            ),
        ],
        edges: vec![],
        budget: default_budget(),
    };

    let mut memo_machine = ProgramMachine::new(memo_turn_unfold).expect("valid memo turn unfold");
    memo_machine.seed_cache("memo-iter", &json!(null), json!("step-1"), Verdict::Continue);
    memo_machine.seed_cache("memo-iter", &json!("step-1"), json!("step-2-done"), Verdict::Done);

    let memo_effects = memo_machine.step_effects(Event::Start, Now(100));
    assert!(
        !memo_effects
            .iter()
            .any(|effect| matches!(effect, Effect::DispatchTurn { .. })),
        "fully memoized unfold must emit zero DispatchTurn effects, got {memo_effects:?}"
    );
    assert_eq!(memo_effects.len(), 2);
    assert_eq!(
        memo_effects[0],
        Effect::EmitOutput {
            node: NodeId::from("loop"),
            value: json!("step-2-done"),
        }
    );
    assert!(matches!(memo_effects[1], Effect::ProgramCompleted { .. }));
    assert_eq!(memo_machine.state().status, ProgramStatus::Completed);
    assert_eq!(memo_machine.state().unfolds[&NodeId::from("loop")].steps, 2);
    assert_eq!(memo_machine.state().turns_dispatched, 0);
    assert_eq!(memo_machine.state().cache_hits, 2);

    // 3. Static validator rejects continuous/fan-out nodes (`Ganglion`, `Parallel`, `Join`) as Unfold body_node.
    let bad_unfold_body = Program {
        id: "unfold-bad-body".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "loop",
                NodeKind::Unfold {
                    max_steps: 2,
                    body_node: NodeId::from("watch"),
                },
                vec![],
                vec![PortSpec::new("out", PortType::Signal)],
            ),
            Node::new(
                "watch",
                NodeKind::Ganglion {
                    watch_ref: "watch/x".to_owned(),
                    threshold: None,
                },
                vec![],
                vec![PortSpec::new("sig", PortType::Signal)],
            ),
        ],
        edges: vec![],
        budget: default_budget(),
    };
    let errs = validate_program(&bad_unfold_body).expect_err("ganglion unfold body must fail validation");
    assert!(
        errs.iter().any(
            |e| matches!(e, ValidationError::InvalidUnfoldBody { body_node, .. } if body_node.as_str() == "watch")
        )
    );
}

#[test]
fn repeated_ganglion_signal_while_turn_active_does_not_double_dispatch_or_clobber_fence() {
    let program = Program {
        id: "ganglion-coalesce".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "watch",
                NodeKind::Ganglion {
                    watch_ref: "watch/hp".to_owned(),
                    threshold: Some("hp < 15".to_owned()),
                },
                vec![],
                vec![PortSpec::new("sig", PortType::Signal)],
            ),
            Node::new(
                "react",
                NodeKind::Turn {
                    role: "tactician".to_owned(),
                    prompt: "Handle low HP".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![PortSpec::new("in", PortType::Signal)],
                vec![PortSpec::new("out", PortType::Text)],
            ),
        ],
        edges: vec![Edge::new("watch", "sig", "react", "in")],
        budget: ProgramBudget {
            max_turns: 4,
            max_ganglion_ticks: 10,
            max_parallel: 1,
            max_splices: 0,
        },
    };

    let mut machine = ProgramMachine::new(program).expect("valid program");
    let _ = machine.step_effects(Event::Start, Now(100));

    // First signal dispatches Turn with dispatch_id = 1.
    let first = machine.step_effects(
        Event::GanglionSignal {
            node: NodeId::from("watch"),
            payload: json!({"hp": 10}),
        },
        Now(200),
    );
    assert_eq!(
        first,
        vec![Effect::DispatchTurn {
            node: NodeId::from("react"),
            dispatch_id: 1,
            role: "tactician".to_owned(),
            prompt: "Handle low HP".to_owned(),
            model_hint: None,
            input: json!({"hp": 10}),
        }]
    );
    assert_eq!(machine.state().turns_dispatched, 1);
    assert_eq!(
        machine.state().active_turn_dispatches.get(&NodeId::from("react")),
        Some(&1)
    );

    // Second signal arrives while `react` is STILL Active with `max_parallel = 1`:
    // must NOT queue, double-dispatch, violate max_parallel, or clobber dispatch_id = 1!
    let second = machine.step_effects(
        Event::GanglionSignal {
            node: NodeId::from("watch"),
            payload: json!({"hp": 8}),
        },
        Now(210),
    );
    assert!(
        second.is_empty(),
        "repeated GanglionSignal while Turn is Active must emit zero effects, got {second:?}"
    );
    assert_eq!(machine.state().node_status[&NodeId::from("react")], NodeStatus::Active);
    assert!(machine.state().turn_queue.is_empty());
    assert_eq!(machine.state().turns_dispatched, 1);
    assert_eq!(
        machine.state().active_turn_dispatches.get(&NodeId::from("react")),
        Some(&1)
    );

    // Original dispatch_id = 1 still completes cleanly.
    let finished = machine.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("react"),
            dispatch_id: 1,
            output: json!("healed"),
            verdict: Verdict::Done,
        },
        Now(300),
    );
    assert_eq!(finished.len(), 3);
    assert_eq!(
        finished[0],
        Effect::EmitOutput {
            node: NodeId::from("react"),
            value: json!("healed"),
        }
    );
    assert_eq!(
        finished[1],
        Effect::StopGanglion {
            node: NodeId::from("watch"),
        }
    );
    assert!(matches!(finished[2], Effect::ProgramCompleted { .. }));
    assert_eq!(machine.state().status, ProgramStatus::Completed);
}

#[test]
fn splice_slot_as_active_unfold_body_activates_and_completes_cleanly() {
    let root_unfold_slot = Program {
        id: "unfold-root-splice".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "loop",
                NodeKind::Unfold {
                    max_steps: 3,
                    body_node: NodeId::from("body_slot"),
                },
                vec![],
                vec![PortSpec::new("out", PortType::Text)],
            ),
            Node::new(
                "body_slot",
                NodeKind::SpliceSlot {
                    expected_in: vec![PortType::Text],
                    expected_out: vec![PortType::Text],
                },
                vec![PortSpec::new("in", PortType::Text)],
                vec![PortSpec::new("out", PortType::Text)],
            ),
        ],
        edges: vec![],
        budget: ProgramBudget {
            max_turns: 5,
            max_ganglion_ticks: 0,
            max_parallel: 2,
            max_splices: 1,
        },
    };

    let mut machine = ProgramMachine::new(root_unfold_slot).expect("valid unfold with splice body");
    let started = machine.step_effects(Event::Start, Now(100));
    assert!(started.is_empty());
    assert_eq!(machine.state().status, ProgramStatus::Running);
    assert_eq!(machine.state().node_status[&NodeId::from("loop")], NodeStatus::Active);
    assert_eq!(
        machine.state().node_status[&NodeId::from("body_slot")],
        NodeStatus::Active
    );

    // Splicing a Turn into `body_slot` immediately activates iteration 1 inside `loop`.
    let sub_turn = Program {
        id: "sub-refine".to_owned(),
        version: 1,
        nodes: vec![Node::new(
            "sub_refine",
            NodeKind::Turn {
                role: "builder".to_owned(),
                prompt: "Refine dynamically".to_owned(),
                model_hint: None,
                cache_key: None,
            },
            vec![PortSpec::new("in", PortType::Text)],
            vec![PortSpec::new("out", PortType::Text)],
        )],
        edges: vec![],
        budget: ProgramBudget {
            max_turns: 3,
            max_ganglion_ticks: 0,
            max_parallel: 1,
            max_splices: 0,
        },
    };
    let spliced = machine.step_effects(
        Event::SpliceRequested {
            slot: NodeId::from("body_slot"),
            subprogram: sub_turn,
        },
        Now(200),
    );
    assert_eq!(
        spliced,
        vec![Effect::DispatchTurn {
            node: NodeId::from("sub_refine"),
            dispatch_id: 1,
            role: "builder".to_owned(),
            prompt: "Refine dynamically".to_owned(),
            model_hint: None,
            input: json!(null),
        }]
    );

    // Iteration 1 returns Continue -> dispatches iteration 2 with output from iteration 1.
    let iter2 = machine.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("sub_refine"),
            dispatch_id: 1,
            output: json!("draft-1"),
            verdict: Verdict::Continue,
        },
        Now(300),
    );
    assert_eq!(
        iter2,
        vec![Effect::DispatchTurn {
            node: NodeId::from("sub_refine"),
            dispatch_id: 2,
            role: "builder".to_owned(),
            prompt: "Refine dynamically".to_owned(),
            model_hint: None,
            input: json!("draft-1"),
        }]
    );
    assert_eq!(machine.state().unfolds[&NodeId::from("loop")].steps, 2);

    // Iteration 2 returns Done -> Unfold completes and terminates cleanly.
    let done = machine.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("sub_refine"),
            dispatch_id: 2,
            output: json!("draft-2-done"),
            verdict: Verdict::Done,
        },
        Now(400),
    );
    assert_eq!(done.len(), 2);
    assert_eq!(
        done[0],
        Effect::EmitOutput {
            node: NodeId::from("loop"),
            value: json!("draft-2-done"),
        }
    );
    assert!(matches!(done[1], Effect::ProgramCompleted { .. }));
    assert_eq!(machine.state().status, ProgramStatus::Completed);
}

#[test]
fn validator_enforces_exclusive_unfold_body_ownership() {
    // 1. Parallel branch aliasing an Unfold.body_node is rejected.
    let aliased_parallel = Program {
        id: "unfold-parallel-alias".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "fan",
                NodeKind::Parallel {
                    branches: vec![NodeId::from("shared_body")],
                },
                vec![],
                vec![],
            ),
            Node::new(
                "loop",
                NodeKind::Unfold {
                    max_steps: 2,
                    body_node: NodeId::from("shared_body"),
                },
                vec![],
                vec![PortSpec::new("out", PortType::Text)],
            ),
            Node::new(
                "shared_body",
                NodeKind::Turn {
                    role: "worker".to_owned(),
                    prompt: "work".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![],
                vec![PortSpec::new("out", PortType::Text)],
            ),
        ],
        edges: vec![],
        budget: default_budget(),
    };
    let parallel_errs = validate_program(&aliased_parallel).expect_err("parallel aliasing unfold body must fail");
    assert!(parallel_errs.iter().any(|err| matches!(
        err,
        ValidationError::InvalidUnfoldBody {
            node,
            body_node,
            ..
        } if node.as_str() == "loop" && body_node.as_str() == "shared_body"
    )));

    // 2. External edge targeting an Unfold.body_node is also rejected.
    let external_edge = Program {
        id: "unfold-external-edge".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "src",
                NodeKind::Turn {
                    role: "lead".to_owned(),
                    prompt: "seed".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![],
                vec![PortSpec::new("out", PortType::Text)],
            ),
            Node::new(
                "loop",
                NodeKind::Unfold {
                    max_steps: 2,
                    body_node: NodeId::from("body"),
                },
                vec![],
                vec![PortSpec::new("out", PortType::Text)],
            ),
            Node::new(
                "body",
                NodeKind::Turn {
                    role: "worker".to_owned(),
                    prompt: "step".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![PortSpec::new("in", PortType::Text)],
                vec![PortSpec::new("out", PortType::Text)],
            ),
        ],
        edges: vec![Edge::new("src", "out", "body", "in")],
        budget: default_budget(),
    };
    let edge_errs = validate_program(&external_edge).expect_err("external edge into unfold body must fail");
    assert!(edge_errs.iter().any(|err| matches!(
        err,
        ValidationError::InvalidUnfoldBody {
            node,
            body_node,
            ..
        } if node.as_str() == "loop" && body_node.as_str() == "body"
    )));
}

#[test]
fn splice_slot_under_parallel_branch_activates_all_subprogram_entries() {
    let parent = Program {
        id: "parallel-branch-splice".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "fan",
                NodeKind::Parallel {
                    branches: vec![NodeId::from("branch_slot")],
                },
                vec![],
                vec![],
            ),
            Node::new(
                "branch_slot",
                NodeKind::SpliceSlot {
                    expected_in: vec![],
                    expected_out: vec![PortType::Text, PortType::Text],
                },
                vec![],
                vec![
                    PortSpec::new("out_a", PortType::Text),
                    PortSpec::new("out_b", PortType::Text),
                ],
            ),
        ],
        edges: vec![],
        budget: ProgramBudget {
            max_turns: 4,
            max_ganglion_ticks: 0,
            max_parallel: 4,
            max_splices: 1,
        },
    };

    let mut machine = ProgramMachine::new(parent).expect("valid parallel splice parent");
    let started = machine.step_effects(Event::Start, Now(100));
    assert!(started.is_empty());
    assert_eq!(machine.state().status, ProgramStatus::Running);
    assert_eq!(
        machine.state().node_status[&NodeId::from("branch_slot")],
        NodeStatus::Active
    );

    // Sub-program has 2 independent entry nodes (`sub_a` and `sub_b`).
    let sub = Program {
        id: "two-entry-sub".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "sub_a",
                NodeKind::Turn {
                    role: "worker_a".to_owned(),
                    prompt: "Branch A".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![],
                vec![PortSpec::new("out", PortType::Text)],
            ),
            Node::new(
                "sub_b",
                NodeKind::Turn {
                    role: "worker_b".to_owned(),
                    prompt: "Branch B".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![],
                vec![PortSpec::new("out", PortType::Text)],
            ),
        ],
        edges: vec![],
        budget: ProgramBudget {
            max_turns: 2,
            max_ganglion_ticks: 0,
            max_parallel: 2,
            max_splices: 0,
        },
    };

    let spliced = machine.step_effects(
        Event::SpliceRequested {
            slot: NodeId::from("branch_slot"),
            subprogram: sub,
        },
        Now(200),
    );
    assert_eq!(
        spliced,
        vec![
            Effect::DispatchTurn {
                node: NodeId::from("sub_a"),
                dispatch_id: 1,
                role: "worker_a".to_owned(),
                prompt: "Branch A".to_owned(),
                model_hint: None,
                input: json!(null),
            },
            Effect::DispatchTurn {
                node: NodeId::from("sub_b"),
                dispatch_id: 2,
                role: "worker_b".to_owned(),
                prompt: "Branch B".to_owned(),
                model_hint: None,
                input: json!(null),
            },
        ]
    );

    let after_a = machine.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("sub_a"),
            dispatch_id: 1,
            output: json!("done-a"),
            verdict: Verdict::Done,
        },
        Now(300),
    );
    assert_eq!(
        after_a,
        vec![Effect::EmitOutput {
            node: NodeId::from("sub_a"),
            value: json!("done-a"),
        }]
    );
    assert_eq!(machine.state().status, ProgramStatus::Running);

    let after_b = machine.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("sub_b"),
            dispatch_id: 2,
            output: json!("done-b"),
            verdict: Verdict::Done,
        },
        Now(400),
    );
    assert_eq!(after_b.len(), 2);
    assert_eq!(
        after_b[0],
        Effect::EmitOutput {
            node: NodeId::from("sub_b"),
            value: json!("done-b"),
        }
    );
    assert!(matches!(
        &after_b[1],
        Effect::ProgramCompleted { outputs }
            if outputs.get(&NodeId::from("sub_a")) == Some(&json!("done-a"))
                && outputs.get(&NodeId::from("sub_b")) == Some(&json!("done-b"))
    ));
    assert_eq!(machine.state().status, ProgramStatus::Completed);
}

#[test]
fn validator_rejects_outgoing_edge_from_unfold_body_node() {
    let program = Program {
        id: "unfold-body-outgoing".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "loop",
                NodeKind::Unfold {
                    max_steps: 2,
                    body_node: NodeId::from("body"),
                },
                vec![],
                vec![PortSpec::new("out", PortType::Text)],
            ),
            Node::new(
                "body",
                NodeKind::Turn {
                    role: "worker".to_owned(),
                    prompt: "iterate".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![],
                vec![PortSpec::new("out", PortType::Text)],
            ),
            Node::new(
                "downstream",
                NodeKind::Turn {
                    role: "sink".to_owned(),
                    prompt: "consume".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![PortSpec::new("in", PortType::Text)],
                vec![PortSpec::new("out", PortType::Text)],
            ),
        ],
        edges: vec![Edge::new("body", "out", "downstream", "in")],
        budget: default_budget(),
    };

    let errs = validate_program(&program).expect_err("outgoing edge from unfold body_node must fail");
    assert!(errs.iter().any(|err| matches!(
        err,
        ValidationError::InvalidUnfoldBody {
            node,
            body_node,
            ..
        } if node.as_str() == "loop" && body_node.as_str() == "body"
    )));
}

#[test]
fn cancelled_splice_slot_cannot_be_spliced_or_revived_while_program_runs() {
    let parent = Program {
        id: "cancelled-slot-guard".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "fan",
                NodeKind::Parallel {
                    branches: vec![NodeId::from("live_turn"), NodeId::from("cancelled_slot")],
                },
                vec![],
                vec![],
            ),
            Node::new(
                "live_turn",
                NodeKind::Turn {
                    role: "worker".to_owned(),
                    prompt: "keep running".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![],
                vec![PortSpec::new("out", PortType::Text)],
            ),
            Node::new(
                "cancelled_slot",
                NodeKind::SpliceSlot {
                    expected_in: vec![],
                    expected_out: vec![PortType::Text],
                },
                vec![],
                vec![PortSpec::new("out", PortType::Text)],
            ),
        ],
        edges: vec![],
        budget: ProgramBudget {
            max_turns: 4,
            max_ganglion_ticks: 0,
            max_parallel: 2,
            max_splices: 1,
        },
    };

    let mut machine = ProgramMachine::new(parent).expect("valid program");
    let started = machine.step_effects(Event::Start, Now(100));
    assert!(matches!(
        started.as_slice(),
        [Effect::DispatchTurn { node, dispatch_id: 1, .. }] if node.as_str() == "live_turn"
    ));
    assert_eq!(
        machine.state().node_status[&NodeId::from("cancelled_slot")],
        NodeStatus::Active
    );

    // Cancel only `cancelled_slot`; `live_turn` keeps the program Running.
    let cancel_effects = machine.step_effects(
        Event::Cancel {
            node: NodeId::from("cancelled_slot"),
        },
        Now(150),
    );
    assert!(cancel_effects.is_empty());
    assert_eq!(machine.state().status, ProgramStatus::Running);
    assert_eq!(
        machine.state().node_status[&NodeId::from("cancelled_slot")],
        NodeStatus::Cancelled
    );

    let snapshot_program = machine.program().clone();
    let snapshot_state = machine.state().clone();

    // Attempting to splice into the cancelled slot must fail validation and NOT mutate or revive anything.
    let sub = Program {
        id: "zombie-sub".to_owned(),
        version: 1,
        nodes: vec![Node::new(
            "zombie_turn",
            NodeKind::Turn {
                role: "worker".to_owned(),
                prompt: "must not revive".to_owned(),
                model_hint: None,
                cache_key: None,
            },
            vec![],
            vec![PortSpec::new("out", PortType::Text)],
        )],
        edges: vec![],
        budget: ProgramBudget {
            max_turns: 1,
            max_ganglion_ticks: 0,
            max_parallel: 1,
            max_splices: 0,
        },
    };
    let live_errs = machine
        .validate_live_splice(&NodeId::from("cancelled_slot"), &sub)
        .expect_err("cancelled splice slot must fail live splice validation");
    assert!(live_errs.iter().any(
        |err| matches!(err, ValidationError::SpliceSlotNotLive { slot, .. } if slot.as_str() == "cancelled_slot")
    ));

    let rejected = machine.step_effects(
        Event::SpliceRequested {
            slot: NodeId::from("cancelled_slot"),
            subprogram: sub,
        },
        Now(200),
    );
    assert!(rejected.is_empty());
    assert_eq!(machine.program(), &snapshot_program);
    assert_eq!(machine.state(), &snapshot_state);

    // Remaining live branch completes cleanly.
    let finished = machine.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("live_turn"),
            dispatch_id: 1,
            output: json!("live-ok"),
            verdict: Verdict::Done,
        },
        Now(300),
    );
    assert_eq!(finished.len(), 2);
    assert_eq!(
        finished[0],
        Effect::EmitOutput {
            node: NodeId::from("live_turn"),
            value: json!("live-ok"),
        }
    );
    assert!(matches!(finished[1], Effect::ProgramCompleted { .. }));
    assert_eq!(machine.state().status, ProgramStatus::Completed);
}

#[test]
fn lambda_node_validates_bounds_and_executes_without_spending_turn_budget() {
    let invalid = Program {
        id: "bad-lambda".to_owned(),
        version: 1,
        nodes: vec![Node::new(
            "bad",
            NodeKind::Lambda {
                runtime: LambdaRuntime::Python,
                code_ref: " ".to_owned(),
                timeout_seconds: 0,
                memory_mb: Some(16),
                cache_key: Some("".to_owned()),
            },
            vec![],
            vec![PortSpec::new("out", PortType::Json)],
        )],
        edges: vec![],
        budget: default_budget(),
    };
    let errs = validate_program(&invalid).expect_err("invalid lambda bounds must fail validation");
    assert_eq!(
        errs.iter()
            .filter(|e| matches!(e, ValidationError::InvalidLambda { .. }))
            .count(),
        4,
        "expected code_ref, timeout_seconds, memory_mb, and cache_key errors: {errs:?}"
    );

    // Rust lambda omitting `memory_mb` defaults to 512 MiB and validates cleanly.
    let rust_default: Program = serde_json::from_value(json!({
        "id": "rust-default-mem",
        "version": 1,
        "nodes": [{
            "id": "compile",
            "kind": {"kind": "lambda", "runtime": "rust", "code_ref": "check-rust"},
            "inputs": [],
            "outputs": [{"name": "out", "ty": "json"}]
        }],
        "edges": [],
        "budget": {"max_turns": 1, "max_ganglion_ticks": 0, "max_parallel": 1, "max_splices": 0}
    }))
    .expect("deserialize rust lambda with omitted memory_mb");
    let mut rust_machine = ProgramMachine::new(rust_default).expect("rust default memory_mb must validate");
    assert_eq!(
        rust_machine.step_effects(Event::Start, Now(1)),
        vec![Effect::DispatchLambda {
            node: NodeId::from("compile"),
            dispatch_id: 1,
            runtime: LambdaRuntime::Rust,
            code_ref: "check-rust".to_owned(),
            input: Value::Null,
            timeout_seconds: 15,
            memory_mb: 512,
        }]
    );

    // Valid pipeline: Lambda (deterministic scorer) -> Turn (runs with lambda output).
    let program = Program {
        id: "lambda-pipeline".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "score",
                NodeKind::Lambda {
                    runtime: LambdaRuntime::Sh,
                    code_ref: "score-castle".to_owned(),
                    timeout_seconds: 15,
                    memory_mb: None,
                    cache_key: Some("castle-score".to_owned()),
                },
                vec![],
                vec![PortSpec::new("metrics", PortType::Json)],
            ),
            Node::new(
                "summarize",
                NodeKind::Turn {
                    role: "lead".to_owned(),
                    prompt: "Report castle metrics".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![PortSpec::new("metrics", PortType::Json)],
                vec![PortSpec::new("summary", PortType::Text)],
            ),
        ],
        edges: vec![Edge::new("score", "metrics", "summarize", "metrics")],
        budget: ProgramBudget {
            max_turns: 1,
            max_ganglion_ticks: 0,
            max_parallel: 1,
            max_splices: 0,
        },
    };
    let mut machine = ProgramMachine::new(program).expect("valid lambda pipeline");
    let start = machine.step_effects(Event::Start, Now(10));
    assert_eq!(
        start,
        vec![Effect::DispatchLambda {
            node: NodeId::from("score"),
            dispatch_id: 1,
            runtime: LambdaRuntime::Sh,
            code_ref: "score-castle".to_owned(),
            input: Value::Null,
            timeout_seconds: 15,
            memory_mb: 128,
        }]
    );
    assert_eq!(machine.state().turns_dispatched, 0);
    assert_eq!(machine.state().lambdas_dispatched, 1);

    // Stale dispatch_id is fenced and ignored.
    let stale = machine.step_effects(
        Event::LambdaCompleted {
            node: NodeId::from("score"),
            dispatch_id: 999,
            output: json!({"blocks": 0}),
            verdict: Verdict::Done,
        },
        Now(15),
    );
    assert!(stale.is_empty());

    // Valid completion feeds the Turn node and populates memo cache.
    let next = machine.step_effects(
        Event::LambdaCompleted {
            node: NodeId::from("score"),
            dispatch_id: 1,
            output: json!({"blocks": 240}),
            verdict: Verdict::Done,
        },
        Now(20),
    );
    assert_eq!(
        next,
        vec![Effect::DispatchTurn {
            node: NodeId::from("summarize"),
            dispatch_id: 2,
            role: "lead".to_owned(),
            prompt: "Report castle metrics".to_owned(),
            model_hint: None,
            input: json!({"blocks": 240}),
        }]
    );
    assert_eq!(machine.state().turns_dispatched, 1);
    assert!(
        machine
            .state()
            .memo
            .contains_key(&content_cache_key("castle-score", &Value::Null))
    );

    let done = machine.step_effects(
        Event::TurnCompleted {
            node: NodeId::from("summarize"),
            dispatch_id: 2,
            output: json!("240 blocks placed"),
            verdict: Verdict::Done,
        },
        Now(30),
    );
    assert!(matches!(done.last(), Some(Effect::ProgramCompleted { .. })));
    assert_eq!(machine.state().status, ProgramStatus::Completed);
}

#[test]
fn lambda_failure_cancel_drain_and_fifo_fairness() {
    // 1. Parallel failure cancels active sibling lambda cleanly.
    let program = Program {
        id: "lambda-parallel-fail".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "fan",
                NodeKind::Parallel {
                    branches: vec![NodeId::from("l1"), NodeId::from("l2")],
                },
                vec![],
                vec![PortSpec::new("out", PortType::Unit)],
            ),
            Node::new(
                "l1",
                NodeKind::Lambda {
                    runtime: LambdaRuntime::Rust,
                    code_ref: "a".to_owned(),
                    timeout_seconds: 30,
                    memory_mb: Some(512),
                    cache_key: None,
                },
                vec![PortSpec::new("in", PortType::Unit)],
                vec![PortSpec::new("out", PortType::Json)],
            ),
            Node::new(
                "l2",
                NodeKind::Lambda {
                    runtime: LambdaRuntime::Node,
                    code_ref: "b".to_owned(),
                    timeout_seconds: 15,
                    memory_mb: Some(128),
                    cache_key: None,
                },
                vec![PortSpec::new("in", PortType::Unit)],
                vec![PortSpec::new("out", PortType::Json)],
            ),
        ],
        edges: vec![Edge::new("fan", "out", "l1", "in"), Edge::new("fan", "out", "l2", "in")],
        budget: ProgramBudget {
            max_turns: 1,
            max_ganglion_ticks: 0,
            max_parallel: 2,
            max_splices: 0,
        },
    };
    let mut machine = ProgramMachine::new(program).unwrap();
    let started = machine.step_effects(Event::Start, Now(1));
    assert_eq!(started.len(), 2);

    let failed = machine.step_effects(
        Event::LambdaFailed {
            node: NodeId::from("l1"),
            dispatch_id: 1,
            error: "exit code 1".to_owned(),
        },
        Now(2),
    );
    assert_eq!(
        failed,
        vec![
            Effect::CancelLambda {
                node: NodeId::from("l2"),
            },
            Effect::ProgramFailed {
                reason: "lambda `l1` failed: exit code 1".to_owned(),
            },
        ]
    );
    assert_eq!(machine.state().status, ProgramStatus::Failed);

    // 2. Cancelling active lambda A with max_parallel=1 immediately drains queued Turn B before later Lambda C (FIFO fairness + no stranding).
    let fair = Program {
        id: "cancel-drain-fifo".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "fan",
                NodeKind::Parallel {
                    branches: vec![NodeId::from("a"), NodeId::from("b"), NodeId::from("c")],
                },
                vec![],
                vec![PortSpec::new("out", PortType::Unit)],
            ),
            Node::new(
                "a",
                NodeKind::Lambda {
                    runtime: LambdaRuntime::Sh,
                    code_ref: "a".to_owned(),
                    timeout_seconds: 15,
                    memory_mb: None,
                    cache_key: None,
                },
                vec![PortSpec::new("in", PortType::Unit)],
                vec![PortSpec::new("out", PortType::Json)],
            ),
            Node::new(
                "b",
                NodeKind::Turn {
                    role: "worker".to_owned(),
                    prompt: "turn b".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![PortSpec::new("in", PortType::Unit)],
                vec![PortSpec::new("out", PortType::Text)],
            ),
            Node::new(
                "c",
                NodeKind::Lambda {
                    runtime: LambdaRuntime::Sh,
                    code_ref: "c".to_owned(),
                    timeout_seconds: 15,
                    memory_mb: None,
                    cache_key: None,
                },
                vec![PortSpec::new("in", PortType::Unit)],
                vec![PortSpec::new("out", PortType::Json)],
            ),
        ],
        edges: vec![
            Edge::new("fan", "out", "a", "in"),
            Edge::new("fan", "out", "b", "in"),
            Edge::new("fan", "out", "c", "in"),
        ],
        budget: ProgramBudget {
            max_turns: 2,
            max_ganglion_ticks: 0,
            max_parallel: 1,
            max_splices: 0,
        },
    };
    let mut m = ProgramMachine::new(fair).unwrap();
    let s = m.step_effects(Event::Start, Now(1));
    assert!(matches!(s.as_slice(), [Effect::DispatchLambda { node, dispatch_id: 1, .. }] if node.as_str() == "a"));
    assert_eq!(m.state().node_status[&NodeId::from("b")], NodeStatus::Queued);
    assert_eq!(m.state().node_status[&NodeId::from("c")], NodeStatus::Queued);

    // Cancelling `a` must emit CancelLambda(a) AND immediately dispatch `b` (FIFO ahead of lambda `c`).
    let after_cancel = m.step_effects(
        Event::Cancel {
            node: NodeId::from("a"),
        },
        Now(2),
    );
    assert_eq!(
        after_cancel,
        vec![
            Effect::CancelLambda {
                node: NodeId::from("a"),
            },
            Effect::DispatchTurn {
                node: NodeId::from("b"),
                dispatch_id: 2,
                role: "worker".to_owned(),
                prompt: "turn b".to_owned(),
                model_hint: None,
                input: Value::Null,
            },
        ]
    );
    assert_eq!(m.state().node_status[&NodeId::from("b")], NodeStatus::Active);
    assert_eq!(m.state().node_status[&NodeId::from("c")], NodeStatus::Queued);

    // 3. Completion-path FIFO fairness: with max_parallel=1, active A, queued B, and downstream C of A,
    // completing A must enqueue C behind B and dispatch B first.
    let completion_fifo = Program {
        id: "completion-fifo".to_owned(),
        version: 1,
        nodes: vec![
            Node::new(
                "fan",
                NodeKind::Parallel {
                    branches: vec![NodeId::from("a"), NodeId::from("b")],
                },
                vec![],
                vec![PortSpec::new("out", PortType::Unit)],
            ),
            Node::new(
                "a",
                NodeKind::Lambda {
                    runtime: LambdaRuntime::Sh,
                    code_ref: "a".to_owned(),
                    timeout_seconds: 15,
                    memory_mb: None,
                    cache_key: None,
                },
                vec![PortSpec::new("in", PortType::Unit)],
                vec![PortSpec::new("out", PortType::Json)],
            ),
            Node::new(
                "b",
                NodeKind::Turn {
                    role: "worker".to_owned(),
                    prompt: "turn b".to_owned(),
                    model_hint: None,
                    cache_key: None,
                },
                vec![PortSpec::new("in", PortType::Unit)],
                vec![PortSpec::new("out", PortType::Text)],
            ),
            Node::new(
                "c",
                NodeKind::Lambda {
                    runtime: LambdaRuntime::Sh,
                    code_ref: "c".to_owned(),
                    timeout_seconds: 15,
                    memory_mb: None,
                    cache_key: None,
                },
                vec![PortSpec::new("in", PortType::Json)],
                vec![PortSpec::new("out", PortType::Json)],
            ),
        ],
        edges: vec![
            Edge::new("fan", "out", "a", "in"),
            Edge::new("fan", "out", "b", "in"),
            Edge::new("a", "out", "c", "in"),
        ],
        budget: ProgramBudget {
            max_turns: 2,
            max_ganglion_ticks: 0,
            max_parallel: 1,
            max_splices: 0,
        },
    };
    let mut cf = ProgramMachine::new(completion_fifo).unwrap();
    let started = cf.step_effects(Event::Start, Now(1));
    assert!(matches!(
        started.as_slice(),
        [Effect::DispatchLambda { node, dispatch_id: 1, .. }] if node.as_str() == "a"
    ));
    assert_eq!(cf.state().node_status[&NodeId::from("b")], NodeStatus::Queued);

    let after_a = cf.step_effects(
        Event::LambdaCompleted {
            node: NodeId::from("a"),
            dispatch_id: 1,
            output: json!({"step": 1}),
            verdict: Verdict::Done,
        },
        Now(2),
    );
    assert_eq!(
        after_a,
        vec![Effect::DispatchTurn {
            node: NodeId::from("b"),
            dispatch_id: 2,
            role: "worker".to_owned(),
            prompt: "turn b".to_owned(),
            model_hint: None,
            input: Value::Null,
        }]
    );
    assert_eq!(cf.state().node_status[&NodeId::from("b")], NodeStatus::Active);
    assert_eq!(cf.state().node_status[&NodeId::from("c")], NodeStatus::Queued);
}
