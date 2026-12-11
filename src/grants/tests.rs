use super::*;
use crate::State;
use control_google::{DocumentId, SpreadsheetId};
use control_grants::{Asked, RequestId};

const DOC: &str = "1AbCdEfGhIjKlMnOpQrStUvWxYz0123456789_-abcd";

fn doc(mode: Mode) -> Access {
    Access::Google {
        file: FileId::Document(DocumentId::try_from(DOC).unwrap()),
        mode,
    }
}
fn chat_of(state: &mut State) -> String {
    let created = crate::chat::tool(state, "control_chat_create", &json!({})).unwrap();
    created["id"].as_str().unwrap().to_owned()
}
fn ask(state: &mut State, chat: &str, access: Access, id: &str) -> Asked {
    state
        .grants
        .ask(&Chat(chat.into()), access, RequestId(id.into()), UnixSeconds(1))
        .unwrap()
}

#[test]
fn a_request_is_shown_to_every_client_and_approval_is_the_grant() {
    let mut state = State::default();
    let chat = chat_of(&mut state);
    assert_eq!(
        ask(&mut state, &chat, doc(Mode::ReadWrite), "g-1"),
        Asked::Requested(RequestId("g-1".into()))
    );

    let view = crate::chat::detail(&state, &chat).unwrap();
    assert_eq!(
        view["pending_grants"],
        json!([{"request_id":"g-1","chat_id":chat,"kind":"Google Doc","subject":DOC,"detail":"read-write","asked":1}])
    );
    let listed = crate::chat::pending_requests(&state);
    assert_eq!(listed[0]["pending_grants"][0]["request_id"], "g-1");
    // Clients read it generically.
    let pending = control_client::operator::pending(&listed[0]);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].kind, control_client::operator::Kind::Grant);
    assert_eq!(
        pending[0].heading,
        format!("Google Doc request · {DOC} · read-write ({chat})")
    );
    assert_eq!(
        control_client::operator::reply(&pending[0], "allow"),
        Ok(control_client::operator::Command::Send("/grant allow g-1".into()))
    );
    let panel = crate::pages::grant_requests(&view["pending_grants"].as_array().unwrap().clone(), &chat);
    assert!(panel.contains("value='/grant allow g-1'"), "{panel}");

    assert_eq!(
        state.grants.granted(&Chat(chat.clone())).count(),
        0,
        "asking grants nothing"
    );
    crate::chat::send(&mut state, &chat, "/grant allow g-1", "discord").unwrap();
    assert_eq!(
        state.grants.granted(&Chat(chat.clone())).collect::<Vec<_>>(),
        [&doc(Mode::ReadWrite)]
    );
    assert!(crate::chat::send(&mut state, &chat, "/grant allow g-1", "discord").is_err());
    let view = crate::chat::detail(&state, &chat).unwrap();
    assert_eq!(view["pending_grants"], json!([]));
}

#[test]
fn another_team_cannot_decide_and_denial_grants_nothing() {
    let mut state = State::default();
    let (asking, other) = (chat_of(&mut state), chat_of(&mut state));
    ask(&mut state, &asking, doc(Mode::Read), "g-1");
    assert!(crate::chat::send(&mut state, &other, "/grant allow g-1", "discord").is_err());
    assert!(crate::chat::send(&mut state, &asking, "/grant maybe g-1", "discord").is_err());
    crate::chat::send(&mut state, &asking, "/grant deny g-1", "discord").unwrap();
    assert_eq!(state.grants.granted(&Chat(asking.clone())).count(), 0);
    assert_eq!(state.grants.granted(&Chat(other)).count(), 0);
}

#[test]
fn a_read_grant_covers_reading_only() {
    let read = doc(Mode::Read);
    assert!(read.covered_by(&doc(Mode::Read)));
    assert!(read.covered_by(&doc(Mode::ReadWrite)));
    assert!(!doc(Mode::ReadWrite).covered_by(&read));
    let sheet = Access::Google {
        file: FileId::Spreadsheet(SpreadsheetId::try_from(DOC).unwrap()),
        mode: Mode::Read,
    };
    assert!(
        !sheet.covered_by(&doc(Mode::ReadWrite)),
        "a document is not a spreadsheet"
    );
    assert_eq!(sheet.kind(), "Google Sheet");
}

#[test]
fn grants_survive_a_save() {
    let mut state = State::default();
    let chat = chat_of(&mut state);
    ask(&mut state, &chat, doc(Mode::Read), "g-1");
    let saved = serde_json::to_value(&state).unwrap();
    assert_eq!(
        saved["grants"]["requests"][0]["subject"],
        json!({"google":{"file":{"document":DOC},"mode":"read"}})
    );
    let loaded: State = serde_json::from_value(saved).unwrap();
    assert_eq!(loaded.grants.waiting().count(), 1);
    // A tampered id is refused on load, as when an agent names it.
    let mut tampered = serde_json::to_value(&state).unwrap();
    tampered["grants"]["requests"][0]["subject"]["google"]["file"]["document"] = json!("../x");
    assert!(serde_json::from_value::<State>(tampered).is_err());
    assert!(serde_json::to_value(State::default()).unwrap().get("grants").is_none());
}

