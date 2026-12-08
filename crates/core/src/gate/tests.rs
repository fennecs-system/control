use super::*;

fn lineage(root: &str, requester: &str, lead: Option<&str>) -> Lineage {
    Lineage::new(root, requester, lead.map(str::to_owned))
}

fn worker(chat_id: &str) -> GateActor {
    GateActor::Worker {
        chat_id: chat_id.to_owned(),
    }
}

fn lead(chat_id: &str) -> GateActor {
    GateActor::Lead {
        chat_id: chat_id.to_owned(),
    }
}

fn sample_resource(kind: GateKind) -> GateResource {
    match kind {
        GateKind::Port => GateResource::Port {
            host: "127.0.0.1".to_owned(),
            port: 8080,
        },
        GateKind::Folder => GateResource::Folder {
            canonical_path: "/tmp/sandbox/work".to_owned(),
        },
        GateKind::Bot => GateResource::Bot {
            role: "reviewer".to_owned(),
        },
        GateKind::KnowledgeProposal => GateResource::KnowledgeProposal {
            folder: "docs/architecture".to_owned(),
        },
        GateKind::Grant => GateResource::Grant {
            capability: "google_doc:read".to_owned(),
            target: "doc-123".to_owned(),
        },
        GateKind::DesignQuestion => GateResource::DesignQuestion {
            topic: "serialization".to_owned(),
        },
    }
}

#[test]
fn all_six_gate_kinds_complete_lifecycle_and_record_audit_trail() {
    for (idx, kind) in GateKind::ALL.into_iter().enumerate() {
        let base_time = 1_000 + (idx as u64) * 100;
        let id = GateId::new(format!("gate-{idx}-{kind}"));
        let resource = sample_resource(kind);
        let mut gate = Gate::open(
            id.clone(),
            resource.clone(),
            lineage("root-1", "worker-1", Some("lead-1")),
            format!("request for {kind}"),
            base_time,
            Some(base_time + 60),
        );

        assert_eq!(gate.id, id);
        assert_eq!(gate.kind, kind);
        assert_eq!(gate.resource, resource);
        assert_eq!(gate.revision, INITIAL_REVISION);
        assert_eq!(gate.status, GateStatus::Pending);
        assert!(gate.is_open());
        assert!(!gate.is_terminal());
        assert!(gate.history.is_empty());

        gate.decide(
            INITIAL_REVISION,
            GateActor::Operator,
            DecisionKind::Approve,
            base_time + 10,
            Some("approved by operator".to_owned()),
        )
        .unwrap();

        assert_eq!(gate.revision, 2);
        assert_eq!(gate.status, GateStatus::Approved);
        assert!(gate.is_terminal());
        assert!(!gate.is_open());
        assert_eq!(
            gate.history,
            vec![TransitionRecord {
                revision: 2,
                at_unix: base_time + 10,
                actor: GateActor::Operator,
                from: GateStatus::Pending,
                to: GateStatus::Approved,
                note: Some("approved by operator".to_owned()),
            }]
        );

        let mut denied = Gate::open(
            format!("deny-{idx}"),
            sample_resource(kind),
            lineage("root-1", "worker-1", Some("lead-1")),
            format!("deny {kind}"),
            base_time,
            None,
        );
        denied
            .decide(
                1,
                GateActor::Operator,
                DecisionKind::Deny,
                base_time + 5,
                Some("nope".to_owned()),
            )
            .unwrap();
        assert_eq!(denied.status, GateStatus::Denied);
        assert_eq!(denied.history.len(), 1);
        assert_eq!(denied.history[0].to, GateStatus::Denied);
    }
}

#[test]
fn stale_revision_and_duplicate_decisions_fail_closed_without_mutation() {
    let mut gate = Gate::open(
        "gate-rev",
        sample_resource(GateKind::Port),
        lineage("root-1", "worker-1", Some("lead-1")),
        "open port 8080",
        100,
        Some(500),
    );
    let initial = gate.clone();

    assert_eq!(
        gate.decide(0, GateActor::Operator, DecisionKind::Approve, 110, None),
        Err(GateError::StaleRevision { expected: 1, got: 0 })
    );
    assert_eq!(
        gate.decide(2, GateActor::Operator, DecisionKind::Approve, 110, None),
        Err(GateError::StaleRevision { expected: 1, got: 2 })
    );
    assert_eq!(
        gate.escalate_to_operator(99, worker("worker-1"), 110, None),
        Err(GateError::StaleRevision { expected: 1, got: 99 })
    );
    assert_eq!(gate, initial);

    // First decision succeeds and bumps revision to 2.
    gate.decide(1, GateActor::Operator, DecisionKind::Approve, 120, None)
        .unwrap();
    let decided = gate.clone();

    // Concurrent second actor still holding revision 1 sees StaleRevision.
    assert_eq!(
        gate.decide(1, GateActor::Operator, DecisionKind::Deny, 121, None),
        Err(GateError::StaleRevision { expected: 2, got: 1 })
    );

    // Duplicate decision at current revision 2 sees AlreadyTerminal.
    assert_eq!(
        gate.decide(2, GateActor::Operator, DecisionKind::Deny, 122, None),
        Err(GateError::AlreadyTerminal(GateStatus::Approved))
    );
    assert_eq!(
        gate.escalate_to_operator(2, GateActor::Operator, 122, None),
        Err(GateError::AlreadyTerminal(GateStatus::Approved))
    );
    assert_eq!(
        gate.apply_policy(&AutoApprovalPolicy::new(), 122),
        Err(GateError::AlreadyTerminal(GateStatus::Approved))
    );
    assert_eq!(gate, decided);
}

