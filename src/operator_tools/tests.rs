use super::*;

#[test]
fn knowledge_graph_reports_nodes_edges_unresolved_and_orphans() {
    let mut state = State::default();
    state.documents.push(
        crate::knowledge::Document {
            id: "doc-1".into(),
            title: "Alpha.md".into(),
            body: "See [[Beta]] and [[Ghost]].".into(),
            revision: 1,
            saved_at: Some(10),
            folder: None,
        }
        .into(),
    );
    state.documents.push(
        crate::knowledge::Document {
            id: "doc-2".into(),
            title: "Beta.md".into(),
            body: "Linked from Alpha.".into(),
            revision: 2,
            saved_at: Some(20),
            folder: Some("project".into()),
        }
        .into(),
    );
    state.documents.push(
        crate::knowledge::Document {
            id: "doc-3".into(),
            title: "Lonely.md".into(),
            body: "No links anywhere.".into(),
            revision: 1,
            saved_at: Some(30),
            folder: None,
        }
        .into(),
    );

    let graph = knowledge_graph(&state);
    assert_eq!(graph["node_count"], 3);
    assert_eq!(graph["edge_count"], 1);
    assert_eq!(
        graph["edges"][0],
        json!({"from": "doc-1", "to": "doc-2", "kind": "link"})
    );
    assert_eq!(
        graph["unresolved"][0],
        json!({"from": "doc-1", "target": "ghost", "kind": "link"})
    );
    assert_eq!(graph["orphans"], json!(["doc-3"]));
}