/// Approval is only ever a person's decision: no permission setting, bridge
/// or automatic policy reaches it.
#[test]
fn no_automatic_approval_covers_grants() {
    let everything = crate::permissions::Approvals {
        folder: true,
        port: true,
        bot: true,
        question: true,
        knowledge: true,
    };
    assert!(
        !everything.allows("grant"),
        "chat_decide refuses kinds it does not allow"
    );
    assert!(!crate::permissions::Approvals::KINDS.contains(&"grant"));
    // Only the operator's typed or pressed command constructs the decision.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut users = Vec::new();
    let mut directories = vec![root.clone()];
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(&directory).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                directories.push(path);
            } else if path.extension().is_some_and(|e| e == "rs")
                // Tests construct grants as fixtures; only product code decides.
                && path.file_name().is_some_and(|f| f != "tests.rs")
                && std::fs::read_to_string(&path)
                    .unwrap()
                    .contains(concat!("ByOperator::", "person()"))
            {
                users.push(path.strip_prefix(&root).unwrap().to_owned());
            }
        }
    }
    assert_eq!(users, [std::path::PathBuf::from("grants.rs")]);
    // Every chat_decide or Discord press becomes `/grant …` sent as the
    // operator, which the chat MCP bridge never forwards.
    let bridge = include_str!("../mcp_chat.rs");
    assert!(bridge.contains("Slash commands are not sent through this bridge."));
}

#[test]
fn grant_requests_project_into_unified_gate_and_enforce_authority() {
    use control_core::gate::{DecisionKind, GateActor, GateError, GateId, GateKind, GateResource, GateStatus};

    let mut state = State::default();
    let asking = chat_of(&mut state);
    let other = chat_of(&mut state);
    ask(&mut state, &asking, doc(Mode::ReadWrite), "g-gate-1");

    let registry = pending_gates(&state.grants, |chat| chat == asking);
    assert_eq!(registry.len(), 1);
    assert_eq!(registry.pending_for_operator().len(), 1);
    assert_eq!(registry.pending_by_kind(GateKind::Grant).len(), 1);
    assert!(registry.pending_for_lead(&other).is_empty());

    let gate = registry.get(&GateId::new("g-gate-1")).unwrap();
    assert_eq!(gate.kind, GateKind::Grant);
    assert_eq!(
        gate.resource,
        GateResource::Grant {
            capability: "google_doc:read_write".to_owned(),
            target: DOC.to_owned(),
        }
    );

    // Worker cannot approve or deny its own grant request, but CAN withdraw it.
    let requester = GateActor::Worker {
        chat_id: asking.clone(),
    };
    let bystander = GateActor::Worker { chat_id: other.clone() };
    let lead = GateActor::Lead { chat_id: other.clone() };

    assert_eq!(
        validate_decision(
            &state.grants,
            |chat| chat == asking,
            "g-gate-1",
            requester.clone(),
            DecisionKind::Approve,
            10,
        ),
        Err(GateError::Unauthorized {
            actor: requester.clone(),
            kind: GateKind::Grant,
        })
    );
    assert_eq!(
        validate_decision(
            &state.grants,
            |chat| chat == asking,
            "g-gate-1",
            requester.clone(),
            DecisionKind::Deny,
            10,
        ),
        Err(GateError::Unauthorized {
            actor: requester.clone(),
            kind: GateKind::Grant,
        })
    );
    assert_eq!(
        validate_decision(
            &state.grants,
            |chat| chat == asking,
            "g-gate-1",
            bystander.clone(),
            DecisionKind::Withdraw,
            10,
        ),
        Err(GateError::Unauthorized {
            actor: bystander,
            kind: GateKind::Grant,
        })
    );
    let withdrawn = validate_decision(
        &state.grants,
        |chat| chat == asking,
        "g-gate-1",
        requester,
        DecisionKind::Withdraw,
        10,
    )
    .unwrap();
    assert_eq!(withdrawn.status, GateStatus::Withdrawn);

    // Lead cannot approve, deny, or withdraw a Grant gate.
    for decision in [DecisionKind::Approve, DecisionKind::Deny, DecisionKind::Withdraw] {
        assert_eq!(
            validate_decision(
                &state.grants,
                |chat| chat == asking,
                "g-gate-1",
                lead.clone(),
                decision,
                10,
            ),
            Err(GateError::Unauthorized {
                actor: lead.clone(),
                kind: GateKind::Grant,
            })
        );
    }

    // Out-of-scope chat sees NotFound; Operator succeeds.
    assert_eq!(
        validate_decision(
            &state.grants,
            |chat| chat == other,
            "g-gate-1",
            GateActor::Operator,
            DecisionKind::Approve,
            10,
        ),
        Err(GateError::NotFound)
    );
    let approved = validate_decision(
        &state.grants,
        |chat| chat == asking,
        "g-gate-1",
        GateActor::Operator,
        DecisionKind::Approve,
        10,
    )
    .unwrap();
    assert_eq!(approved.status, GateStatus::Approved);
    assert_eq!(approved.history.len(), 1);
    assert_eq!(approved.history[0].actor, GateActor::Operator);
}