#[test]
fn worker_cannot_approve_or_deny_any_kind_but_can_withdraw_own_gate() {
    for kind in GateKind::ALL {
        let mut gate = Gate::open(
            format!("worker-{kind}"),
            sample_resource(kind),
            lineage("root-1", "worker-a", Some("lead-1")),
            "worker request",
            100,
            Some(500),
        );

        for decision in [DecisionKind::Approve, DecisionKind::Deny] {
            assert_eq!(
                gate.decide(1, worker("worker-a"), decision, 110, None),
                Err(GateError::Unauthorized {
                    actor: worker("worker-a"),
                    kind,
                })
            );
            assert_eq!(
                gate.decide(1, worker("worker-b"), decision, 110, None),
                Err(GateError::Unauthorized {
                    actor: worker("worker-b"),
                    kind,
                })
            );
        }

        // Another worker cannot withdraw worker-a's gate.
        assert_eq!(
            gate.decide(1, worker("worker-b"), DecisionKind::Withdraw, 110, None),
            Err(GateError::Unauthorized {
                actor: worker("worker-b"),
                kind,
            })
        );

        // Policy actor cannot bypass AutoApprovalPolicy via Gate::decide.
        let forged_policy = GateActor::Policy {
            rule_id: "forged".to_owned(),
        };
        assert_eq!(
            gate.decide(1, forged_policy.clone(), DecisionKind::Approve, 110, None),
            Err(GateError::Unauthorized {
                actor: forged_policy,
                kind,
            })
        );

        assert_eq!(gate.revision, 1);
        assert_eq!(gate.status, GateStatus::Pending);

        // Requester worker CAN withdraw its own gate.
        gate.decide(
            1,
            worker("worker-a"),
            DecisionKind::Withdraw,
            115,
            Some("no longer needed".to_owned()),
        )
        .unwrap();
        assert_eq!(gate.revision, 2);
        assert_eq!(gate.status, GateStatus::Withdrawn);
        assert_eq!(gate.history.len(), 1);
        assert_eq!(gate.history[0].actor, worker("worker-a"));
    }
}

#[test]
fn lead_can_decide_escalated_design_question_within_lineage_only() {
    let mut gate = Gate::open(
        "dq-1",
        sample_resource(GateKind::DesignQuestion),
        lineage("root-1", "worker-1", Some("lead-1")),
        "choose serialization format",
        100,
        Some(500),
    );

    // Lead cannot decide a DesignQuestion before it is escalated to the lead.
    assert_eq!(
        gate.decide(1, lead("lead-1"), DecisionKind::Approve, 110, None),
        Err(GateError::Unauthorized {
            actor: lead("lead-1"),
            kind: GateKind::DesignQuestion,
        })
    );

    // Escalate to lead.
    gate.escalate_to_lead(1, 120, Some("needs architecture call".to_owned()))
        .unwrap();
    assert_eq!(gate.revision, 2);
    assert_eq!(
        gate.status,
        GateStatus::EscalatedToLead {
            lead_chat_id: "lead-1".to_owned()
        }
    );

    // Double escalation to lead is rejected.
    assert!(matches!(
        gate.escalate_to_lead(2, 121, None),
        Err(GateError::InvalidEscalation(_))
    ));

    // Unrelated lead cannot decide.
    assert_eq!(
        gate.decide(2, lead("lead-2"), DecisionKind::Approve, 125, None),
        Err(GateError::Unauthorized {
            actor: lead("lead-2"),
            kind: GateKind::DesignQuestion,
        })
    );

    // Assigned lead cannot withdraw (only approve/deny).
    assert_eq!(
        gate.decide(2, lead("lead-1"), DecisionKind::Withdraw, 125, None),
        Err(GateError::Unauthorized {
            actor: lead("lead-1"),
            kind: GateKind::DesignQuestion,
        })
    );

    // Assigned lead approves the escalated DesignQuestion.
    gate.decide(
        2,
        lead("lead-1"),
        DecisionKind::Approve,
        130,
        Some("use deterministic binary format".to_owned()),
    )
    .unwrap();
    assert_eq!(gate.revision, 3);
    assert_eq!(gate.status, GateStatus::Approved);
    assert_eq!(gate.history.len(), 2);
    assert_eq!(gate.history[0].actor, worker("worker-1"));
    assert_eq!(gate.history[1].actor, lead("lead-1"));

    // Assigned lead can also deny an escalated DesignQuestion.
    let mut deny_gate = Gate::open(
        "dq-2",
        sample_resource(GateKind::DesignQuestion),
        lineage("root-1", "worker-1", Some("lead-1")),
        "skip tests?",
        100,
        None,
    );
    deny_gate.escalate_to_lead(1, 110, None).unwrap();
    deny_gate
        .decide(2, lead("lead-1"), DecisionKind::Deny, 120, Some("never".to_owned()))
        .unwrap();
    assert_eq!(deny_gate.status, GateStatus::Denied);
}

#[test]
fn lead_cannot_be_delegated_non_design_kinds_or_self_escalated_or_reparented() {
    for kind in [
        GateKind::Port,
        GateKind::Folder,
        GateKind::Bot,
        GateKind::KnowledgeProposal,
        GateKind::Grant,
    ] {
        let mut gate = Gate::open(
            format!("op-only-{kind}"),
            sample_resource(kind),
            lineage("root-1", "worker-1", Some("lead-1")),
            "operator-only request",
            100,
            Some(500),
        );
        assert!(matches!(
            gate.escalate_to_lead(1, 110, None),
            Err(GateError::InvalidEscalation(_))
        ));
        assert_eq!(
            gate.decide(1, lead("lead-1"), DecisionKind::Approve, 110, None),
            Err(GateError::Unauthorized {
                actor: lead("lead-1"),
                kind,
            })
        );
        assert_eq!(
            gate.escalate_to_operator(1, lead("lead-1"), 110, None),
            Err(GateError::Unauthorized {
                actor: lead("lead-1"),
                kind,
            })
        );
    }

    // Missing lead_chat_id fails closed.
    let mut no_lead = Gate::open(
        "dq-no-lead",
        sample_resource(GateKind::DesignQuestion),
        lineage("root-1", "worker-1", None),
        "question without lead",
        100,
        None,
    );
    assert!(matches!(
        no_lead.escalate_to_lead(1, 110, None),
        Err(GateError::InvalidEscalation(_))
    ));

    // Self-escalation (requester == lead) fails closed.
    let mut self_lead = Gate::open(
        "dq-self-lead",
        sample_resource(GateKind::DesignQuestion),
        lineage("root-1", "chat-1", Some("chat-1")),
        "self question",
        100,
        None,
    );
    assert!(matches!(
        self_lead.escalate_to_lead(1, 110, None),
        Err(GateError::InvalidEscalation(_))
    ));

    // Defense-in-depth: even if status were tampered to EscalatedToLead for self or reparented lead,
    // Gate::decide still rejects it.
    self_lead.status = GateStatus::EscalatedToLead {
        lead_chat_id: "chat-1".to_owned(),
    };
    assert_eq!(
        self_lead.decide(1, lead("chat-1"), DecisionKind::Approve, 120, None),
        Err(GateError::Unauthorized {
            actor: lead("chat-1"),
            kind: GateKind::DesignQuestion,
        })
    );

    let mut reparented = Gate::open(
        "dq-reparented",
        sample_resource(GateKind::DesignQuestion),
        lineage("root-1", "worker-1", Some("lead-1")),
        "reparented question",
        100,
        None,
    );
    reparented.escalate_to_lead(1, 110, None).unwrap();
    reparented.lineage.lead_chat_id = Some("lead-2".to_owned());
    assert_eq!(
        reparented.decide(2, lead("lead-1"), DecisionKind::Approve, 120, None),
        Err(GateError::Unauthorized {
            actor: lead("lead-1"),
            kind: GateKind::DesignQuestion,
        })
    );
}