#[test]
fn knowledge_typed_graph_neighbors_subgraph_and_stale_projections() {
    let mut state = State::default();
    let docs = [
        ("doc-1", "OldPolicy.md", "See [[GhostLink]].", None),
        (
            "doc-2",
            "NewPolicy.md",
            "---\ntype: project\nsupersedes: OldPolicy\ndepends_on: [Auth, MissingDep]\n---\nUpdated policy.",
            Some("governance"),
        ),
        (
            "doc-3",
            "Auth.md",
            "---\ncontradicts: LegacyAuth\nverified_by:\n  - Audit\n---\nAuth notes.",
            None,
        ),
        ("doc-4", "LegacyAuth.md", "Legacy auth.", None),
        (
            "doc-5",
            "Audit.md",
            "---\napplies_to: NewPolicy\n---\nAudit report.",
            None,
        ),
    ];
    for (id, title, body, folder) in docs {
        state.documents.push(
            crate::knowledge::Document {
                id: id.into(),
                title: title.into(),
                body: body.into(),
                revision: 1,
                saved_at: Some(100),
                folder: folder.map(str::to_owned),
            }
            .into(),
        );
    }

    // 1. control.knowledge.graph includes typed edges and unresolved typed targets, and no orphans here.
    let g = knowledge_graph(&state);
    assert_eq!(g["node_count"], 5);
    assert_eq!(g["edge_count"], 5);
    assert_eq!(g["orphans"], json!([]));
    assert!(
        g["edges"]
            .as_array()
            .unwrap()
            .contains(&json!({"from": "doc-2", "to": "doc-1", "kind": "supersedes"}))
    );
    assert!(
        g["edges"]
            .as_array()
            .unwrap()
            .contains(&json!({"from": "doc-2", "to": "doc-3", "kind": "depends_on"}))
    );
    assert!(
        g["unresolved"]
            .as_array()
            .unwrap()
            .contains(&json!({"from": "doc-2", "target": "missingdep", "kind": "depends_on"}))
    );

    // 2. control.knowledge.neighbors resolves by folder path, ID, or name and supports kind filtering.
    let nb = knowledge_neighbors(
        &state,
        &json!({"target": "governance/NewPolicy", "depth": 1, "kinds": ["supersedes", "applies_to"]}),
    )
    .expect("neighbors succeeds");
    assert_eq!(nb["root"]["id"], "doc-2");
    assert_eq!(nb["depth"], 1);
    assert_eq!(nb["node_count"], 3);
    assert_eq!(nb["edge_count"], 2);
    assert!(
        nb["edges"]
            .as_array()
            .unwrap()
            .contains(&json!({"from": "doc-5", "to": "doc-2", "kind": "applies_to"}))
    );

    let nb_by_id = knowledge_neighbors(&state, &json!({"target": "doc-3", "depth": 2})).unwrap();
    assert_eq!(nb_by_id["root"]["id"], "doc-3");
    assert_eq!(nb_by_id["depth"], 2);
    assert!(nb_by_id["node_count"].as_u64().unwrap() >= 4);

    assert!(knowledge_neighbors(&state, &json!({"target": "Unknown"})).is_err());
    assert!(knowledge_neighbors(&state, &json!({"target": "Auth", "kinds": ["bogus"]})).is_err());

    // 3. control.knowledge.subgraph expands from seeds with bounded max_nodes and tracks missing_seeds.
    let sub = knowledge_subgraph(&state, &json!({"seeds": ["doc-2", "NoSuchNote"], "max_nodes": 3})).unwrap();
    assert_eq!(sub["seeds"], json!(["doc-2"]));
    assert_eq!(sub["missing_seeds"], json!(["NoSuchNote"]));
    assert_eq!(sub["node_count"], 3);
    assert_eq!(sub["truncated"], true);
    assert!(knowledge_subgraph(&state, &json!({"seeds": []})).is_err());

    // 4. control.knowledge.stale reports superseded, contradiction (both sides), and unresolved targets.
    let stale = knowledge_stale(&state);
    assert_eq!(stale["total_notes"], 5);
    assert_eq!(stale["stale_count"], 4);
    let stale_ids: Vec<&str> = stale["notes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["id"].as_str())
        .collect();
    assert_eq!(stale_ids, vec!["doc-1", "doc-2", "doc-3", "doc-4"]);
    assert_eq!(stale["notes"][0]["reasons"][0]["kind"], "superseded");
    assert_eq!(stale["notes"][0]["reasons"][0]["by_id"], "doc-2");
    assert_eq!(stale["notes"][0]["reasons"][1]["kind"], "unresolved_target");
    assert_eq!(stale["notes"][0]["reasons"][1]["edge_kind"], "link");
    assert_eq!(stale["notes"][1]["reasons"][0]["edge_kind"], "depends_on");
    assert_eq!(stale["notes"][2]["reasons"][0]["kind"], "contradiction");
    assert_eq!(stale["notes"][2]["reasons"][0]["direction"], "outgoing");
    assert_eq!(stale["notes"][3]["reasons"][0]["kind"], "contradiction");
    assert_eq!(stale["notes"][3]["reasons"][0]["direction"], "incoming");

    // 5. ReadTool routes all three new tools under lock-free read snapshots.
    for (name, args) in [
        ("control_knowledge_neighbors", json!({"target": "Auth"})),
        ("control_knowledge_subgraph", json!({"seeds": ["Auth"]})),
        ("control_knowledge_stale", json!({})),
    ] {
        let tool = crate::session_http::reads::ReadTool::of(name, &args).expect("registered read tool");
        let val = tool.view(&state).unwrap().value().unwrap();
        assert!(val.is_object(), "{name} should return JSON object");
    }
}

#[test]
fn knowledge_save_creates_and_updates_with_revision_check() {
    let mut state = State::default();
    let (created, _) = knowledge_save(
        &mut state,
        &json!({
            "name": "Architecture",
            "body": "Initial body",
            "type": "project",
            "description": "Core notes"
        }),
    )
    .expect("create succeeds");
    assert_eq!(created["revision"], 1);
    assert_eq!(state.documents.len(), 1);

    // Updating without base_revision is refused.
    assert!(knowledge_save(&mut state, &json!({"name": "Architecture", "body": "Overwrite"})).is_err());

    // Updating with current base_revision succeeds and bumps revision.
    let (updated, _) = knowledge_save(
        &mut state,
        &json!({"name": "Architecture", "body": "Updated body", "base_revision": 1}),
    )
    .expect("update succeeds");
    assert_eq!(updated["revision"], 2);
    assert_eq!(state.documents[0].body, "Updated body");
}

#[test]
fn limits_set_validates_bounds_and_updates_runtime() {
    let mut state = State::default();
    assert!(limits_set(&mut state, &json!({"max_parallel_runs": 0})).is_err());
    assert!(limits_set(&mut state, &json!({"max_parallel_runs": 999})).is_err());
    let (updated, _) =
        limits_set(&mut state, &json!({"max_parallel_runs": 6, "local_agent_steps": 48})).expect("valid limits");
    assert_eq!(updated["max_parallel_runs"], 6);
    assert_eq!(updated["local_agent_steps"], 48);
    assert_eq!(state.runtime.execution.max_parallel_runs, 6);
}

#[test]
fn runs_list_filters_by_chat_and_status() {
    let mut state = State::default();
    let c1 = crate::chat::create(&mut state);
    let c2 = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &c1, "First", "test").unwrap();
    crate::chat::send(&mut state, &c2, "Second", "test").unwrap();
    state.runtime.runs[1].status = crate::runtime::RunStatus::Completed;

    let all = runs_list(&state, &json!({})).unwrap();
    assert_eq!(all["count"], 2);

    let only_c1 = runs_list(&state, &json!({"chat": c1})).unwrap();
    assert_eq!(only_c1["count"], 1);
    assert_eq!(only_c1["runs"][0]["status"], "queued");

    let completed = runs_list(&state, &json!({"status": "completed"})).unwrap();
    assert_eq!(completed["count"], 1);
    assert_eq!(completed["runs"][0]["chat_id"], c2);
}

