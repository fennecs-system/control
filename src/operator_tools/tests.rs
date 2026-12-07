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
    assert_eq!(graph["edges"][0], json!({"from": "doc-1", "to": "doc-2"}));
    assert_eq!(graph["unresolved"][0], json!({"from": "doc-1", "target": "ghost"}));
    assert_eq!(graph["orphans"], json!(["doc-3"]));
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
    assert!(
        knowledge_save(&mut state, &json!({"name": "Architecture", "body": "Overwrite"})).is_err()
    );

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
    let (updated, _) = limits_set(&mut state, &json!({"max_parallel_runs": 6, "local_agent_steps": 48}))
        .expect("valid limits");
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