#[test]
fn lead_to_operator_escalation_flow_transfers_authority_and_blocks_downgrade() {
    let mut gate = Gate::open(
        "dq-escalate",
        sample_resource(GateKind::DesignQuestion),
        lineage("root-1", "worker-1", Some("lead-1")),
        "change external API contract?",
        100,
        Some(1_000),
    );

    gate.escalate_to_lead(1, 110, Some("ask lead".to_owned())).unwrap();

    // Unrelated actors cannot escalate to operator.
    assert_eq!(
        gate.escalate_to_operator(2, worker("worker-2"), 115, None),
        Err(GateError::Unauthorized {
            actor: worker("worker-2"),
            kind: GateKind::DesignQuestion,
        })
    );
    assert_eq!(
        gate.escalate_to_operator(2, lead("lead-2"), 115, None),
        Err(GateError::Unauthorized {
            actor: lead("lead-2"),
            kind: GateKind::DesignQuestion,
        })
    );

    // Assigned lead escalates unresolved question to operator.
    gate.escalate_to_operator(
        2,
        lead("lead-1"),
        120,
        Some("outside lead mandate; needs operator preference".to_owned()),
    )
    .unwrap();
    assert_eq!(gate.revision, 3);
    assert_eq!(gate.status, GateStatus::EscalatedToOperator);

    // Cannot escalate to operator twice or downgrade back to lead.
    assert!(matches!(
        gate.escalate_to_operator(3, lead("lead-1"), 121, None),
        Err(GateError::InvalidEscalation(_))
    ));
    assert!(matches!(
        gate.escalate_to_lead(3, 121, None),
        Err(GateError::InvalidEscalation(_))
    ));

    // Lead can no longer decide once escalated to operator.
    assert_eq!(
        gate.decide(3, lead("lead-1"), DecisionKind::Approve, 125, None),
        Err(GateError::Unauthorized {
            actor: lead("lead-1"),
            kind: GateKind::DesignQuestion,
        })
    );

    // Operator decides and completes the audit trail.
    gate.decide(
        3,
        GateActor::Operator,
        DecisionKind::Approve,
        130,
        Some("keep backwards compatibility".to_owned()),
    )
    .unwrap();
    assert_eq!(gate.revision, 4);
    assert_eq!(gate.status, GateStatus::Approved);
    assert_eq!(gate.history.len(), 3);
    assert_eq!(gate.history[0].from, GateStatus::Pending);
    assert_eq!(
        gate.history[0].to,
        GateStatus::EscalatedToLead {
            lead_chat_id: "lead-1".to_owned()
        }
    );
    assert_eq!(gate.history[1].actor, lead("lead-1"));
    assert_eq!(gate.history[1].to, GateStatus::EscalatedToOperator);
    assert_eq!(gate.history[2].actor, GateActor::Operator);
    assert_eq!(gate.history[2].to, GateStatus::Approved);

    // Operator can also directly override a gate that is currently EscalatedToLead.
    let mut direct_override = Gate::open(
        "dq-override",
        sample_resource(GateKind::DesignQuestion),
        lineage("root-1", "worker-1", Some("lead-1")),
        "urgent question",
        100,
        None,
    );
    direct_override.escalate_to_lead(1, 110, None).unwrap();
    direct_override
        .decide(2, GateActor::Operator, DecisionKind::Deny, 115, None)
        .unwrap();
    assert_eq!(direct_override.status, GateStatus::Denied);
}

#[test]
fn expiry_rejects_late_transitions_and_sweep_expired_is_deterministic() {
    let mut gate = Gate::open(
        "exp-1",
        sample_resource(GateKind::Grant),
        lineage("root-1", "worker-1", None),
        "temporary access",
        100,
        Some(200),
    );

    assert!(!gate.is_expired(199));
    assert!(!gate.expire_if_due(199));
    assert_eq!(gate.status, GateStatus::Pending);
    assert_eq!(gate.revision, 1);

    // At exactly expires_at_unix, mutating transitions fail closed with Expired.
    assert!(gate.is_expired(200));
    assert_eq!(
        gate.decide(1, GateActor::Operator, DecisionKind::Approve, 200, None),
        Err(GateError::Expired)
    );
    assert_eq!(
        gate.escalate_to_operator(1, worker("worker-1"), 200, None),
        Err(GateError::Expired)
    );
    assert_eq!(
        gate.apply_policy(&AutoApprovalPolicy::new(), 200),
        Err(GateError::Expired)
    );
    // Gate was not silently mutated by rejected calls.
    assert_eq!(gate.status, GateStatus::Pending);
    assert_eq!(gate.revision, 1);

    // expire_if_due transitions once and is idempotent thereafter.
    assert!(gate.expire_if_due(200));
    assert_eq!(gate.status, GateStatus::Expired);
    assert_eq!(gate.revision, 2);
    assert_eq!(
        gate.history[0],
        TransitionRecord {
            revision: 2,
            at_unix: 200,
            actor: GateActor::Policy {
                rule_id: EXPIRY_RULE_ID.to_owned(),
            },
            from: GateStatus::Pending,
            to: GateStatus::Expired,
            note: None,
        }
    );
    assert!(!gate.expire_if_due(250));
    assert_eq!(gate.revision, 2);

    // Registry sweep_expired expires only due non-terminal gates in GateId order.
    let mut registry = GateRegistry::new();
    registry.insert(Gate::open(
        "g-c",
        sample_resource(GateKind::Port),
        lineage("r", "w", None),
        "due at 300",
        100,
        Some(300),
    ));
    registry.insert(Gate::open(
        "g-a",
        sample_resource(GateKind::Bot),
        lineage("r", "w", None),
        "due at 250",
        100,
        Some(250),
    ));
    registry.insert(Gate::open(
        "g-b",
        sample_resource(GateKind::Folder),
        lineage("r", "w", None),
        "never expires",
        100,
        None,
    ));
    let mut already_approved = Gate::open(
        "g-d",
        sample_resource(GateKind::Grant),
        lineage("r", "w", None),
        "approved before expiry",
        100,
        Some(200),
    );
    already_approved
        .decide(1, GateActor::Operator, DecisionKind::Approve, 150, None)
        .unwrap();
    registry.insert(already_approved);

    let expired = registry.sweep_expired(300);
    assert_eq!(expired, vec![GateId::new("g-a"), GateId::new("g-c")]);
    assert_eq!(registry.get(&GateId::new("g-a")).unwrap().status, GateStatus::Expired);
    assert_eq!(registry.get(&GateId::new("g-c")).unwrap().status, GateStatus::Expired);
    assert_eq!(registry.get(&GateId::new("g-b")).unwrap().status, GateStatus::Pending);
    assert_eq!(registry.get(&GateId::new("g-d")).unwrap().status, GateStatus::Approved);
    assert!(registry.sweep_expired(301).is_empty());
}