#[test]
fn vault_tier_rejects_everyday_and_invalid_values() {
    assert_eq!(VaultTier::parse("standard"), Ok(VaultTier::Standard));
    assert_eq!(VaultTier::parse("guarded"), Ok(VaultTier::Guarded));
    for bad in ["everyday", "Everyday", "", "admin", "root", "standard\nextra"] {
        assert!(VaultTier::parse(bad).is_err(), "tier {bad:?} must be rejected");
    }
    assert!(serde_json::from_value::<VaultTier>(json!("everyday")).is_err());
    assert!(serde_json::from_value::<VaultTier>(json!("unknown")).is_err());
}

#[test]
fn vault_unlock_subject_never_covers_future_requests_or_auto_approves() {
    use control_core::gate::{AutoApprovalPolicy, AutoApprovalRule, GateKind, GateResource, ResourceMatcher};

    let std_req = Access::VaultUnlock {
        tier: VaultTier::Standard,
        secret: Some("github-token".into()),
        reason: "Open PR\nwith\tcleaned   reason".into(),
    };
    let grd_req = Access::VaultUnlock {
        tier: VaultTier::Guarded,
        secret: None,
        reason: "Authorize one-shot card checkout".into(),
    };
    let std_tier_only = Access::VaultUnlock {
        tier: VaultTier::Standard,
        secret: None,
        reason: "Refresh Google OAuth token".into(),
    };

    assert_eq!(std_req.kind(), "Vault unlock (standard)");
    assert_eq!(std_req.subject(), "github-token");
    assert_eq!(std_req.detail(), "Open PR with cleaned reason");
    assert_eq!(std_tier_only.subject(), "Standard tier");
    assert_eq!(grd_req.kind(), "Vault unlock (guarded)");
    assert_eq!(grd_req.subject(), "Guarded tier");

    // Prior approval NEVER silently covers a future unlock request.
    assert!(!std_req.covered_by(&std_req));
    assert!(!grd_req.covered_by(&grd_req));
    assert!(!std_req.covered_by(&grd_req));
    assert!(!grd_req.covered_by(&std_req));

    // Unified gate projection is never auto-approvable.
    assert_eq!(
        std_req.gate_resource(),
        GateResource::VaultUnlock {
            tier: "standard".into(),
            secret: Some("github-token".into()),
        }
    );
    assert!(!std_req.gate_resource().allows_auto_approval());
    assert!(!grd_req.gate_resource().allows_auto_approval());

    let mut state = State::default();
    let chat = chat_of(&mut state);
    ask(&mut state, &chat, std_req.clone(), "v-1");
    let mut gate = pending_gates(&state.grants, |c| c == chat)
        .get(&control_core::gate::GateId::new("v-1"))
        .unwrap()
        .clone();
    let policy = AutoApprovalPolicy::new().with_rule(
        AutoApprovalRule::new("try-all-grants", GateKind::Grant)
            .allow_privileged()
            .with_resource_matchers([ResourceMatcher::GrantExact {
                capability: "vault_unlock:standard".into(),
                target: "github-token".into(),
            }]),
    );
    assert_eq!(gate.apply_policy(&policy, 100), Ok(None));
}