#[test]
fn room_claims_and_operator_release_round_trip() {
    let mut state = State::default();
    state.collective.claims.push(
        crate::rooms::claims::Claim {
            room: "engineering".into(),
            key: "task-1".into(),
            owner: "c-dead".into(),
            status: crate::rooms::claims::Status::Working,
            blocked_on: None,
            note: "stuck".into(),
            revision: 3,
            incarnation: 1,
            abandoned: true,
            blocked_at: 0,
            advanced_at: 0,
        }
        .into(),
    );
    state.collective.claim_seq = 3;

    let listed = room_claims(&state, &json!({"room": "engineering"})).unwrap();
    assert_eq!(listed["count"], 1);

    let (released, _) = room_claim_release(
        &mut state,
        &json!({"room": "engineering", "key": "task-1", "revision": 3}),
    )
    .expect("release succeeds");
    assert_eq!(released["outcome"], "released");
    assert_eq!(released["revision"], 4);
}

#[test]
fn shared_gate_decide_rolls_back_on_save_failure_and_rejects_stale_requests() {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    state.collective.propose_claim("Fact", "Evidence", "Scope", "Weekly");

    // Seed a pending folder request on the chat.
    let mut val = serde_json::to_value(&state).unwrap();
    val["chats"][0]["project"] = json!({
        "request": "req-1",
        "path": "/tmp/demo",
        "grant": null,
        "head": null,
        "pending": true,
        "name": "demo"
    });
    let state: State = serde_json::from_value(val).unwrap();
    let store = Store::new(state);
    let spawner = crate::test_support::threads();
    let mut effects = Vec::new();

    // 1) Folder dismiss: save failure rolls back cleanly leaving the pending folder intact.
    let err = gate_decide_with_save(
        &store,
        &spawner,
        &json!({"kind": "folder", "chat": chat, "request": "req-1", "decision": "dismiss"}),
        &mut effects,
        crate::store::scripted::refused,
    )
    .unwrap_err();
    assert!(err.contains("Could not save"), "{err}");
    assert!(
        store.guard().unwrap().chats[0]
            .project
            .as_ref()
            .is_some_and(|p| p.request == "req-1" && p.grant.is_none()),
        "failed save must preserve pending folder request"
    );

    // 2) Stale folder dismiss (wrong request id) succeeds as a safe no-op without mutating.
    let writer = control_journal::writer::Writer::new(
        &spawner,
        crate::store::scripted::Disk::default(),
        crate::store::scripted::quick,
    );
    let stale_msg =
        crate::projects::dismiss_operator(&store, &chat, "req-stale", crate::store::scripted::stage(&writer))
            .expect("stale dismiss is a safe no-op");
    assert!(stale_msg.contains("nothing changed"), "{stale_msg}");
    assert!(store.guard().unwrap().chats[0].project.is_some());

    // 3) Knowledge review: save failure rolls back proposal status to Pending; stale id is refused.
    let err = gate_decide_with_save(
        &store,
        &spawner,
        &json!({"kind": "knowledge", "request": "claim:0", "decision": "accept"}),
        &mut effects,
        crate::store::scripted::refused,
    )
    .unwrap_err();
    assert!(err.contains("Could not persist"), "{err}");
    assert_eq!(
        store.guard().unwrap().collective.proposals[0].status,
        crate::collective::ProposalStatus::Pending
    );
    let err = gate_decide_with_save(
        &store,
        &spawner,
        &json!({"kind": "knowledge", "request": "claim:99", "decision": "accept"}),
        &mut effects,
        crate::store::scripted::refused,
    )
    .unwrap_err();
    assert_eq!(err, crate::knowledge_tools::STALE);

    // 4) Stale bot / grant / question gates are refused cleanly without mutating state.
    for payload in [
        json!({"kind": "bot", "chat": chat, "request": "missing-bot", "decision": "allow"}),
        json!({"kind": "grant", "chat": chat, "request": "missing-grant", "decision": "allow"}),
        json!({"kind": "question", "chat": chat, "request": "missing-q", "answer": "yes"}),
    ] {
        assert!(
            gate_decide_with_save(
                &store,
                &spawner,
                &payload,
                &mut effects,
                crate::store::scripted::refused
            )
            .is_err(),
            "stale gate must be refused: {payload}"
        );
    }
    assert!(store.guard().unwrap().chats[0].messages.is_empty());
}