#[test]
fn registry_queries_are_deterministic_and_report_not_found() {
    let mut registry = GateRegistry::new();
    assert!(registry.is_empty());

    assert_eq!(
        registry.decide(
            &GateId::new("missing"),
            1,
            GateActor::Operator,
            DecisionKind::Approve,
            100,
            None,
        ),
        Err(GateError::NotFound)
    );
    assert_eq!(
        registry.escalate_to_lead(&GateId::new("missing"), 1, 100, None),
        Err(GateError::NotFound)
    );
    assert_eq!(
        registry.escalate_to_operator(&GateId::new("missing"), 1, GateActor::Operator, 100, None),
        Err(GateError::NotFound)
    );
    assert_eq!(
        registry.apply_policy(&GateId::new("missing"), &AutoApprovalPolicy::new(), 100),
        Err(GateError::NotFound)
    );

    // Insert out of chronological and lexical order.
    registry.insert(Gate::open(
        "g-3",
        sample_resource(GateKind::Port),
        lineage("root-1", "w-1", Some("lead-1")),
        "port 3000",
        200,
        None,
    ));
    registry.insert(Gate::open(
        "g-2",
        sample_resource(GateKind::DesignQuestion),
        lineage("root-1", "w-1", Some("lead-1")),
        "design b",
        100,
        None,
    ));
    registry.insert(Gate::open(
        "g-1",
        sample_resource(GateKind::DesignQuestion),
        lineage("root-1", "w-2", Some("lead-2")),
        "design a",
        100,
        None,
    ));
    registry.insert(Gate::open(
        "g-4",
        sample_resource(GateKind::KnowledgeProposal),
        lineage("root-1", "w-1", None),
        "note",
        150,
        None,
    ));

    // Escalate g-2 to lead-1 and g-1 to lead-2.
    registry.escalate_to_lead(&GateId::new("g-2"), 1, 105, None).unwrap();
    registry.escalate_to_lead(&GateId::new("g-1"), 1, 106, None).unwrap();

    fn ids(gates: Vec<&Gate>) -> Vec<&str> {
        gates.into_iter().map(|g| g.id.as_str()).collect()
    }

    assert_eq!(ids(registry.pending()), vec!["g-1", "g-2", "g-4", "g-3"]);
    assert_eq!(ids(registry.pending_for_lead("lead-1")), vec!["g-2"]);
    assert_eq!(ids(registry.pending_for_lead("lead-2")), vec!["g-1"]);
    assert!(registry.pending_for_lead("lead-3").is_empty());
    assert_eq!(ids(registry.pending_for_operator()), vec!["g-4", "g-3"]);
    assert_eq!(
        ids(registry.pending_by_kind(GateKind::DesignQuestion)),
        vec!["g-1", "g-2"]
    );
    assert_eq!(ids(registry.pending_by_kind(GateKind::Port)), vec!["g-3"]);

    // Escalating g-2 from lead-1 to operator moves it into pending_for_operator.
    registry
        .escalate_to_operator(&GateId::new("g-2"), 2, lead("lead-1"), 110, None)
        .unwrap();
    assert!(registry.pending_for_lead("lead-1").is_empty());
    assert_eq!(ids(registry.pending_for_operator()), vec!["g-2", "g-4", "g-3"]);

    // Deciding g-4 removes it from pending views.
    registry
        .decide(
            &GateId::new("g-4"),
            1,
            GateActor::Operator,
            DecisionKind::Approve,
            160,
            None,
        )
        .unwrap();
    assert_eq!(ids(registry.pending()), vec!["g-1", "g-2", "g-3"]);
    assert_eq!(ids(registry.pending_for_operator()), vec!["g-2", "g-3"]);
    assert_eq!(registry.len(), 4);
}

