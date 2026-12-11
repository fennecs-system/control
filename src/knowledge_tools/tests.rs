use super::*;

#[test]
fn flat_and_nested_note_proposals_are_equivalent_and_strict() {
    let flat = json!({"name":"New", "body":"text", "description":"Summary", "type":"project", "folder":"Work", "reason":"record it", "chat":"chat"});
    let nested = json!({"note":{"name":"New", "body":"text", "description":"Summary", "type":"project", "folder":"Work"}, "reason":"record it", "chat":"chat"});
    let (a, chat_a) = Proposed::parse(&[], &flat).unwrap();
    let (b, chat_b) = Proposed::parse(&[], &nested).unwrap();
    assert_eq!(chat_a, chat_b);
    let (Proposed::Note(a, reason_a), Proposed::Note(b, reason_b)) = (a, b) else {
        panic!("expected notes")
    };
    assert!(a == b);
    assert_eq!(reason_a, reason_b);
    for mut input in [flat, nested.clone()] {
        input["unexpected"] = json!(true);
        assert!(Proposed::parse(&[], &input).is_err());
    }
    let mut input = nested;
    input["note"]["unexpected"] = json!(true);
    assert!(Proposed::parse(&[], &input).is_err());
}
#[test]
fn folder_management_is_operator_only_and_proposals_keep_the_requested_folder() {
    let (mut state, id) = fixture();
    assert!(
        worker(
            &mut state,
            &id,
            "control_knowledge_folder_create",
            &json!({"path":"Private"}),
            "folder-test",
            |_| panic!("worker wrote a folder")
        )
        .is_err()
    );
    assert!(
        worker(
            &mut state,
            &id,
            "control_knowledge_move",
            &json!({"id":"document:selected","revision":3,"folder":"Private"}),
            "move-test",
            |_| panic!("worker moved an accepted note")
        )
        .is_err()
    );
    let (proposed, _) = Proposed::parse(
        &state.documents,
        &json!({"note":{"name":"New","body":"text","folder":"Work/Control"},"reason":"group the work"}),
    )
    .unwrap();
    let Proposed::Note(change, _) = proposed else {
        panic!("expected a note")
    };
    assert_eq!(change.folder.as_deref(), Some("Work/Control"));
    let (_, note) = crate::knowledge::admit_note(&state.documents, &change, "new".into(), 1).unwrap();
    assert_eq!(note.folder, change.folder);
    assert_eq!(note.body, "text");
}
use crate::runtime::RunStatus;
fn fixture() -> (State, String) {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &chat, "Check knowledge", "test").unwrap();
    let run = &mut state.runtime.runs[0];
    run.status = RunStatus::Running;
    run.attempts.push(crate::usage::Attempt {
        workspace_id: Some("knowledge-attempt".into()),
        ..Default::default()
    });
    *run.context = Some(control_context::Resolved {
        documents: vec![control_context::DocumentInput {
            id: "selected".into(),
            title: "Selected.md".into(),
            revision: 2,
            body: "Old captured café 🐾".into(),
        }],
        ..Default::default()
    });
    let id = run.id().as_str().to_owned();
    state.documents.push(
        crate::knowledge::Document {
            id: "selected".into(),
            title: "Selected.md".into(),
            revision: 3,
            body: "New live body".into(),
            saved_at: None,
            folder: None,
        }
        .into(),
    );
    state.documents.push(
        crate::knowledge::Document {
            id: "unselected".into(),
            title: "Unselected.md".into(),
            revision: 1,
            body: "Private draft".into(),
            saved_at: None,
            folder: None,
        }
        .into(),
    );
    (state, id)
}
fn input() -> Value {
    json!({"claim":"A useful fact","evidence":"artifact:checked-result","scope":"fixture revision 2","validity":"recheck after source changes"})
}
#[test]
fn captured_documents_are_immutable_and_unselected_notes_are_not_readable() {
    let (state, id) = fixture();
    let run = state.runtime.runs.get(&id).unwrap();
    assert!(
        read(
            &state.documents,
            &state.collective.proposals,
            Some(run),
            "control_knowledge_read",
            &json!({"id":"document:unselected"})
        )
        .is_err()
    );
    let first = read(
        &state.documents,
        &state.collective.proposals,
        Some(run),
        "control_knowledge_read",
        &json!({"id":"document:selected","offset":13,"limit":5}),
    )
    .unwrap();
    assert_eq!(first["body"], "café ");
    assert_eq!(first["next_offset"], 18);
    assert_eq!(first["revision"], 2);
    assert_eq!(first["admitted"], false);
    let last = read(
        &state.documents,
        &state.collective.proposals,
        Some(run),
        "control_knowledge_read",
        &json!({"id":"document:selected","offset":18}),
    )
    .unwrap();
    assert_eq!(last["body"], "🐾");
    assert!(last["next_offset"].is_null());
    assert_eq!(
        read(
            &state.documents,
            &state.collective.proposals,
            None,
            "control_knowledge_read",
            &json!({"id":"document:selected"})
        )
        .unwrap()["body"],
        "New live body"
    );
    assert_eq!(
        read(
            &state.documents,
            &state.collective.proposals,
            Some(run),
            "control_knowledge_search",
            &json!({"query":"live"})
        )
        .unwrap()["results"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}
#[test]
fn proposal_checkpoint_retries_provenance_and_operator_admission() {
    let (mut state, id) = fixture();
    let args = input();
    assert!(
        worker(&mut state, &id, "control_knowledge_propose", &args, "request-1", |_| {
            Err(io::Error::other("full"))
        })
        .is_err()
    );
    assert!(state.collective.proposals.is_empty());
    let value = worker(&mut state, &id, "control_knowledge_propose", &args, "request-1", |_| {
        Ok(())
    })
    .unwrap();
    assert_eq!(value["status"], "pending");
    assert!(state.documents.iter().all(|doc| doc.body != "A useful fact"));
    worker(&mut state, &id, "control_knowledge_propose", &args, "request-1", |_| {
        panic!("Retry must not persist twice")
    })
    .unwrap();
    assert_eq!(state.collective.proposals.len(), 1);
    let source = state.collective.proposals[0].source.as_ref().unwrap();
    assert_eq!(source.run.as_deref(), Some(id.as_str()));
    assert_eq!(source.attempt.as_deref(), Some("knowledge-attempt"));
    assert_eq!(source.documents, vec![("selected".into(), 2)]);
    let mut changed = args;
    changed["claim"] = json!("Another claim");
    assert!(
        worker(
            &mut state,
            &id,
            "control_knowledge_propose",
            &changed,
            "request-1",
            |_| Ok(())
        )
        .is_err()
    );
    assert!(
        read(
            &state.documents,
            &state.collective.proposals,
            None,
            "control_knowledge_read",
            &json!({"id":"claim:0"})
        )
        .is_err()
    );
    let fields = [("id".into(), "0".into()), ("decision".into(), "accepted".into())]
        .into_iter()
        .collect();
    assert!(review_action(&mut state, "/review", &fields, 0, |_| Err(io::Error::other("full"))).is_err());
    assert_eq!(state.collective.proposals[0].status, ProposalStatus::Pending);
    review_action(&mut state, "/review", &fields, 0, |_| Ok(())).unwrap();
    let serialized = serde_json::to_vec(&state).unwrap();
    let restored: State = serde_json::from_slice(&serialized).unwrap();
    let accepted = read(
        &restored.documents,
        &restored.collective.proposals,
        None,
        "control_knowledge_read",
        &json!({"id":"claim:0"}),
    )
    .unwrap();
    assert_eq!(accepted["admitted"], true);
    assert_eq!(accepted["evidence"], "artifact:checked-result");
    assert_eq!(accepted["source"]["run"], id);
    assert!(
        crate::knowledge::render(
            &restored.documents,
            &restored.collective,
            crate::knowledge::Request::from(&crate::fields("mode=review"))
        )
        .contains("artifact:checked-result")
    );
}
#[test]
fn validation_bounds_and_authority_fail_closed() {
    let (mut state, id) = fixture();
    for args in [
        json!({"query":""}),
        json!({"query":"x","limit":11}),
        json!({"query":"x".repeat(201)}),
        json!({"query":"x","extra":true}),
    ] {
        assert!(
            read(
                &state.documents,
                &state.collective.proposals,
                None,
                "control_knowledge_search",
                &args
            )
            .is_err()
        );
    }
    for args in [
        json!({"id":"document:selected","limit":4001}),
        json!({"id":"document:selected","offset":32001}),
    ] {
        assert!(
            read(
                &state.documents,
                &state.collective.proposals,
                None,
                "control_knowledge_read",
                &args
            )
            .is_err()
        );
    }
    let mut args = input();
    args["claim"] = json!("x".repeat(281));
    assert!(worker(&mut state, &id, "control_knowledge_propose", &args, "one", |_| Ok(())).is_err());
    args = input();
    args["chat"] = json!("another-chat");
    assert!(worker(&mut state, &id, "control_knowledge_propose", &args, "one", |_| Ok(())).is_err());
    state.runtime.runs[0].actor = Actor::Unknown;
    assert!(
        worker(
            &mut state,
            &id,
            "control_knowledge_search",
            &json!({"query":"captured"}),
            "one",
            |_| Ok(())
        )
        .is_err()
    );
    state.runtime.runs[0].actor = Actor::LocalOperator;
    state.runtime.runs[0].status = RunStatus::Completed;
    assert!(
        worker(
            &mut state,
            &id,
            "control_knowledge_propose",
            &input(),
            "one",
            |_| Ok(())
        )
        .is_err()
    );
    assert!(state.collective.proposals.is_empty());
}
#[test]
fn local_proposals_name_an_operator_chat_or_the_decisions_dm_and_are_retry_safe() {
    let (mut state, _) = fixture();
    let chat = state.chats[0].id.clone();
    let mut args = input();
    // Without a chat the proposal waits in the operator's Decisions DM.
    let desk = local(&mut state, "control_knowledge_propose", &args, |_| Ok(())).unwrap();
    assert_eq!(desk["chat"].as_str(), crate::design::desk(&state));
    args["claim"] = json!("Another useful fact");
    args["chat"] = json!(chat);
    local(&mut state, "control_knowledge_propose", &args, |_| Ok(())).unwrap();
    local(&mut state, "control_knowledge_propose", &args, |_| {
        panic!("Duplicate persistence")
    })
    .unwrap();
    assert_eq!(state.collective.proposals.len(), 2);
    state.chats.iter_mut().find(|c| c.id == chat).unwrap().actor = Actor::Unknown;
    assert!(local(&mut state, "control_knowledge_propose", &args, |_| Ok(())).is_err());
}
#[test]
fn operator_mcp_routes_reads_and_advertises_all_knowledge_schemas() {
    let (mut state, _) = fixture();
    let listed = crate::session_http::rpc(&mut state, &json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}));
    let names = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect::<Vec<_>>();
    for name in [
        "control_knowledge_search",
        "control_knowledge_read",
        "control_knowledge_propose",
    ] {
        assert!(names.contains(&name));
    }
    let response = crate::session_http::rpc(
        &mut state,
        &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"control_knowledge_read","arguments":{"id":"document:selected"}}}),
    );
    assert_eq!(response["result"]["isError"], false);
    assert_eq!(response["result"]["structuredContent"]["data"]["body"], "New live body");
}
#[test]
fn multiword_search_is_order_independent_and_requires_every_term() {
    let (mut state, _) = fixture();
    state.documents[0].title = "Signal repeater.md".into();
    state.documents[0].body = "The delay of a repeater is configurable. CAFÉ".into();
    for query in [
        "repeater delay",
        "delay repeater",
        "  REPEATER   delay  ",
        "café repeater",
    ] {
        let value = read(
            &state.documents,
            &state.collective.proposals,
            None,
            "control_knowledge_search",
            &json!({"query":query}),
        )
        .unwrap();
        assert_eq!(value["results"].as_array().unwrap().len(), 1, "{query}");
        assert_eq!(value["results"][0]["id"], "document:selected");
    }
    let missing = read(
        &state.documents,
        &state.collective.proposals,
        None,
        "control_knowledge_search",
        &json!({"query":"repeater missing"}),
    )
    .unwrap();
    assert!(missing["results"].as_array().unwrap().is_empty());
}
#[test]
fn search_result_count_and_proposal_storage_are_bounded() {
    let (mut state, id) = fixture();
    for index in 0..30 {
        state.documents.push(
            crate::knowledge::Document {
                id: format!("test-{index}"),
                title: "Match".into(),
                body: "match".repeat(1000),
                revision: 1,
                saved_at: None,
                folder: None,
            }
            .into(),
        );
    }
    let results = read(
        &state.documents,
        &state.collective.proposals,
        None,
        "control_knowledge_search",
        &json!({"query":"match"}),
    )
    .unwrap();
    assert_eq!(results["results"].as_array().unwrap().len(), 10);
    assert!(results.to_string().len() < 4000);
    for index in 0..MAX_PROPOSALS {
        let mut args = input();
        args["claim"] = json!(format!("Fact {index}"));
        worker(
            &mut state,
            &id,
            "control_knowledge_propose",
            &args,
            &format!("request-{index}"),
            |_| Ok(()),
        )
        .unwrap();
    }
    assert!(
        worker(
            &mut state,
            &id,
            "control_knowledge_propose",
            &input(),
            "overflow",
            |_| Ok(())
        )
        .is_err()
    );
    assert_eq!(state.collective.proposals.len(), MAX_PROPOSALS);
}
#[test]
fn a_proposal_is_an_operator_request_decided_only_through_review() {
    use control_client::{
        channel,
        operator::{self, Command, Kind},
    };
    let (mut state, id) = fixture();
    let chat = state.runtime.runs[0].chat_id.clone().unwrap();
    worker(
        &mut state,
        &id,
        "control_knowledge_propose",
        &input(),
        "request-1",
        |_| Ok(()),
    )
    .unwrap();
    // Proposing pauses nothing: the worker's turn keeps running and asks no question.
    assert!(state.runtime.runs[0].status == RunStatus::Running && state.runtime.runs[0].question.is_none());
    let groups = crate::chat::pending_requests(&state);
    let group = groups
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["chat_id"] == chat.as_str())
        .unwrap();
    let pending = operator::pending(group);
    let request = pending.iter().find(|p| p.kind == Kind::Knowledge).unwrap();
    assert!(
        request.id == "claim:0" && request.body.contains("artifact:checked-result"),
        "{request:?}"
    );
    // The TUI reads the chat view; Discord forwards it with older settings too.
    assert_eq!(
        operator::pending(&crate::chat::detail(&state, &chat).unwrap())[0].kind,
        Kind::Knowledge
    );
    assert!(
        channel::Settings {
            enabled: true,
            kinds: vec![Kind::Question],
            ..Default::default()
        }
        .forwards(&chat, Kind::Knowledge)
    );
    let structured = channel::request::request(&channel::Settings::default(), "DM", "/dm", request, group);
    assert_eq!(
        structured.actions.iter().map(|a| a.id).collect::<Vec<_>>(),
        ["allow", "deny", "open"]
    );
    assert_eq!(channel::request::reply(Kind::Knowledge, "allow"), Some("accept"));
    assert_eq!(
        operator::reply(request, "accept").unwrap(),
        Command::Knowledge {
            id: "claim:0".into(),
            accept: true
        }
    );
    assert_eq!(
        operator::reply(request, "deny").unwrap(),
        operator::knowledge("/knowledge reject claim:0").unwrap()
    );
    // A reply posts the Knowledge → Review form, so both change one state.
    let review = |state: &mut State, body: &str| {
        let out = crate::knowledge::handle(
            state,
            crate::storage::save,
            "POST",
            "/review",
            &Default::default(),
            body.as_bytes(),
            crate::Sidebar::Open,
        )
        .unwrap()
        .into_bytes();
        String::from_utf8(out).unwrap()
    };
    assert!(review(&mut state, "id=0&decision=rejected&response=json").starts_with("HTTP/1.1 200"));
    assert_eq!(state.collective.proposals[0].status, ProposalStatus::Rejected);
    assert!(crate::chat::pending_requests(&state).as_array().unwrap().is_empty());
    // A stale or double decision is refused from either surface.
    let again = review(&mut state, "id=0&decision=accepted&response=json");
    assert!(
        again.starts_with("HTTP/1.1 409") && again.contains("no longer pending"),
        "{again}"
    );
    assert!(review(&mut state, "id=0&decision=accepted").starts_with("HTTP/1.1 409"));
    assert_eq!(state.collective.proposals[0].status, ProposalStatus::Rejected);
}
fn note(name: &str, body: &str) -> Value {
    json!({"note":{"name":name,"body":body,"description":"What it holds","type":"project"},"reason":"Keep it in Control"})
}
fn accept(state: &mut State, id: &str, save: impl FnOnce(&mut State) -> io::Result<()>) -> Result<(), &'static str> {
    let fields = [
        ("id".into(), id.trim_start_matches("claim:").into()),
        ("decision".into(), "accepted".into()),
    ]
    .into_iter()
    .collect();
    review_action(state, "/review", &fields, 1_700_000_000, save)
}
fn call(state: &mut State, name: &str, args: Value) -> Result<Value, &'static str> {
    local(state, name, &args, |_| Ok(()))
}
#[test]
fn a_note_proposal_writes_nothing_until_the_operator_accepts_it() {
    let (mut state, _) = fixture();
    let before = serde_json::to_string(&*state.documents).unwrap();
    let proposed = call(
        &mut state,
        "control_knowledge_propose",
        note("merge-workflow", "Run checks, then [[Selected]] and [[later-note]]."),
    )
    .unwrap();
    assert_eq!(proposed["status"], "pending");
    let id = proposed["id"].as_str().unwrap().to_owned();
    // Pending: no document, not readable, not searchable, but listed as the caller's.
    assert_eq!(serde_json::to_string(&*state.documents).unwrap(), before);
    assert!(call(&mut state, "control_knowledge_read", json!({"name":"merge-workflow"})).is_err());
    assert!(call(&mut state, "control_knowledge_read", json!({"id":id})).is_err());
    let searched = call(&mut state, "control_knowledge_search", json!({"query":"checks"})).unwrap();
    assert!(searched["results"].as_array().unwrap().is_empty(), "{searched}");
    let mine = call(&mut state, "control_knowledge_proposals", json!({})).unwrap();
    assert_eq!(mine["proposals"][0]["id"], id.as_str());
    assert_eq!(mine["proposals"][0]["status"], "pending");
    assert_eq!(mine["proposals"][0]["kind"], "note");
    let looked = call(&mut state, "control_knowledge_lookup", json!({"name":"merge-workflow"})).unwrap();
    assert!(
        looked["found"].is_null() && looked["pending_proposals"][0] == id.as_str(),
        "{looked}"
    );
    // Shown to the operator as a request in the Decisions DM, with the note.
    let desk = crate::design::desk(&state).unwrap().to_owned();
    let pending = pending_json(
        &state.collective.proposals,
        crate::chat::Lineage::of(&state.chats),
        &desk,
    );
    assert!(pending[0]["note_body"].as_str().unwrap().contains("[[later-note]]"));
    assert!(pending_panel(&pending).contains("Proposed note"));

    // A failed checkpoint leaves both the proposal and the documents as they were.
    assert!(accept(&mut state, &id, |_| Err(io::Error::other("full"))).is_err());
    assert_eq!(serde_json::to_string(&*state.documents).unwrap(), before);
    assert_eq!(state.collective.proposals[0].status, ProposalStatus::Pending);
    accept(&mut state, &id, |_| Ok(())).unwrap();
    let read = call(
        &mut state,
        "control_knowledge_read",
        json!({"name":"Merge-Workflow.md"}),
    )
    .unwrap();
    assert_eq!(read["revision"], 1);
    assert_eq!(read["type"], "project");
    assert_eq!(read["description"], "What it holds");
    assert_eq!(read["path"], "project/merge-workflow");
    let searched = call(&mut state, "control_knowledge_search", json!({"query":"checks"})).unwrap();
    assert_eq!(searched["results"][0]["title"], "merge-workflow.md");
    // The note proposal is not an admitted claim of its own.
    assert_eq!(searched["results"].as_array().unwrap().len(), 1);
    let looked = call(
        &mut state,
        "control_knowledge_lookup",
        json!({"name":"project/later-note"}),
    )
    .unwrap();
    assert!(looked["found"].is_null());
    assert_eq!(looked["backlinks"][0]["name"], "merge-workflow");
    let looked = call(&mut state, "control_knowledge_lookup", json!({"name":"selected"})).unwrap();
    assert_eq!(looked["backlinks"][0]["name"], "merge-workflow");
    let listed = call(&mut state, "control_knowledge_list", json!({"type":"project"})).unwrap();
    assert_eq!(listed["total"], 1);
    assert_eq!(listed["entries"][0]["unresolved"], json!(["later-note"]));
    let decided = call(&mut state, "control_knowledge_proposals", json!({"status":"accepted"})).unwrap();
    assert_eq!(decided["proposals"][0]["id"], id.as_str());
}
#[test]
fn a_note_update_names_the_current_revision_and_a_stale_one_is_refused() {
    let (mut state, _) = fixture();
    // An existing note needs its revision; a new one must not give one.
    assert!(call(&mut state, "control_knowledge_propose", note("Selected", "x")).is_err());
    let mut wrong = note("Selected", "x");
    wrong["base_revision"] = json!(2);
    assert!(call(&mut state, "control_knowledge_propose", wrong).is_err());
    let mut fresh = note("brand-new", "x");
    fresh["base_revision"] = json!(1);
    assert!(call(&mut state, "control_knowledge_propose", fresh).is_err());
    // Front matter in the body and as fields at once is ambiguous.
    let both = note("other", "---\ntype: user\n---\nx");
    assert!(call(&mut state, "control_knowledge_propose", both).is_err());

    let mut update = note("Selected", "Updated body");
    update["base_revision"] = json!(3);
    let first = call(&mut state, "control_knowledge_propose", update.clone()).unwrap();
    // A second update from the same revision waits for the first.
    update["note"]["body"] = json!("Another body");
    assert!(call(&mut state, "control_knowledge_propose", update).is_err());
    // The operator edits the note meanwhile: accepting would overwrite it.
    state.documents[0].revision = 4;
    state.documents[0].body = "Operator edit".into();
    let id = first["id"].as_str().unwrap();
    assert_eq!(accept(&mut state, id, |_| Ok(())), Err(crate::knowledge::NOTE_STALE));
    assert_eq!(state.documents[0].body, "Operator edit");
    assert_eq!(state.collective.proposals[0].status, ProposalStatus::Pending);
    state.documents[0].revision = 3;
    accept(&mut state, id, |_| Ok(())).unwrap();
    assert_eq!(state.documents[0].revision, 4);
    assert!(state.documents[0].body.ends_with("Updated body"));
    assert_eq!(state.documents[0].id, "selected");
}
#[test]
fn rejecting_a_note_proposal_writes_nothing() {
    let (mut state, _) = fixture();
    let proposed = call(&mut state, "control_knowledge_propose", note("rejected-note", "x")).unwrap();
    let fields = [("id".into(), "0".into()), ("decision".into(), "rejected".into())]
        .into_iter()
        .collect();
    review_action(&mut state, "/review", &fields, 0, |_| Ok(())).unwrap();
    assert_eq!(state.documents.len(), 2);
    let mine = call(&mut state, "control_knowledge_proposals", json!({})).unwrap();
    assert_eq!(mine["proposals"][0]["id"], proposed["id"]);
    assert_eq!(mine["proposals"][0]["status"], "rejected");
    // Rejected, it may be proposed again.
    call(&mut state, "control_knowledge_propose", note("rejected-note", "y")).unwrap();
}