#[test]
fn bot_manage_and_accounts_clear_validate_typed_inputs() {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    assert!(bot_manage(&mut state, &json!({"id": chat, "action": "pause"})).is_err());
    assert!(bot_manage(&mut state, &json!({"id": chat, "action": "priority", "value": "bogus"})).is_err());
    assert!(bot_manage(&mut state, &json!({"id": chat, "action": "threshold", "value": "101"})).is_err());

    assert!(accounts_clear(&mut state, &json!({"provider": "unknown", "account": "default"})).is_err());
    let cleared = accounts_clear(&mut state, &json!({"provider": "codex", "account": "default"})).unwrap();
    assert_eq!(cleared["ok"], true);
}

#[test]
fn chat_model_sets_and_resets_without_slash_commands_and_validates_inputs() {
    let mut state = State::default();
    state.runtime.models.push(crate::providers::Model::captured(
        crate::backend::Backend::Claude,
        "sonnet".into(),
    ));
    let chat = crate::chat::create(&mut state);

    // Selecting a configured model sets session.model directly without adding transcript messages.
    let (selected, _) = chat_model(&mut state, &json!({"id": chat, "model": "claude:sonnet"})).unwrap();
    assert_eq!(selected["ok"], true);
    assert_eq!(selected["model"], "claude:sonnet");
    assert_eq!(selected["effective"]["backend"], "claude");
    assert_eq!(selected["effective"]["model"], "sonnet");
    assert_eq!(selected["effective"]["default"], false);
    assert!(
        state.chats[0].messages.is_empty(),
        "control.chat.model must not inject synthetic slash-command messages"
    );

    // Subsequent turn picks up the selected model.
    crate::chat::send(&mut state, &chat, "Check parity", "test").unwrap();
    assert_eq!(state.runtime.runs[0].target.backend, crate::backend::Backend::Claude);
    assert_eq!(state.runtime.runs[0].target.model.as_deref(), Some("sonnet"));

    // Resetting to null clears session.model without mutating already-queued runs.
    let (reset, _) = chat_model(&mut state, &json!({"id": chat, "model": null})).unwrap();
    assert_eq!(reset["model"], Value::Null);
    assert_eq!(reset["effective"]["default"], true);
    assert!(state.chats[0].model.is_none());
    assert_eq!(state.runtime.runs[0].target.backend, crate::backend::Backend::Claude);

    // Rejects unknown models, missing model key, wrong types, unknown keys, and bad chat IDs.
    for bad in [
        json!({"id": chat, "model": "claude:nonexistent"}),
        json!({"id": chat}),
        json!({"id": chat, "model": 42}),
        json!({"id": chat, "model": "claude:sonnet", "extra": true}),
        json!({"id": "missing-chat", "model": null}),
    ] {
        assert!(chat_model(&mut state, &bad).is_err(), "must reject {bad}");
    }
}