#[test]
fn auto_approval_policy_matches_typed_resources_never_prose_and_guards_privileged_kinds() {
    // Empty policy never approves.
    let empty = AutoApprovalPolicy::new();
    let mut port_gate = Gate::open(
        "p-1",
        GateResource::Port {
            host: "127.0.0.1".to_owned(),
            port: 8080,
        },
        lineage("root-dev", "worker-1", None),
        "arbitrary display prose",
        100,
        Some(500),
    );
    assert_eq!(port_gate.apply_policy(&empty, 110), Ok(None));
    assert_eq!(port_gate.status, GateStatus::Pending);

    let policy = AutoApprovalPolicy::new()
        // Blank rule_id fails closed.
        .with_rule(AutoApprovalRule::new("   ", GateKind::Port))
        // Privileged kinds WITHOUT allow_privileged NEVER match, even with a typed matcher.
        .with_rule(
            AutoApprovalRule::new("grant-no-opt-in", GateKind::Grant)
                .with_root_chat_id("root-dev")
                .with_resource_matchers([ResourceMatcher::GrantExact {
                    capability: "google_doc:read".to_owned(),
                    target: "doc-123".to_owned(),
                }]),
        )
        .with_rule(
            AutoApprovalRule::new("folder-no-opt-in", GateKind::Folder)
                .with_root_chat_id("root-dev")
                .with_resource_matchers([ResourceMatcher::FolderUnder {
                    canonical_root: "/tmp/sandbox".to_owned(),
                }]),
        )
        // Privileged kind WITH allow_privileged but WITHOUT a typed ResourceMatcher STILL fails closed
        // (even if root_chat_id + allowed_requesters are set).
        .with_rule(
            AutoApprovalRule::new("grant-missing-resource-matcher", GateKind::Grant)
                .with_root_chat_id("root-dev")
                .with_allowed_requesters(["worker-trusted"])
                .allow_privileged(),
        )
        // Privileged Folder WITH explicit opt-in AND typed canonical path matcher.
        .with_rule(
            AutoApprovalRule::new("folder-scoped-opt-in", GateKind::Folder)
                .with_root_chat_id("root-dev")
                .with_allowed_requesters(["worker-trusted"])
                .with_resource_matchers([ResourceMatcher::FolderUnder {
                    canonical_root: "/tmp/sandbox".to_owned(),
                }])
                .allow_privileged()
                .with_note("pre-approved sandbox folder"),
        )
        // Privileged Grant WITH explicit opt-in AND exact typed capability+target matcher.
        .with_rule(
            AutoApprovalRule::new("grant-exact-opt-in", GateKind::Grant)
                .with_root_chat_id("root-dev")
                .with_allowed_requesters(["worker-trusted"])
                .with_resource_matchers([ResourceMatcher::GrantExact {
                    capability: "google_doc:read".to_owned(),
                    target: "doc-allowed".to_owned(),
                }])
                .allow_privileged(),
        )
        // Typed loopback port range rule beats broader root rule deterministically.
        .with_rule(
            AutoApprovalRule::new("dev-loopback-port", GateKind::Port)
                .with_root_chat_id("root-dev")
                .with_resource_matchers([ResourceMatcher::Port {
                    host: "127.0.0.1".to_owned(),
                    min_port: 8000,
                    max_port: 8999,
                }])
                .with_note("loopback dev port"),
        )
        .with_rule(AutoApprovalRule::new("dev-any-port", GateKind::Port).with_root_chat_id("root-dev"));

    // First matching rule ("dev-loopback-port") wins over "dev-any-port".
    assert_eq!(
        port_gate.apply_policy(&policy, 115),
        Ok(Some("dev-loopback-port".to_owned()))
    );
    assert_eq!(port_gate.status, GateStatus::Approved);
    assert_eq!(port_gate.revision, 2);
    assert_eq!(
        port_gate.history[0],
        TransitionRecord {
            revision: 2,
            at_unix: 115,
            actor: GateActor::Policy {
                rule_id: "dev-loopback-port".to_owned(),
            },
            from: GateStatus::Pending,
            to: GateStatus::Approved,
            note: Some("loopback dev port".to_owned()),
        }
    );

    // Grant targeting a different document is NOT auto-approved even if summary spoofs allowed text.
    let mut spoofed_grant = Gate::open(
        "gr-spoof",
        GateResource::Grant {
            capability: "google_doc:read".to_owned(),
            target: "doc-secret".to_owned(),
        },
        lineage("root-dev", "worker-trusted", None),
        "google_doc:read doc-allowed /tmp/sandbox/ok",
        100,
        None,
    );
    assert_eq!(spoofed_grant.apply_policy(&policy, 115), Ok(None));
    assert_eq!(spoofed_grant.status, GateStatus::Pending);

    // Exact typed Grant matches when explicitly opted in.
    let mut exact_grant = Gate::open(
        "gr-exact",
        GateResource::Grant {
            capability: "google_doc:read".to_owned(),
            target: "doc-allowed".to_owned(),
        },
        lineage("root-dev", "worker-trusted", None),
        "human summary can say anything",
        100,
        None,
    );
    assert_eq!(
        exact_grant.apply_policy(&policy, 115),
        Ok(Some("grant-exact-opt-in".to_owned()))
    );

    // Folder containment rejects sibling prefix, traversal, relative, trailing slash, root, and spoofed prose.
    for bad_path in [
        "/tmp/sandbox-evil",
        "/tmp/sandbox/../etc/passwd",
        "/tmp/sandbox/./a",
        "/tmp/sandbox//a",
        "/tmp/sandbox/",
        "tmp/sandbox/a",
        "/",
        "/etc/passwd",
        "/tmp/sandbox/a\\b",
        "/tmp/sandbox/a\0b",
    ] {
        let mut bad_folder = Gate::open(
            "f-bad",
            GateResource::Folder {
                canonical_path: bad_path.to_owned(),
            },
            lineage("root-dev", "worker-trusted", None),
            "/tmp/sandbox/safe-looking-summary",
            100,
            None,
        );
        assert_eq!(
            bad_folder.apply_policy(&policy, 115),
            Ok(None),
            "path {bad_path:?} must be rejected"
        );
    }

    // Valid descendant canonical path matches for trusted requester, rejected for untrusted requester.
    let mut untrusted_folder = Gate::open(
        "f-untrusted",
        GateResource::Folder {
            canonical_path: "/tmp/sandbox/a".to_owned(),
        },
        lineage("root-dev", "worker-other", None),
        "untrusted",
        100,
        None,
    );
    assert_eq!(untrusted_folder.apply_policy(&policy, 115), Ok(None));

    let mut trusted_folder = Gate::open(
        "f-trusted",
        GateResource::Folder {
            canonical_path: "/tmp/sandbox/a".to_owned(),
        },
        lineage("root-dev", "worker-trusted", None),
        "display text irrelevant to policy",
        100,
        None,
    );
    assert_eq!(
        trusted_folder.apply_policy(&policy, 115),
        Ok(Some("folder-scoped-opt-in".to_owned()))
    );
    assert_eq!(trusted_folder.status, GateStatus::Approved);

    // Root "/" can NEVER be used as a FolderUnder root.
    let root_folder_policy = AutoApprovalPolicy::new().with_rule(
        AutoApprovalRule::new("bad-root", GateKind::Folder)
            .with_resource_matchers([ResourceMatcher::FolderUnder {
                canonical_root: "/".to_owned(),
            }])
            .allow_privileged(),
    );
    let mut any_folder = Gate::open(
        "f-root-check",
        GateResource::Folder {
            canonical_path: "/etc/hosts".to_owned(),
        },
        lineage("r", "w", None),
        "hosts",
        100,
        None,
    );
    assert_eq!(any_folder.apply_policy(&root_folder_policy, 115), Ok(None));

    // KnowledgeFolder matcher enforces logical path boundaries without traversal or sibling-prefix bypasses.
    let knowledge_policy = AutoApprovalPolicy::new().with_rule(
        AutoApprovalRule::new("docs-only", GateKind::KnowledgeProposal).with_resource_matchers([
            ResourceMatcher::KnowledgeFolder {
                folder_root: "docs/team".to_owned(),
            },
        ]),
    );
    for (folder, expected) in [
        ("docs/team", Some("docs-only")),
        ("docs/team/sub", Some("docs-only")),
        ("docs/team-evil", None),
        ("docs/team/../secrets", None),
        ("/docs/team", None),
    ] {
        let mut kg = Gate::open(
            "k-1",
            GateResource::KnowledgeProposal {
                folder: folder.to_owned(),
            },
            lineage("r", "w", None),
            "docs/team/spoofed",
            100,
            None,
        );
        assert_eq!(
            kg.apply_policy(&knowledge_policy, 115),
            Ok(expected.map(str::to_owned)),
            "folder {folder:?}"
        );
    }

    // Tampered gate with mismatched kind vs resource fails closed in policy evaluation.
    let mut tampered = Gate::open(
        "tampered",
        GateResource::Grant {
            capability: "vault:admin".to_owned(),
            target: "*".to_owned(),
        },
        lineage("root-dev", "worker-1", None),
        "spoofed",
        100,
        None,
    );
    tampered.kind = GateKind::Port;
    assert_eq!(tampered.apply_policy(&policy, 115), Ok(None));

    // Escalated gates are never silently auto-approved by policy.
    let dq_policy = AutoApprovalPolicy::new().with_rule(
        AutoApprovalRule::new("dq-auto", GateKind::DesignQuestion).with_resource_matchers([
            ResourceMatcher::DesignTopic {
                topic: "serialization".to_owned(),
            },
        ]),
    );
    let mut escalated_dq = Gate::open(
        "dq-esc",
        sample_resource(GateKind::DesignQuestion),
        lineage("r", "w", Some("lead-1")),
        "question",
        100,
        None,
    );
    escalated_dq.escalate_to_lead(1, 105, None).unwrap();
    assert_eq!(escalated_dq.apply_policy(&dq_policy, 110), Ok(None));
    assert!(matches!(escalated_dq.status, GateStatus::EscalatedToLead { .. }));
}