#[test]
fn vault_unlock_survives_save_and_rejects_tampered_fields() {
    let mut state = State::default();
    let chat = chat_of(&mut state);
    ask(
        &mut state,
        &chat,
        Access::VaultUnlock {
            tier: VaultTier::Standard,
            secret: Some("github-token".into()),
            reason: "Push feature branch".into(),
        },
        "v-save-1",
    );
    let saved = serde_json::to_value(&state).unwrap();
    assert_eq!(
        saved["grants"]["requests"][0]["subject"],
        json!({
            "vault_unlock": {
                "tier": "standard",
                "secret": "github-token",
                "reason": "Push feature branch"
            }
        })
    );
    let loaded: State = serde_json::from_value(saved.clone()).unwrap();
    assert_eq!(loaded.grants.waiting().count(), 1);

    // Tampered secret name, card security code, everyday tier, or oversized reason fail closed.
    let mut bad_secret = saved.clone();
    bad_secret["grants"]["requests"][0]["subject"]["vault_unlock"]["secret"] = json!("../escape");
    assert!(serde_json::from_value::<State>(bad_secret).is_err());

    let mut bad_cvv = saved.clone();
    bad_cvv["grants"]["requests"][0]["subject"]["vault_unlock"]["secret"] = json!("visa-cvv");
    assert!(serde_json::from_value::<State>(bad_cvv).is_err());

    let mut bad_tier = saved.clone();
    bad_tier["grants"]["requests"][0]["subject"]["vault_unlock"]["tier"] = json!("everyday");
    assert!(serde_json::from_value::<State>(bad_tier).is_err());

    let mut long_reason = saved;
    long_reason["grants"]["requests"][0]["subject"]["vault_unlock"]["reason"] = json!("x".repeat(161));
    assert!(serde_json::from_value::<State>(long_reason).is_err());
}

#[test]
fn decide_distinguishes_standard_unlock_effect_and_guarded_acknowledgement() {
    let mut state = State::default();
    let chat = chat_of(&mut state);
    ask(
        &mut state,
        &chat,
        Access::VaultUnlock {
            tier: VaultTier::Standard,
            secret: Some("github-token".into()),
            reason: "Open PR".into(),
        },
        "v-std",
    );
    ask(
        &mut state,
        &chat,
        Access::VaultUnlock {
            tier: VaultTier::Guarded,
            secret: Some("visa-2031".into()),
            reason: "Checkout confirmation".into(),
        },
        "v-grd",
    );

    let (reply, approved) = decide(&mut state.grants, |c| c == chat, "v-std", true, 10).unwrap();
    assert_eq!(reply, "Granted. Unlocking Standard vault tier...");
    assert_eq!(
        approved,
        Approved::VaultUnlock {
            chat: chat.clone(),
            secret: Some("github-token".into()),
        }
    );

    let (reply, approved) = decide(&mut state.grants, |c| c == chat, "v-grd", true, 11).unwrap();
    assert_eq!(
        reply,
        "Guarded approval acknowledged for one-shot brokered action; hardware Touch ID is still required at execution time."
    );
    assert_eq!(approved, Approved::None);

    // Asking the same unlock again after approval still stages a new request (never covered_by).
    assert_eq!(
        ask(
            &mut state,
            &chat,
            Access::VaultUnlock {
                tier: VaultTier::Standard,
                secret: Some("github-token".into()),
                reason: "Open second PR".into(),
            },
            "v-std-2",
        ),
        Asked::Requested(RequestId("v-std-2".into()))
    );
}

#[test]
fn web_origin_grant_projects_into_gate_and_approves_web_access_lease() {
    use control_core::gate::{GateId, GateKind, GateResource};

    let mut state = State::default();
    let chat = chat_of(&mut state);
    let origin = crate::web_access::Origin::try_from("https://hn.algolia.com".to_owned()).unwrap();
    let access = Access::WebOrigin { origin: origin.clone() };
    assert_eq!(access.kind(), "Web origin");
    assert_eq!(access.subject(), "https://hn.algolia.com");
    assert_eq!(access.detail(), "read-only web fetch");
    assert!(access.covered_by(&Access::WebOrigin { origin: origin.clone() }));
    assert!(!access.covered_by(&Access::WebOrigin {
        origin: crate::web_access::Origin::try_from("https://example.com".to_owned()).unwrap(),
    }));
    assert!(!access.covered_by(&doc(Mode::Read)));

    assert_eq!(
        ask(&mut state, &chat, access.clone(), "g-web-1"),
        Asked::Requested(RequestId("g-web-1".into()))
    );
    let registry = pending_gates(&state.grants, |c| c == chat);
    let gate = registry.get(&GateId::new("g-web-1")).unwrap();
    assert_eq!(gate.kind, GateKind::Grant);
    assert_eq!(
        gate.resource,
        GateResource::Grant {
            capability: "web_origin:read".to_owned(),
            target: "https://hn.algolia.com".to_owned(),
        }
    );

    // Persisted tampered loopback origin is refused on load.
    let mut tampered = serde_json::to_value(&state).unwrap();
    tampered["grants"]["requests"][0]["subject"]["web_origin"]["origin"] = json!("http://127.0.0.1:8080");
    assert!(serde_json::from_value::<State>(tampered).is_err());

    // Approving /grant allow g-web-1 grants a live web_access lease for the chat.
    assert!(state.web_grants.is_empty());
    crate::chat::send(&mut state, &chat, "/grant allow g-web-1", "discord").unwrap();
    assert_eq!(state.web_grants.len(), 1);
    assert_eq!(state.web_grants[0].chat(), chat);
}