#[test]
fn gates_list_includes_pending_folder_request_and_drops_it_after_dismiss_or_approve() {
    fn call_tool(state: &mut State, name: &str, arguments: Value) -> Value {
        let response = crate::session_http::rpc_with(
            state,
            |_: &mut State| Ok(()),
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {"name": name, "arguments": arguments}
            }),
        );
        assert_ne!(
            response["result"]["isError"], true,
            "tool {name} returned error: {response}"
        );
        let text = response["result"]["content"][0]["text"].as_str().unwrap();
        serde_json::from_str(text).unwrap()
    }

    let mut state = State::default();
    let chat = crate::chat::create(&mut state);

    // 1) Request a staged folder via `control.project.request`.
    let requested = call_tool(
        &mut state,
        "control_project_request",
        json!({"id": chat, "path": "/tmp/demo-project"}),
    );
    assert_eq!(requested["approval_required"], true);
    let request_id = requested["request"].as_str().unwrap().to_owned();

    // 2) `control.gates.list` surfaces the pending folder request.
    let listed = call_tool(&mut state, "control_gates_list", json!({}));
    assert_eq!(listed["count"], 1);
    let gate = &listed["gates"][0];
    assert_eq!(gate["kind"], "folder");
    assert_eq!(gate["chat"], chat);
    assert_eq!(gate["chat_id"], chat);
    assert_eq!(gate["request"], request_id);
    assert_eq!(gate["id"], request_id);
    assert_eq!(gate["path"], "/tmp/demo-project");
    assert_eq!(gate["name"], "demo-project");
    assert!(gate["summary"].as_str().unwrap().contains("/tmp/demo-project"));

    // 3) Dismissing the folder gate removes it from `control.gates.list`.
    let store = Store::new(state);
    let spawner = crate::test_support::threads();
    let mut effects = Vec::new();
    let dismissed = gate_decide_with_save(
        &store,
        &spawner,
        &json!({"kind": "folder", "chat": chat, "request": request_id, "decision": "dismiss"}),
        &mut effects,
        crate::store::scripted::durable,
    )
    .expect("dismiss succeeds");
    assert_eq!(dismissed["ok"], true);
    assert_eq!(dismissed["decision"], "dismiss");

    let mut state = store.guard().unwrap().clone();
    let after_dismiss = call_tool(&mut state, "control_gates_list", json!({}));
    assert_eq!(after_dismiss["count"], 0);
    assert_eq!(after_dismiss["gates"].as_array().unwrap().len(), 0);

    // 4) Request again, then mark approved -> disappears from `control.gates.list`.
    let requested_again = call_tool(
        &mut state,
        "control_project_request",
        json!({"id": chat, "path": "/tmp/demo-project-2"}),
    );
    let req2 = requested_again["request"].as_str().unwrap().to_owned();
    let listed_again = call_tool(&mut state, "control_gates_list", json!({}));
    assert_eq!(listed_again["count"], 1);
    assert_eq!(listed_again["gates"][0]["request"], req2);

    let project = state.chats[0].project.as_mut().unwrap();
    project.pending = false;
    project.grant = Some("grant-1".into());
    let after_approve = call_tool(&mut state, "control_gates_list", json!({}));
    assert_eq!(after_approve["count"], 0);
    assert_eq!(after_approve["gates"].as_array().unwrap().len(), 0);

    // 5) Approving a folder gate while a turn is Running defers cleanly and clears `control.gates.list`.
    crate::chat::send(&mut state, &chat, "Working turn", "test").unwrap();
    state.runtime.runs[0].status = crate::runtime::RunStatus::Running;
    let requested_live = call_tool(
        &mut state,
        "control_project_request",
        json!({"id": chat, "path": "/tmp/demo-project-3"}),
    );
    let req3 = requested_live["request"].as_str().unwrap().to_owned();
    assert_eq!(call_tool(&mut state, "control_gates_list", json!({}))["count"], 1);
    let store = Store::new(state);
    let mut effects = Vec::new();
    let deferred = gate_decide_with_save(
        &store,
        &spawner,
        &json!({"kind": "folder", "chat": chat, "request": req3, "decision": "approve"}),
        &mut effects,
        crate::store::scripted::durable,
    )
    .expect("deferred approval succeeds during running turn");
    assert_eq!(deferred["ok"], true);
    assert_eq!(deferred["decision"], "approve");
    assert_eq!(deferred["deferred"], true);
    assert_eq!(deferred["message"], "Approved · mounting after current turn");
    assert!(effects.is_empty());
    let mut state = store.guard().unwrap().clone();
    assert!(state.chats[0].project.as_ref().unwrap().approved_pending_turn);
    assert_eq!(call_tool(&mut state, "control_gates_list", json!({}))["count"], 0);
}