#[test]
fn vault_unlock_gate_is_never_auto_approved_or_lead_escalated() {
    let policy = AutoApprovalPolicy::new()
        .with_rule(AutoApprovalRule::new("any-grant-no-matcher", GateKind::Grant).allow_privileged())
        .with_rule(
            AutoApprovalRule::new("grant-exact-vault", GateKind::Grant)
                .allow_privileged()
                .with_resource_matchers([ResourceMatcher::GrantExact {
                    capability: "vault_unlock:standard".to_owned(),
                    target: "github-token".to_owned(),
                }]),
        );

    for (id, tier, secret) in [
        ("v-std", "standard", Some("github-token".to_owned())),
        ("v-grd", "guarded", None),
    ] {
        let mut gate = Gate::open(
            id,
            GateResource::VaultUnlock {
                tier: tier.to_owned(),
                secret,
            },
            lineage("root-1", "worker-1", Some("lead-1")),
            "Vault unlock",
            100,
            None,
        );
        assert_eq!(gate.kind, GateKind::Grant);
        assert!(!gate.resource.allows_auto_approval());
        assert_eq!(gate.apply_policy(&policy, 110), Ok(None));
        assert_eq!(gate.status, GateStatus::Pending);
        assert!(matches!(
            gate.escalate_to_lead(1, 110, None),
            Err(GateError::InvalidEscalation(_))
        ));
        assert_eq!(
            gate.decide(1, GateActor::Operator, DecisionKind::Approve, 120, None),
            Ok(())
        );
        assert_eq!(gate.status, GateStatus::Approved);
    }
}

#[cfg(feature = "serde")]
mod serde_roundtrip {
    use super::*;
    use serde::{
        Deserialize, Serialize,
        de::{self, IntoDeserializer, Visitor},
        ser,
    };

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Value {
        Null,
        Bool(bool),
        U64(u64),
        Str(String),
        Seq(Vec<Value>),
        Map(Vec<(Value, Value)>),
    }

    #[derive(Debug)]
    struct SerdeErr(String);

    impl fmt::Display for SerdeErr {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(&self.0)
        }
    }

    impl std::error::Error for SerdeErr {}
    impl ser::Error for SerdeErr {
        fn custom<T: fmt::Display>(msg: T) -> Self {
            Self(msg.to_string())
        }
    }
    impl de::Error for SerdeErr {
        fn custom<T: fmt::Display>(msg: T) -> Self {
            Self(msg.to_string())
        }
    }

    struct ValueSerializer;

    impl ser::Serializer for ValueSerializer {
        type Ok = Value;
        type Error = SerdeErr;
        type SerializeSeq = SeqSer;
        type SerializeTuple = SeqSer;
        type SerializeTupleStruct = SeqSer;
        type SerializeTupleVariant = VariantSeqSer;
        type SerializeMap = MapSer;
        type SerializeStruct = StructSer;
        type SerializeStructVariant = VariantStructSer;

        fn serialize_bool(self, v: bool) -> Result<Value, SerdeErr> {
            Ok(Value::Bool(v))
        }
        fn serialize_i8(self, v: i8) -> Result<Value, SerdeErr> {
            Ok(Value::U64(v as u64))
        }
        fn serialize_i16(self, v: i16) -> Result<Value, SerdeErr> {
            Ok(Value::U64(v as u64))
        }
        fn serialize_i32(self, v: i32) -> Result<Value, SerdeErr> {
            Ok(Value::U64(v as u64))
        }
        fn serialize_i64(self, v: i64) -> Result<Value, SerdeErr> {
            Ok(Value::U64(v as u64))
        }
        fn serialize_u8(self, v: u8) -> Result<Value, SerdeErr> {
            Ok(Value::U64(u64::from(v)))
        }
        fn serialize_u16(self, v: u16) -> Result<Value, SerdeErr> {
            Ok(Value::U64(u64::from(v)))
        }
        fn serialize_u32(self, v: u32) -> Result<Value, SerdeErr> {
            Ok(Value::U64(u64::from(v)))
        }
        fn serialize_u64(self, v: u64) -> Result<Value, SerdeErr> {
            Ok(Value::U64(v))
        }
        fn serialize_f32(self, _: f32) -> Result<Value, SerdeErr> {
            Err(SerdeErr("unsupported f32".into()))
        }
        fn serialize_f64(self, _: f64) -> Result<Value, SerdeErr> {
            Err(SerdeErr("unsupported f64".into()))
        }
        fn serialize_char(self, v: char) -> Result<Value, SerdeErr> {
            Ok(Value::Str(v.to_string()))
        }
        fn serialize_str(self, v: &str) -> Result<Value, SerdeErr> {
            Ok(Value::Str(v.to_owned()))
        }
        fn serialize_bytes(self, _: &[u8]) -> Result<Value, SerdeErr> {
            Err(SerdeErr("unsupported bytes".into()))
        }
        fn serialize_none(self) -> Result<Value, SerdeErr> {
            Ok(Value::Null)
        }
        fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<Value, SerdeErr> {
            value.serialize(self)
        }
        fn serialize_unit(self) -> Result<Value, SerdeErr> {
            Ok(Value::Null)
        }
        fn serialize_unit_struct(self, _: &'static str) -> Result<Value, SerdeErr> {
            Ok(Value::Null)
        }
        fn serialize_unit_variant(self, _: &'static str, _: u32, variant: &'static str) -> Result<Value, SerdeErr> {
            Ok(Value::Str(variant.to_owned()))
        }
        fn serialize_newtype_struct<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            value: &T,
        ) -> Result<Value, SerdeErr> {
            value.serialize(self)
        }
        fn serialize_newtype_variant<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            _: u32,
            variant: &'static str,
            value: &T,
        ) -> Result<Value, SerdeErr> {
            Ok(Value::Map(vec![(
                Value::Str(variant.to_owned()),
                value.serialize(ValueSerializer)?,
            )]))
        }
        fn serialize_seq(self, _: Option<usize>) -> Result<SeqSer, SerdeErr> {
            Ok(SeqSer(Vec::new()))
        }
        fn serialize_tuple(self, _: usize) -> Result<SeqSer, SerdeErr> {
            Ok(SeqSer(Vec::new()))
        }
        fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<SeqSer, SerdeErr> {
            Ok(SeqSer(Vec::new()))
        }
        fn serialize_tuple_variant(
            self,
            _: &'static str,
            _: u32,
            variant: &'static str,
            _: usize,
        ) -> Result<VariantSeqSer, SerdeErr> {
            Ok(VariantSeqSer {
                variant,
                items: Vec::new(),
            })
        }
        fn serialize_map(self, _: Option<usize>) -> Result<MapSer, SerdeErr> {
            Ok(MapSer {
                entries: Vec::new(),
                next_key: None,
            })
        }
        fn serialize_struct(self, _: &'static str, _: usize) -> Result<StructSer, SerdeErr> {
            Ok(StructSer(Vec::new()))
        }
        fn serialize_struct_variant(
            self,
            _: &'static str,
            _: u32,
            variant: &'static str,
            _: usize,
        ) -> Result<VariantStructSer, SerdeErr> {
            Ok(VariantStructSer {
                variant,
                fields: Vec::new(),
            })
        }
    }

    struct SeqSer(Vec<Value>);
    impl ser::SerializeSeq for SeqSer {
        type Ok = Value;
        type Error = SerdeErr;
        fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), SerdeErr> {
            self.0.push(value.serialize(ValueSerializer)?);
            Ok(())
        }
        fn end(self) -> Result<Value, SerdeErr> {
            Ok(Value::Seq(self.0))
        }
    }
    impl ser::SerializeTuple for SeqSer {
        type Ok = Value;
        type Error = SerdeErr;
        fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), SerdeErr> {
            self.0.push(value.serialize(ValueSerializer)?);
            Ok(())
        }
        fn end(self) -> Result<Value, SerdeErr> {
            Ok(Value::Seq(self.0))
        }
    }
    impl ser::SerializeTupleStruct for SeqSer {
        type Ok = Value;
        type Error = SerdeErr;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), SerdeErr> {
            self.0.push(value.serialize(ValueSerializer)?);
            Ok(())
        }
        fn end(self) -> Result<Value, SerdeErr> {
            Ok(Value::Seq(self.0))
        }
    }

    struct VariantSeqSer {
        variant: &'static str,
        items: Vec<Value>,
    }
    impl ser::SerializeTupleVariant for VariantSeqSer {
        type Ok = Value;
        type Error = SerdeErr;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), SerdeErr> {
            self.items.push(value.serialize(ValueSerializer)?);
            Ok(())
        }
        fn end(self) -> Result<Value, SerdeErr> {
            Ok(Value::Map(vec![(
                Value::Str(self.variant.to_owned()),
                Value::Seq(self.items),
            )]))
        }
    }

    struct MapSer {
        entries: Vec<(Value, Value)>,
        next_key: Option<Value>,
    }
    impl ser::SerializeMap for MapSer {
        type Ok = Value;
        type Error = SerdeErr;
        fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<(), SerdeErr> {
            self.next_key = Some(key.serialize(ValueSerializer)?);
            Ok(())
        }
        fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), SerdeErr> {
            let key = self.next_key.take().ok_or_else(|| SerdeErr("missing key".into()))?;
            self.entries.push((key, value.serialize(ValueSerializer)?));
            Ok(())
        }
        fn end(self) -> Result<Value, SerdeErr> {
            Ok(Value::Map(self.entries))
        }
    }

    struct StructSer(Vec<(Value, Value)>);
    impl ser::SerializeStruct for StructSer {
        type Ok = Value;
        type Error = SerdeErr;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, key: &'static str, value: &T) -> Result<(), SerdeErr> {
            self.0
                .push((Value::Str(key.to_owned()), value.serialize(ValueSerializer)?));
            Ok(())
        }
        fn end(self) -> Result<Value, SerdeErr> {
            Ok(Value::Map(self.0))
        }
    }

    struct VariantStructSer {
        variant: &'static str,
        fields: Vec<(Value, Value)>,
    }
    impl ser::SerializeStructVariant for VariantStructSer {
        type Ok = Value;
        type Error = SerdeErr;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, key: &'static str, value: &T) -> Result<(), SerdeErr> {
            self.fields
                .push((Value::Str(key.to_owned()), value.serialize(ValueSerializer)?));
            Ok(())
        }
        fn end(self) -> Result<Value, SerdeErr> {
            Ok(Value::Map(vec![(
                Value::Str(self.variant.to_owned()),
                Value::Map(self.fields),
            )]))
        }
    }

    impl<'de> de::Deserializer<'de> for Value {
        type Error = SerdeErr;

        fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerdeErr> {
            match self {
                Value::Null => visitor.visit_unit(),
                Value::Bool(b) => visitor.visit_bool(b),
                Value::U64(n) => visitor.visit_u64(n),
                Value::Str(s) => visitor.visit_string(s),
                Value::Seq(items) => visitor.visit_seq(de::value::SeqDeserializer::new(items.into_iter())),
                Value::Map(entries) => visitor.visit_map(de::value::MapDeserializer::new(entries.into_iter())),
            }
        }

        fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerdeErr> {
            match self {
                Value::Null => visitor.visit_none(),
                other => visitor.visit_some(other),
            }
        }

        fn deserialize_newtype_struct<V: Visitor<'de>>(
            self,
            _: &'static str,
            visitor: V,
        ) -> Result<V::Value, SerdeErr> {
            visitor.visit_newtype_struct(self)
        }

        fn deserialize_enum<V: Visitor<'de>>(
            self,
            _: &'static str,
            _: &'static [&'static str],
            visitor: V,
        ) -> Result<V::Value, SerdeErr> {
            match self {
                Value::Str(variant) => visitor.visit_enum(variant.into_deserializer()),
                Value::Map(mut entries) if entries.len() == 1 => {
                    let (key, val) = entries.remove(0);
                    let Value::Str(variant) = key else {
                        return Err(SerdeErr("expected string enum key".into()));
                    };
                    visitor.visit_enum(EnumDe { variant, value: val })
                }
                other => Err(SerdeErr(format!("unexpected enum value: {other:?}"))),
            }
        }

        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string bytes
            byte_buf unit unit_struct seq tuple tuple_struct map struct identifier
            ignored_any
        }
    }

    impl<'de> IntoDeserializer<'de, SerdeErr> for Value {
        type Deserializer = Self;
        fn into_deserializer(self) -> Self::Deserializer {
            self
        }
    }

    struct EnumDe {
        variant: String,
        value: Value,
    }
    impl<'de> de::EnumAccess<'de> for EnumDe {
        type Error = SerdeErr;
        type Variant = VariantDe;
        fn variant_seed<V: de::DeserializeSeed<'de>>(self, seed: V) -> Result<(V::Value, VariantDe), SerdeErr> {
            let v = seed.deserialize(self.variant.into_deserializer())?;
            Ok((v, VariantDe(self.value)))
        }
    }

    struct VariantDe(Value);
    impl<'de> de::VariantAccess<'de> for VariantDe {
        type Error = SerdeErr;
        fn unit_variant(self) -> Result<(), SerdeErr> {
            Err(SerdeErr("expected payload variant".into()))
        }
        fn newtype_variant_seed<T: de::DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value, SerdeErr> {
            seed.deserialize(self.0)
        }
        fn tuple_variant<V: Visitor<'de>>(self, _: usize, visitor: V) -> Result<V::Value, SerdeErr> {
            de::Deserializer::deserialize_seq(self.0, visitor)
        }
        fn struct_variant<V: Visitor<'de>>(self, _: &'static [&'static str], visitor: V) -> Result<V::Value, SerdeErr> {
            de::Deserializer::deserialize_map(self.0, visitor)
        }
    }

    fn roundtrip<T>(value: &T) -> T
    where
        T: Serialize + for<'de> Deserialize<'de>,
    {
        let encoded = value.serialize(ValueSerializer).expect("serialize");
        T::deserialize(encoded).expect("deserialize")
    }

    #[test]
    fn gate_registry_policy_and_errors_roundtrip_via_serde() {
        let mut registry = GateRegistry::new();

        let mut dq = Gate::open(
            "dq-serde",
            sample_resource(GateKind::DesignQuestion),
            lineage("root-1", "worker-1", Some("lead-1")),
            "pick persistence format",
            1_000,
            Some(2_000),
        );
        dq.escalate_to_lead(1, 1_010, Some("ask lead".to_owned())).unwrap();
        dq.escalate_to_operator(2, lead("lead-1"), 1_020, Some("ask operator".to_owned()))
            .unwrap();
        dq.decide(
            3,
            GateActor::Operator,
            DecisionKind::Approve,
            1_030,
            Some("approved".to_owned()),
        )
        .unwrap();
        registry.insert(dq);

        let mut auto = Gate::open(
            "port-serde",
            GateResource::Port {
                host: "127.0.0.1".to_owned(),
                port: 9000,
            },
            lineage("root-1", "worker-2", None),
            "127.0.0.1:9000",
            1_005,
            None,
        );
        let policy = AutoApprovalPolicy::new()
            .with_rule(
                AutoApprovalRule::new("loopback", GateKind::Port)
                    .with_root_chat_id("root-1")
                    .with_resource_matchers([ResourceMatcher::Port {
                        host: "127.0.0.1".to_owned(),
                        min_port: 8000,
                        max_port: 9999,
                    }])
                    .with_note("loopback ok"),
            )
            .with_rule(
                AutoApprovalRule::new("sandbox-folder", GateKind::Folder)
                    .with_allowed_requesters(["worker-2"])
                    .with_resource_matchers([ResourceMatcher::FolderUnder {
                        canonical_root: "/tmp/sandbox".to_owned(),
                    }])
                    .allow_privileged(),
            )
            .with_rule(
                AutoApprovalRule::new("bot-reviewer", GateKind::Bot).with_resource_matchers([
                    ResourceMatcher::BotRole {
                        role: "reviewer".to_owned(),
                    },
                ]),
            )
            .with_rule(
                AutoApprovalRule::new("docs-folder", GateKind::KnowledgeProposal).with_resource_matchers([
                    ResourceMatcher::KnowledgeFolder {
                        folder_root: "docs".to_owned(),
                    },
                ]),
            )
            .with_rule(
                AutoApprovalRule::new("grant-doc", GateKind::Grant)
                    .with_resource_matchers([ResourceMatcher::GrantExact {
                        capability: "google_doc:read".to_owned(),
                        target: "doc-1".to_owned(),
                    }])
                    .allow_privileged(),
            )
            .with_rule(
                AutoApprovalRule::new("design-topic", GateKind::DesignQuestion).with_resource_matchers([
                    ResourceMatcher::DesignTopic {
                        topic: "serialization".to_owned(),
                    },
                ]),
            );
        assert_eq!(auto.apply_policy(&policy, 1_006), Ok(Some("loopback".to_owned())));
        registry.insert(auto);

        let mut expired = Gate::open(
            "grant-serde",
            sample_resource(GateKind::Grant),
            lineage("root-1", "worker-3", None),
            "vault:read",
            1_000,
            Some(1_050),
        );
        assert!(expired.expire_if_due(1_050));
        registry.insert(expired);

        assert_eq!(roundtrip(&registry), registry);
        assert_eq!(roundtrip(&policy), policy);

        for kind in GateKind::ALL {
            let resource = sample_resource(kind);
            assert_eq!(roundtrip(&resource), resource);
        }
        let vault = GateResource::VaultUnlock {
            tier: "standard".to_owned(),
            secret: Some("github-token".to_owned()),
        };
        assert_eq!(roundtrip(&vault), vault);

        for decision in [DecisionKind::Approve, DecisionKind::Deny, DecisionKind::Withdraw] {
            assert_eq!(roundtrip(&decision), decision);
        }

        let errors = [
            GateError::StaleRevision { expected: 3, got: 1 },
            GateError::AlreadyTerminal(GateStatus::Withdrawn),
            GateError::Unauthorized {
                actor: worker("worker-1"),
                kind: GateKind::Grant,
            },
            GateError::InvalidEscalation("operator-only".to_owned()),
            GateError::NotFound,
            GateError::Expired,
        ];
        for err in errors {
            assert_eq!(roundtrip(&err), err);
        }
    }
}