#[test]
fn channel_bindings_bind_and_unbind_tools_validate_and_round_trip() {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    let stored =
        std::cell::RefCell::new(std::collections::BTreeMap::<String, control_protocol::channel::Settings>::new());

    // Initially empty.
    let listed = channels_bindings_with(&json!({}), || stored.borrow().clone()).unwrap();
    assert_eq!(listed["count"], 0);
    assert_eq!(listed["adapters"][0]["adapter"], "discord");

    // Bind a channel linked to the created chat.
    let bound = channel_bind_with(
        &json!({
            "channel_id": "1234567890",
            "mode": "mention_only",
            "chat_id": chat,
            "label": "#ops",
            "allowed_senders": ["42"]
        }),
        |id| state.chats.iter().any(|c| c.id == id),
        |name| stored.borrow().get(name).cloned().unwrap_or_default(),
        |name, settings| {
            stored.borrow_mut().insert(name.to_owned(), settings);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(bound["ok"], true);
    assert_eq!(bound["adapter"], "discord");
    assert_eq!(bound["needs_guild_intents"], true);
    assert_eq!(bound["count"], 1);

    let listed = channels_bindings_with(&json!({"adapter": "discord"}), || stored.borrow().clone()).unwrap();
    assert_eq!(listed["count"], 1);
    assert_eq!(listed["bindings"][0]["channel_id"], "1234567890");
    assert_eq!(listed["bindings"][0]["mode"], "mention_only");
    assert_eq!(listed["bindings"][0]["chat_id"], chat);
    assert_eq!(listed["bindings"][0]["label"], "#ops");
    assert_eq!(listed["bindings"][0]["allowed_senders"], json!(["42"]));

    // Reject unknown adapter, unknown chat_id, invalid mode, invalid channel_id, extra keys.
    for bad in [
        json!({"adapter": "unknown", "channel_id": "1", "mode": "post_only"}),
        json!({"channel_id": "1", "mode": "post_only", "chat_id": "missing-chat"}),
        json!({"channel_id": "1", "mode": "invalid"}),
        json!({"channel_id": "bad/id", "mode": "post_only"}),
        json!({"channel_id": "1", "mode": "post_only", "extra": true}),
    ] {
        assert!(
            channel_bind_with(
                &bad,
                |id| state.chats.iter().any(|c| c.id == id),
                |name| stored.borrow().get(name).cloned().unwrap_or_default(),
                |_, _| panic!("must not save invalid binding"),
            )
            .is_err(),
            "must reject {bad}"
        );
    }
    assert!(channels_bindings_with(&json!({"adapter": "unknown"}), || stored.borrow().clone()).is_err());

    // Unbind removes the binding and updates needs_guild_intents.
    let unbound = channel_unbind_with(
        &json!({"channel_id": "1234567890"}),
        |name| stored.borrow().get(name).cloned().unwrap_or_default(),
        |name, settings| {
            stored.borrow_mut().insert(name.to_owned(), settings);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(unbound["ok"], true);
    assert_eq!(unbound["removed"], true);
    assert_eq!(unbound["needs_guild_intents"], false);
    assert_eq!(unbound["count"], 0);
}

#[test]
fn gate_decide_grant_supports_standing_and_timed_leases_and_wakes_chat() {
    use control_google::{DocumentId, FileId, Mode};

    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &chat, "Run daily HN digest", "test").unwrap();
    state.runtime.runs[0].status = crate::runtime::RunStatus::Completed;

    let hn = crate::web_access::Origin::try_from("https://hn.algolia.com".to_owned()).unwrap();
    let docs = crate::web_access::Origin::try_from("https://docs.rs".to_owned()).unwrap();
    let now = crate::config::unix_seconds();
    state
        .grants
        .ask(
            &control_grants::Chat(chat.clone()),
            crate::grants::Access::WebOrigin { origin: hn },
            control_grants::RequestId("g-standing".into()),
            control_grants::UnixSeconds(now),
        )
        .unwrap();
    state
        .grants
        .ask(
            &control_grants::Chat(chat.clone()),
            crate::grants::Access::WebOrigin { origin: docs },
            control_grants::RequestId("g-timed".into()),
            control_grants::UnixSeconds(now),
        )
        .unwrap();
    state
        .grants
        .ask(
            &control_grants::Chat(chat.clone()),
            crate::grants::Access::Google {
                file: FileId::Document(DocumentId::try_from("1AbCdEfGhIjKlMnOpQrStUvWxYz0123456789_-abcd").unwrap()),
                mode: Mode::Read,
            },
            control_grants::RequestId("g-doc".into()),
            control_grants::UnixSeconds(now),
        )
        .unwrap();

    let store = Store::new(state);
    let spawner = crate::test_support::threads();
    let mut effects = Vec::new();

    // Invalid seconds values and seconds on non-WebOrigin grants fail closed without mutating state.
    for bad in [
        json!({"kind": "grant", "chat": chat, "request": "g-standing", "decision": "allow", "seconds": 0}),
        json!({"kind": "grant", "chat": chat, "request": "g-standing", "decision": "allow", "seconds": -2}),
        json!({"kind": "grant", "chat": chat, "request": "g-standing", "decision": "allow", "seconds": 3601}),
        json!({"kind": "grant", "chat": chat, "request": "g-standing", "decision": "deny", "seconds": -1}),
        json!({"kind": "grant", "chat": chat, "request": "g-doc", "decision": "allow", "seconds": -1}),
    ] {
        assert!(
            gate_decide_with_save(&store, &spawner, &bad, &mut effects, crate::store::scripted::durable,).is_err(),
            "must reject {bad}"
        );
    }
    store
        .read(|state| {
            assert!(state.web_grants.is_empty());
            assert_eq!(state.grants.waiting().count(), 3);
        })
        .unwrap();

    // `seconds: -1` issues a standing grant and wakes the waiting idle chat.
    let standing = gate_decide_with_save(
        &store,
        &spawner,
        &json!({"kind": "grant", "chat": chat, "request": "g-standing", "decision": "allow", "seconds": -1}),
        &mut effects,
        crate::store::scripted::durable,
    )
    .unwrap();
    assert_eq!(standing["ok"], true);
    assert_eq!(standing["decision"], "allow");
    assert!(standing["message"].as_str().unwrap().contains("standing"), "{standing}");
    store
        .read(|state| {
            assert_eq!(state.web_grants.len(), 1);
            assert!(state.web_grants[0].is_standing());
            assert_eq!(state.runtime.runs.len(), 2);
            assert_eq!(state.runtime.runs[1].status, crate::runtime::RunStatus::Queued);
            assert_eq!(state.chats[0].messages[1].text, "/grant allow g-standing standing");
        })
        .unwrap();

    // Explicit timed `seconds: 1800` issues a non-standing timed grant.
    let timed = gate_decide_with_save(
        &store,
        &spawner,
        &json!({"kind": "grant", "chat": chat, "request": "g-timed", "decision": "allow", "seconds": 1800}),
        &mut effects,
        crate::store::scripted::durable,
    )
    .unwrap();
    assert_eq!(timed["ok"], true);
    store
        .read(|state| {
            assert_eq!(state.web_grants.len(), 2);
            assert!(state.web_grants[0].is_standing());
            assert!(!state.web_grants[1].is_standing());
        })
        .unwrap();
}

#[test]
fn gates_list_returns_typed_ids_and_metadata_for_port_and_bot_gates() {
    fn list_gates(state: &State) -> Value {
        crate::inference::Gates::of(state, crate::design::UnixSeconds::now()).authorized()
    }

    let (mut state, run_id, chat) = crate::ports::tests::pending_fixture();
    let child = crate::chat::create(&mut state);
    state.chats.last_mut().unwrap().parent_chat = Some(chat.clone());
    state.chats.last_mut().unwrap().room = Some(format!("general/{chat}"));
    crate::chat::send(&mut state, &child, "Watch the room", "test").unwrap();
    let bot_request_id = crate::bots::persona_request(
        &mut state,
        &chat,
        &run_id,
        &child,
        &[control_context::persona::Behaviour::Room],
    )
    .expect("pending bot request created");

    let listed = list_gates(&state);
    assert_eq!(listed["count"], 2, "{listed}");
    let gates = listed["gates"].as_array().unwrap();

    let port = gates.iter().find(|g| g["kind"] == "port").expect("port gate");
    let port_id = port["id"].as_str().expect("port id string");
    assert!(!port_id.is_empty());
    assert_eq!(port["request"], port_id);
    assert_eq!(port["chat_id"], chat);
    assert_eq!(port["chat"], chat);
    assert_eq!(port["name"], "echo");
    assert_eq!(port["direction"], "egress");
    assert_eq!(port["service_id"], "svc-a");
    assert!(port["service_port"].as_u64().is_some());
    assert!(port["subject"].as_str().is_some_and(|s| s.starts_with("127.0.0.1:")));
    assert!(port["detail"].as_str().is_some_and(|s| s.contains("echo")));
    assert_eq!(port["loopback_required"], true);

    let bot = gates.iter().find(|g| g["kind"] == "bot").expect("bot gate");
    assert_eq!(bot["id"], bot_request_id);
    assert_eq!(bot["request"], bot_request_id);
    assert_eq!(bot["chat_id"], child);
    assert_eq!(bot["chat"], child);
    assert_eq!(bot["requester"], chat);
    assert_eq!(bot["room"], true);
    assert_eq!(bot["judge"], false);
    assert!(bot["subject"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(bot["detail"].as_str().is_some_and(|s| s.contains("room messages")));

    // Round-trip: decide both gates using the exact IDs surfaced by `control.gates.list`.
    let store = Store::new(state);
    let spawner = crate::test_support::threads();
    let mut effects = Vec::new();
    let port_decided = gate_decide_with_save(
        &store,
        &spawner,
        &json!({
            "kind": "port",
            "chat": port["chat_id"],
            "request": port["id"],
            "decision": "deny",
        }),
        &mut effects,
        crate::store::scripted::durable,
    )
    .expect("port gate decide succeeds with listed id");
    assert_eq!(port_decided["ok"], true);
    assert_eq!(port_decided["request"], port_id);

    let bot_decided = gate_decide_with_save(
        &store,
        &spawner,
        &json!({
            "kind": "bot",
            "chat": bot["chat_id"],
            "request": bot["id"],
            "decision": "allow",
        }),
        &mut effects,
        crate::store::scripted::durable,
    )
    .expect("bot gate decide succeeds with listed id");
    assert_eq!(bot_decided["ok"], true);
    assert_eq!(bot_decided["request"], bot_request_id);

    store
        .read(|state| {
            let after = list_gates(state);
            assert_eq!(after["count"], 0, "{after}");
        })
        .unwrap();
}

#[test]
fn gates_list_fails_closed_for_bot_requests_with_missing_or_unauthorized_requester() {
    fn list_gates(state: &State) -> Value {
        crate::inference::Gates::of(state, crate::design::UnixSeconds::now()).authorized()
    }

    let mut state = State::default();
    let unauth_req = crate::chat::create(&mut state);
    let target_a = crate::chat::create(&mut state);
    state.chats.iter_mut().find(|c| c.id == unauth_req).unwrap().actor = crate::identity::Actor::Unknown;
    state.chats.iter_mut().find(|c| c.id == target_a).unwrap().room = Some(format!("general/{unauth_req}"));
    crate::bots::persona_request(
        &mut state,
        &unauth_req,
        "origin-unauth",
        &target_a,
        &[control_context::persona::Behaviour::Room],
    )
    .expect("unauthorized requester bot request filed");

    let target_b = crate::chat::create(&mut state);
    state.chats.iter_mut().find(|c| c.id == target_b).unwrap().room = Some(format!("general/{target_b}"));
    crate::bots::persona_request(
        &mut state,
        "c-deleted-requester",
        "origin-missing",
        &target_b,
        &[control_context::persona::Behaviour::Room],
    )
    .expect("orphaned requester bot request filed");

    let listed = list_gates(&state);
    assert_eq!(
        listed["count"], 0,
        "must fail closed for missing/unauthorized requester: {listed}"
    );
}

#[test]
fn refused_parent_answer_restores_the_child_transcript_and_waiting_run() {
    let (mut state, child) = crate::design::tests::paused();
    let root = crate::chat::create(&mut state);
    state.chats.iter_mut().find(|s| s.id == child).unwrap().parent_chat = Some(root.clone());
    let request = state.runtime.runs[0].question.as_ref().unwrap().id.to_string();
    let before = serde_json::to_vec(&state).unwrap();
    let store = Store::new(state);
    let error = gate_decide_with_save(
        &store,
        &crate::test_support::threads(),
        &json!({"kind": "question", "chat": root, "request": request, "answer": "1"}),
        &mut Vec::new(),
        crate::store::scripted::refused,
    )
    .unwrap_err();
    assert_eq!(error, "Could not save decision.");
    assert_eq!(serde_json::to_vec(&*store.guard().unwrap()).unwrap(), before);
}
