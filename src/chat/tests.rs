use super::*;
use crate::runtime::RunStatus;

// The host preparation API is read-only. Fixtures explicitly publish its result.
fn enqueue_continuation(
    state: &mut State,
    chat: &str,
    from: usize,
    objective: String,
    kind: RunKind,
    source: &str,
) -> Result<String, ContinuationError> {
    let run = continuation(state, chat, from, objective, kind, source)?;
    let id = run.id().as_str().to_owned();
    state.runtime.runs.push(run);
    state.runtime.notice = "Run queued.".into();
    crate::worker::wake();
    Ok(id)
}

#[test]
fn preparing_a_continuation_does_not_publish_or_change_state() {
    let mut state = State::default();
    let chat = create(&mut state);
    send(&mut state, &chat, "Original task", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Completed;
    let before = serde_json::to_vec(&state).unwrap();
    let run = continuation(&state, &chat, 0, "Continue".into(), RunKind::PortDecision, "test").unwrap();
    assert_eq!(run.chat_id.as_deref(), Some(chat.as_str()));
    assert_eq!(run.status, RunStatus::Queued);
    assert_eq!(serde_json::to_vec(&state).unwrap(), before);
}

#[test]
fn a_follow_up_turn_carries_the_runs_settings_and_merged_grants() {
    let mut state = State::default();
    let chat = create(&mut state);
    send(&mut state, &chat, "Original task", "test").unwrap();
    let origin = &mut state.runtime.runs[0];
    origin.status = RunStatus::Completed;
    origin.target.model = Some("model-a".into());
    origin.lenses = Some(vec!["lens-a".into()]);
    let origin_id = origin.id().as_str().to_owned();
    let grant = |id: &str| {
        serde_json::from_value::<crate::services::Grant>(
            json!({"id":id,"owner":{"node":"node-a","chat":chat},"generation":1}),
        )
        .unwrap()
    };
    let mut follow_up = FollowUp::from(&state, &state.runtime.runs[0]);
    assert!(follow_up.grants.is_empty(), "no service is accessible to the run");
    follow_up.grant([grant("svc-a"), grant("svc-b")]);
    follow_up.grant([grant("svc-b"), grant("svc-c")]);
    let (run, _) = follow_up
        .enqueue(
            &mut state,
            &chat,
            "Follow up".into(),
            RunKind::AgentMessage,
            "test",
            crate::application::runs::Tx::at(crate::ids::stamp()),
        )
        .unwrap();
    assert_eq!(
        (run.chat_id.as_deref(), run.objective.as_str(), run.status.as_str()),
        (Some(chat.as_str()), "Follow up", "queued")
    );
    assert_eq!(
        (run.target.model.as_deref(), run.lenses.clone()),
        (Some("model-a"), Some(vec!["lens-a".to_owned()]))
    );
    assert_eq!(
        run.persona.as_ref().map(|persona| persona.root.as_str()),
        Some(origin_id.as_str()),
        "the origin's lineage"
    );
    assert_eq!(
        run.resource_grants,
        vec![grant("svc-a"), grant("svc-b"), grant("svc-c")],
        "deduplicated in order"
    );
    assert_eq!(state.runtime.runs.len(), 2);
}

#[test]
fn invalid_continuation_input_leaves_the_queue_and_notice_unchanged() {
    let mut state = State::default();
    state.runtime.enqueue("original".into(), RunKind::Task, "test");
    state.runtime.runs[0].status = RunStatus::Completed;
    state.runtime.notice = "unchanged".into();
    for objective in [
        String::new(),
        "x".repeat(control_context::limits::CHAT_MESSAGE_CHARS + 1),
    ] {
        assert!(enqueue_continuation(&mut state, "chat", 0, objective, RunKind::PortDecision, "test").is_err());
        assert_eq!(state.runtime.runs.len(), 1);
        assert_eq!(state.runtime.notice, "unchanged");
    }
}

#[test]
#[ignore = "release continuation benchmark and perf fixture; synthetic state, no model calls"]
fn profile_continuation_admission() {
    use std::{hint::black_box, time::Instant};
    let rounds = std::env::var("CONTROL_CONTINUATION_ROUNDS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(100)
        .clamp(1, 100_000);
    for retained in [16, 1024, 20_001] {
        let mut state = State::default();
        state.runtime.enqueue("original".into(), RunKind::Task, "fixture");
        let mut origin = state.runtime.runs.pop().unwrap();
        origin.status = RunStatus::Completed;
        origin.target.model = Some("captured-model".into());
        origin.chat_id = Some("chat".into());
        state.runtime.runs = (0..retained)
            .map(|index| {
                let mut run = origin.clone();
                run = run.with_id(format!("run-{index}"));
                run.queue_order = index as u64;
                run
            })
            .collect();
        let mut samples = Vec::new();
        for batch in 0..11 {
            let start = Instant::now();
            for _ in 0..rounds {
                let id = enqueue_continuation(
                    black_box(&mut state),
                    "chat",
                    0,
                    "continue".into(),
                    RunKind::PortDecision,
                    "fixture",
                )
                .unwrap();
                black_box(id);
                black_box(state.runtime.runs.pop().unwrap());
            }
            if batch != 0 {
                samples.push(start.elapsed().as_nanos() / rounds as u128);
            }
        }
        samples.sort_unstable();
        println!(
            "{}",
            json!({"case":"continuation_admission", "retained":retained,
            "median_ns":(samples[4]+samples[5])/2, "min_ns":samples[0], "max_ns":samples[9], "rounds":rounds})
        );
    }
}
#[test]
fn long_unicode_messages_reach_runs_and_reject_overflow_without_changes() {
    let mut state = State::default();
    let id = create(&mut state);
    let text = format!("{} END", "🦊".repeat(control_context::limits::CHAT_MESSAGE_CHARS - 4));
    tool(&mut state, "control_chat_send", &json!({"id":id,"message":text})).unwrap();
    assert_eq!(state.chats[0].messages[0].text, text);
    assert_eq!(state.runtime.runs[0].objective.as_str(), text);
    for backend in [crate::backend::Backend::Codex, crate::backend::Backend::Claude] {
        state.runtime.runs[0].target.backend = backend;
        assert!(prompt(&state, state.runtime.runs[0].id()).unwrap().contains(&text));
    }
    let before = serde_json::to_vec(&state).unwrap();
    for invalid in [format!("{text}x"), format!("/spawn {text}"), format!("/btw {text}")] {
        assert!(
            tool(
                &mut state,
                "control_chat_send",
                &json!({"id":id,"message":invalid,"mode":"improve"})
            )
            .is_err()
        );
        assert_eq!(serde_json::to_vec(&state).unwrap(), before);
    }
    assert!(!render(&state, &id).unwrap().contains("maxlength='2000'"));
    assert!(!landing_mode(&state, "engineering", None, false).contains("maxlength='2000'"));
    assert_eq!(
        crate::tool_registry::lookup("control_chat_send").unwrap().definition["inputSchema"]["properties"]["message"]["maxLength"],
        control_context::limits::CHAT_MESSAGE_CHARS
    );
}

#[test]
fn long_command_objectives_keep_their_complete_tail() {
    let text = format!("{} final constraint", "λ".repeat(4000));
    for prefix in ["/spawn ", "/btw ", "/steer ", "/improve ", "!control improve "] {
        let mut state = State::default();
        let id = create(&mut state);
        send(&mut state, &id, &format!("{prefix}{text}"), "test").unwrap();
        assert_eq!(state.runtime.runs.last().unwrap().objective.as_str(), text, "{prefix}");
    }
    assert!(
        discord::direct_command(&text).is_none(),
        "Discord retains its transport-specific bound"
    );
}
#[test]
fn conversation_index_preserves_first_matches_and_missing_run_replies() {
    let mut state = State::default();
    let id = create(&mut state);
    send(&mut state, &id, "Question", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Completed;
    state.runtime.runs[0].result = "First & original".into();
    let mut duplicate = state.runtime.runs[0].clone();
    duplicate.result = "Later duplicate".into();
    state.runtime.runs.push(duplicate);
    state.chats[0].messages.push(Message {
        speaker: Default::default(),
        text: "Missing run".into(),
        run_id: Some("missing".into()),
        reply: "Retained reply".into(),
    });
    state.chats[0].messages.push(Message {
        speaker: Default::default(),
        text: "No run".into(),
        run_id: None,
        reply: "Local reply".into(),
    });
    let conversation = crate::conversation::Conversation::of(&state, &state.chats[0]);
    assert!(
        conversation.entry(0).unwrap().run.is_some()
            && conversation.entry(1).unwrap().run.is_none()
            && conversation.entry(2).unwrap().run.is_none()
    );
    let data = detail(&state, &id).unwrap();
    assert_eq!(data["messages"][0]["reply"], "First & original");
    assert_eq!(data["messages"][1]["reply"], "Retained reply");
    assert_eq!(data["messages"][2]["reply"], "Local reply");
    let html = transcript(&state, &id).unwrap().render();
    assert!(html.contains("First &amp; original") && html.contains("Retained reply") && html.contains("Local reply"));
    assert!(!html.contains("Later duplicate"));
}
#[test]
fn completed_file_diffs_are_collapsed_escaped_and_separate_from_command_logs() {
    let mut state = State::default();
    let id = create(&mut state);
    send(&mut state, &id, "Edit the file", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Completed;
    state.runtime.runs[0].attempts.push(crate::usage::Attempt {
        activity: vec![crate::usage::Activity {
            id: "workspace-diff".into(),
            kind: "file_change".into(),
            text: "1 file · +1 −1".into(),
            output: "@@ -1 +1 @@\n-old\n+<script>\n".into(),
            status: "completed".into(),
        }],
        ..crate::usage::Attempt::default()
    });
    let html = transcript(&state, &id).unwrap().render();
    let diff = html
        .split("<details ")
        .find(|tag| tag.starts_with("class='edit-diff'"))
        .unwrap()
        .split('>')
        .next()
        .unwrap();
    assert!(!diff.split_ascii_whitespace().any(|attribute| attribute == "open"));
    assert!(html.contains("diff-line diff-add'>+&lt;script&gt;"));
    assert!(html.contains("diff-line diff-remove'>-old"));
    assert!(!html.contains("<script>"));
    assert!(!html.contains("Recent activity"));
}
#[test]
fn cancel_targets_only_this_chats_pending_work_and_refreshes_until_exit() {
    let mut state = State::default();
    let parent = create(&mut state);
    send(&mut state, &parent, "Build parser", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Running;
    send(&mut state, &parent, "Add tests", "test").unwrap();
    let other = create(&mut state);
    send(&mut state, &other, "Other task", "test").unwrap();
    let other_run = state.runtime.runs[2].id().as_str().to_owned();
    assert!(send(&mut state, &parent, &format!("/cancel {other_run}"), "test").is_err());
    let revision = state.chats[0].revision;
    send(&mut state, &parent, "/cancel", "test").unwrap();
    assert_eq!(state.runtime.runs[0].status, RunStatus::Cancelling);
    assert_eq!(state.runtime.runs[1].status, RunStatus::Queued);
    assert_eq!(state.runtime.runs[2].status, RunStatus::Queued);
    assert!(state.chats[0].revision > revision);
    let html = transcript(&state, &parent).unwrap().render();
    assert!(html.contains("Stopping…") && !html.contains("http-equiv='refresh'"));
    let queued = state.runtime.runs[1].id().as_str().to_owned();
    send(&mut state, &parent, &format!("/cancel {queued}"), "test").unwrap();
    assert_eq!(state.runtime.runs[1].status, RunStatus::Cancelled);
    assert!(transcript(&state, &parent).unwrap().render().contains("Cancelled"));
    assert_eq!(state.runtime.runs.len(), 3);
}
#[test]
fn explicit_spawn_inherits_snapshot_without_workspace_authority_or_recursion() {
    let mut state = State::default();
    let parent = create(&mut state);
    state.runtime.model = Some("parent-model".into());
    send(&mut state, &parent, "Parent task", "test").unwrap();
    state.chats[0].workspace = Some("parent-output".into());
    state.chats[0].improve_mode = true;
    state.runtime.model = Some("changed-global".into());
    send(&mut state, &parent, "/spawn /improve inspect this", "test").unwrap();
    assert_eq!(state.chats.len(), 2);
    let child = &state.chats[1];
    assert_eq!(child.parent_chat.as_deref(), Some(parent.as_str()));
    assert_eq!(child.actor, state.chats[0].actor);
    assert!(!child.improve_mode);
    assert_eq!(child.workspace.as_deref(), Some("parent-output"));
    assert!(child.improve_workspace.is_none());
    assert!(state.runtime.runs[1].attempts.is_empty());
    assert!(child.fork_context.as_ref().unwrap().contains("Parent task"));
    assert_eq!(state.runtime.runs[1].action, Action::Task);
    assert_eq!(state.runtime.runs[1].objective, "/improve inspect this");
    assert_eq!(state.runtime.runs[1].target.model.as_deref(), Some("parent-model"));
    assert_eq!(child.lenses, state.runtime.runs[1].lenses);
    assert!(
        transcript(&state, &parent)
            .unwrap()
            .render()
            .contains("target='_top'>Agent conversation")
    );
    assert!(
        Page::of(&state, &child.id)
            .unwrap()
            .header_controls()
            .contains("Parent DM")
    );
    let restored: State = serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
    assert_eq!(restored.chats[1].parent_chat, child.parent_chat);
    assert_eq!(restored.chats[1].fork_context, child.fork_context);
}

#[test]
fn spawn_rejection_leaves_no_orphan_and_cannot_elevate_unknown_actor() {
    let mut state = State::default();
    let parent = create(&mut state);
    assert!(fork(&mut state, &parent, "", "test").is_err());
    state.chats[0].actor = Actor::Unknown;
    assert!(fork(&mut state, &parent, "/improve change source", "test").is_err());
    assert_eq!(state.chats.len(), 1);
    assert!(state.runtime.runs.is_empty());
    state.chats[0].actor = Actor::LocalOperator;
    for _ in 0..crate::scheduler::MAX_PENDING {
        state
            .runtime
            .enqueue_for("task".into(), RunKind::Chat, "test", Actor::LocalOperator, Action::Task)
            .unwrap();
    }
    assert!(fork(&mut state, &parent, "overflow", "test").is_err());
    assert_eq!(state.chats.len(), 1);
}
#[test]
fn slash_commands_replace_mode_form_controls_and_escape_chat_text() {
    let mut state = State::default();
    let id = create(&mut state);
    let landing = landing_mode(&state, "engineering", None, true);
    assert!(landing.contains(">/improve </textarea>"));
    assert!(landing.contains("role='listbox'"));
    assert!(!landing.contains("name='improve_mode'"));
    assert!(!landing.contains("mode_present"));
    assert!(!landing.contains("type='checkbox' name='improve"));
    send(&mut state, &id, "/improve <script>alert(1)</script>", "test").unwrap();
    let html = render(&state, &id).unwrap();
    assert!(html.contains("class='chat-command active-command'"));
    assert!(html.contains("data-command='/improve off'"));
    let transcript = transcript(&state, &id).unwrap().render();
    assert!(transcript.contains("<span class='chat-command'>/improve</span> &lt;script&gt;"));
    assert!(!transcript.contains("<script>"));
    assert_eq!(
        command_text("/improve off"),
        "<span class='chat-command'>/improve off</span>"
    );
    assert_eq!(command_text("/improvements <img>"), "/improvements &lt;img&gt;");
    state.chats[0].actor = Actor::Unknown;
    assert!(command_menu(&state.chats[0].actor).is_empty());
    let user_menu = command_menu_for(true, false);
    for command in ["/btw", "/steer", "/spawn"] {
        assert!(user_menu.contains(&format!("data-command='{command}'")));
    }
    assert!(!user_menu.contains("/improve"));
}
#[test]
fn side_question_captures_context_without_reusing_parent_workspace_or_authority() {
    let mut state = State::default();
    let parent = create(&mut state);
    state.chats[0].workspace = Some("published-parent".into());
    state.chats[0].improve_workspace = Some("source-parent".into());
    send(&mut state, &parent, "/improve Build a parser", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Running;
    send(&mut state, &parent, "/btw What is a parser?", "test").unwrap();
    assert_eq!(state.chats.len(), 2);
    let child = &state.chats[1];
    assert_eq!(child.parent_chat.as_deref(), Some(parent.as_str()));
    assert!(child.fork_context.as_ref().unwrap().contains("Build a parser"));
    assert_eq!(child.workspace.as_deref(), Some("published-parent"));
    assert!(child.improve_workspace.is_none());
    assert!(!child.improve_mode);
    assert!(state.chats[0].improve_mode);
    assert_eq!(state.chats[0].workspace.as_deref(), Some("published-parent"));
    assert_eq!(state.runtime.runs[0].status, RunStatus::Running);
    assert_eq!(state.runtime.runs[1].action, Action::Task);
    assert!(
        transcript(&state, &parent)
            .unwrap()
            .render()
            .contains(&format!("href='/dm/{}'", child.id))
    );
    let captured = child.fork_context.clone();
    state.runtime.runs[0].result = "Later result".into();
    assert_eq!(state.chats[1].fork_context, captured);
    assert!(send(&mut state, &parent, "/btw", "test").is_err());
    assert_eq!(state.chats.len(), 2);
}
#[test]
fn steering_is_durable_ordered_and_never_mutates_an_active_request() {
    let mut state = State::default();
    let id = create(&mut state);
    send(&mut state, &id, "Build a parser", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Running;
    let original = state.runtime.runs[0].objective.clone();
    send(&mut state, &id, "Also add examples", "test").unwrap();
    send(&mut state, &id, "/steer Keep the API small", "test").unwrap();
    let mut restored: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    assert_eq!(restored.runtime.runs[0].objective, original);
    assert_eq!(restored.runtime.runs[0].status, RunStatus::Running);
    assert_eq!(restored.runtime.runs[1].objective, "Also add examples");
    assert_eq!(restored.runtime.runs[2].objective, "Keep the API small");
    assert_eq!(restored.runtime.runs[2].kind, RunKind::Steering);
    assert!(
        restored
            .runtime
            .runs
            .iter()
            .collect::<Vec<_>>()
            .windows(2)
            .all(|pair| pair[0].queue_order < pair[1].queue_order)
    );
    assert!(
        transcript(&restored, &id)
            .unwrap()
            .render()
            .contains("Queued · next turn")
    );
    restored.runtime.runs[0].status = RunStatus::Completed;
    restored.runtime.runs[0].result = "Parser complete".into();
    let steering = restored.runtime.runs[2].id().as_str().to_owned();
    assert!(prompt(&restored, &steering).unwrap().contains("Parser complete"));
    assert!(send(&mut restored, &id, "/steer", "test").is_err());
    assert_eq!(restored.runtime.runs.len(), 3);
    assert_eq!(
        command_text("/steer <img>"),
        "<span class='chat-command'>/steer</span> &lt;img&gt;"
    );
}
#[test]
fn improve_mode_persists_discussion_and_can_exit_without_changing_queued_authority() {
    let mut state = State::default();
    let id = create(&mut state);
    send(&mut state, &id, "/improve", "test").unwrap();
    assert!(state.runtime.runs.is_empty());
    assert!(state.chats[0].improve_mode);
    send(&mut state, &id, "Could this design be simpler?", "test").unwrap();
    assert_eq!(state.runtime.runs[0].action, Action::Improve);
    let first = state.runtime.runs[0].id().as_str().to_owned();
    assert!(
        prompt(&state, &first)
            .unwrap()
            .contains("questions and design discussion")
    );
    let mut restored: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    send(&mut restored, &id, "Okay, implement that change", "test").unwrap();
    assert_eq!(restored.runtime.runs[1].action, Action::Improve);
    send(&mut restored, &id, "/improve off", "test").unwrap();
    assert!(!restored.chats[0].improve_mode);
    assert_eq!(restored.runtime.runs.len(), 2);
    send(&mut restored, &id, "Build a small Rust project", "test").unwrap();
    assert_eq!(restored.runtime.runs[2].action, Action::Task);
    assert_eq!(restored.runtime.runs[0].action, Action::Improve);
    restored.chats[0].actor = Actor::Unknown;
    assert!(send(&mut restored, &id, "/improve", "test").is_err());
    assert!(!restored.chats[0].improve_mode);
    restored.chats[0].improve_mode = true;
    assert!(send(&mut restored, &id, "Change Control", "test").is_err());
    assert_eq!(restored.runtime.runs.len(), 3);
}
#[test]
fn attempt_activity_and_context_trimming_survive_serialization_and_escape_html() {
    let mut state = State::default();
    let id = create(&mut state);
    state.chats[0].messages.push(Message {
        speaker: Default::default(),
        text: "x".repeat(21000),
        run_id: None,
        reply: String::new(),
    });
    send(&mut state, &id, "Check the build", "test").unwrap();
    let run_id = state.runtime.runs[0].id().as_str().to_owned();
    assert_eq!(omitted_history(&state, &run_id), 1);
    state.runtime.runs[0].attempts.push(crate::usage::Attempt {
        omitted_history: 1,
        activity: vec![crate::usage::Activity {
            id: "cmd1".into(),
            kind: "command_execution".into(),
            text: "echo <script>".into(),
            output: "<img src=x onerror=bad()>".into(),
            status: "completed".into(),
        }],
        ..crate::usage::Attempt::default()
    });
    state.runtime.runs[0].status = RunStatus::Failed;
    let mut stored: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    stored.runtime.retry(&run_id);
    assert_eq!(stored.runtime.runs[0].attempts.len(), 1);
    assert_eq!(stored.runtime.runs[0].status, RunStatus::Queued);
    let html = transcript(&stored, &id).unwrap().render();
    assert!(html.contains("<p class='message-status attempt-status'><span title='Attempt 1'>attempt 1</span> · <span title='Context window · 1 earlier exchange excluded from attempt 1. Chat history retained.'>1 earlier exchange excluded</span></p>"), "{html}");
    assert!(html.contains("echo &lt;script&gt;"));
    assert!(html.contains("&lt;img src=x onerror=bad()&gt;"));
    assert!(!html.contains("<script>"));
    assert_eq!(stored.chats[0].messages[0].text.len(), 21000);
    assert!(
        !prompt(&stored, stored.runtime.runs[0].id())
            .unwrap()
            .contains(&"x".repeat(21000))
    );
}
#[test]
fn runs_pin_nested_definitions_and_document_contents() {
    let mut state = State::default();
    state.documents.push(
        crate::knowledge::Document {
            id: "doc-1".into(),
            title: "Architecture.md".into(),
            body: "Original document body".into(),
            revision: 1,
            saved_at: None,
            folder: None,
        }
        .into(),
    );
    let mut definition = state.lens_library.get("architecture-notes").unwrap().clone();
    definition.revision = 2;
    definition.documents.push("doc-1".into());
    state.lens_library.definitions.push(definition.clone());
    let chat = tool(&mut state, "control_chat_create", &json!({"lenses":["engineering"]})).unwrap();
    let id = chat["id"].as_str().unwrap();
    send(&mut state, id, "Check the architecture", "test").unwrap();
    let first = state.runtime.runs[0].id().as_str().to_owned();
    state.documents[0].body = "Changed document body".into();
    state.documents[0].revision = 2;
    definition.revision = 3;
    definition.instructions = "New guidance".into();
    state.lens_library.definitions.push(definition);
    send(&mut state, id, "Check it again", "test").unwrap();
    let old = prompt(&state, &first).unwrap();
    assert!(old.contains("Original document body"));
    assert!(!old.contains("Changed document body"));
    assert!(!old.contains("New guidance"));
    assert_eq!(state.runtime.runs[0].context.as_ref().unwrap().documents[0].revision, 1);
    let new = prompt(&state, state.runtime.runs[1].id()).unwrap();
    assert!(new.contains("Changed document body"));
    assert!(new.contains("New guidance"));
    let stored: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    assert_eq!(stored.runtime.runs[0].context, state.runtime.runs[0].context);
}
#[test]
fn preview_library_and_chat() {
    let Ok(directory) = std::env::var("CONTROL_LIBRARY_PREVIEW") else {
        return;
    };
    std::fs::create_dir_all(&directory).unwrap();
    let mut state = State::default();
    let id = create(&mut state);
    state.chats[0].lenses = Some(vec!["engineering".into(), "evidence".into()]);
    state.chats[0].room = Some("engineering".into());
    state.chats[0].title = "Architecture discussion".into();
    state.chats[0].messages.push(Message { speaker: Default::default(), text:"How should the context fit together?".into(),run_id:None,reply:"Engineering composes repository tools, evidence guidance, and architecture notes. Each run keeps its resolved context.".into()});
    state.collective.posts.push(crate::rooms::Post { room: "engineering".into(), text: "The layout now keeps room navigation on the left and linked chats on the right. Shared updates use the same theme as the chat window.".into(), chat: Some(id.clone()), run: None, key: String::new(), delivery: Default::default() }.into());
    let inline = |html: String| {
        let mut html = html;
        for (name, css) in [
            ("style.css", include_str!("../../assets/style.css")),
            ("runtime.css", include_str!("../../assets/runtime.css")),
            ("collective.css", include_str!("../../assets/collective.css")),
            ("workspace.css", include_str!("../../assets/workspace.css")),
            ("navigation.css", include_str!("../../assets/navigation.css")),
        ] {
            html = html
                .replace(
                    &format!("<link rel='stylesheet' href='/{name}'>"),
                    &format!("<style>{css}</style>"),
                )
                .replace(
                    &format!("<link rel=\"stylesheet\" href=\"/{name}\">"),
                    &format!("<style>{css}</style>"),
                );
        }
        html
    };
    let session = crate::render(&state, "session", "none", &id)
        .replace("<body>", "<body class='session-view'>")
        .replace(
            &format!("src='/dm/{id}/transcript#latest'"),
            &format!(
                "srcdoc='{}'",
                escape(&inline(transcript(&state, &id).unwrap().render()))
            ),
        );
    let landing = crate::render(&state, "session-list", "none", &landing(&state, "none", None))
        .replace("<body>", "<body class='session-view'>");
    for (file, html) in [
        ("rooms.html", crate::render(&state, "rooms", "none", "engineering")),
        ("chat.html", session),
        ("new.html", landing),
        ("transcript.html", transcript(&state, &id).unwrap().render()),
        ("lenses.html", crate::render(&state, "lenses", "engineering", "general")),
    ] {
        std::fs::write(std::path::Path::new(&directory).join(file), inline(html)).unwrap();
    }
}
#[test]
fn composing_and_changing_lenses_preserves_each_runs_selection() {
    let mut state = State::default();
    let chat = tool(
        &mut state,
        "control_chat_create",
        &json!({"lenses":["research","engineering","research"],"design_context":"knowledge"}),
    )
    .unwrap();
    let id = chat["id"].as_str().unwrap();
    assert_eq!(chat["lenses"], json!(["engineering", "research"]));
    send(&mut state, id, "Review this design", "test").unwrap();
    let first = state.runtime.runs[0].id().as_str().to_owned();
    tool(&mut state, "control_chat_lenses", &json!({"id":id,"lenses":[]})).unwrap();
    send(&mut state, id, "Continue without lenses", "test").unwrap();
    assert!(prompt(&state, &first).unwrap().contains("Engineering + Research"));
    assert!(
        !prompt(&state, state.runtime.runs[1].id())
            .unwrap()
            .contains("Selected context lenses:")
    );
    assert_eq!(state.runtime.runs[0].action, Action::Task);
    assert!(
        prompt(&state, &first)
            .unwrap()
            .contains("Design discussion: the Knowledge")
    );
    assert!(
        tool(
            &mut state,
            "control_chat_lenses",
            &json!({"id":id,"lenses":["unknown"]})
        )
        .is_err()
    );
    assert!(selected_lenses(&state.chats[0]).is_empty());
    let count = state.chats.len();
    let runs = state.runtime.runs.len();
    let page = landing(&state, "none", Some("knowledge"));
    assert!(page.contains("design of Knowledge"));
    assert_eq!(state.chats.len(), count);
    assert_eq!(state.runtime.runs.len(), runs);
    assert!(tool(&mut state, "control_chat_create", &json!({"design_context":"<script>"})).is_err());
}
#[test]
fn optional_guidance_survives_child_wake_and_library_edits_without_retroactive_changes() {
    let mut state = State::default();
    let created = tool(
        &mut state,
        "control_chat_create",
        &json!({"lenses":["autonomy","investigation","coordination"]}),
    )
    .unwrap();
    let id = created["id"].as_str().unwrap().to_owned();
    send(&mut state, &id, "Investigate this blocked task", "test").unwrap();
    let parent = state.runtime.runs[0].id().as_str().to_owned();
    fork(&mut state, &id, "Inspect an independent hypothesis", "test").unwrap();
    let child = state.runtime.runs[1].id().as_str().to_owned();
    let mut revised = state.lens_library.get("investigation").unwrap().clone();
    revised.revision += 1;
    revised.instructions = "Future investigation guidance only".into();
    state.lens_library.definitions.push(revised);
    let mut revised = state.lens_library.get("coordination").unwrap().clone();
    revised.revision += 1;
    revised.instructions = "Future coordination guidance only".into();
    state.lens_library.definitions.push(revised);
    let mut revised = state.lens_library.get("planning").unwrap().clone();
    revised.revision += 1;
    revised.instructions = "Future planning guidance only".into();
    state.lens_library.definitions.push(revised);
    let wake = enqueue_continuation(
        &mut state,
        &id,
        0,
        "Inspect a changed observation".into(),
        RunKind::BotWake,
        "test",
    )
    .unwrap();
    state
        .chats
        .iter_mut()
        .find(|chat| chat.id == id)
        .unwrap()
        .messages
        .push(Message {
            speaker: Default::default(),
            text: "Inspect a changed observation".into(),
            run_id: Some(wake.clone()),
            reply: String::new(),
        });
    let restored: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    // On-demand guidance: the prompt carries index lines and control_guidance
    // returns the captured revision's text, never the edited library.
    let guidance = |state: &State, run: &str, topic: &str| {
        let run = state.runtime.runs.get(run).unwrap();
        crate::guidance::answer(run, &json!({"topic":topic})).unwrap()["text"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    for run in [&parent, &child, &wake] {
        let text = prompt(&restored, run).unwrap();
        assert!(text.contains("investigation@4") && text.contains("- investigation: "));
        assert!(text.contains("coordination@18") && text.contains("autonomy@11"));
        assert!(text.contains("planning@9"));
        assert!(!text.contains("change one relevant thing per try"));
        assert!(guidance(&restored, run, "investigation").contains("change one relevant thing per try"));
        assert!(!guidance(&restored, run, "coordination").contains("Future coordination guidance only"));
        assert!(!guidance(&restored, run, "planning").contains("Future planning guidance only"));
        assert!(!text.contains("Future investigation guidance only"));
    }
    send(&mut state, &id, "Start a new authorized step", "test").unwrap();
    let last = state.runtime.runs.last().unwrap().id().as_str().to_owned();
    let next = prompt(&state, &last).unwrap();
    assert!(next.contains("investigation@5") && next.contains("coordination@19") && next.contains("planning@10"));
    assert_eq!(
        guidance(&state, &last, "investigation"),
        "Future investigation guidance only"
    );
    assert_eq!(
        guidance(&state, &last, "coordination"),
        "Future coordination guidance only"
    );
    assert_eq!(guidance(&state, &last, "planning"), "Future planning guidance only");
    tool(&mut state, "control_chat_lenses", &json!({"id":id,"lenses":[]})).unwrap();
    send(&mut state, &id, "Continue without optional guidance", "test").unwrap();
    let plain = prompt(&state, state.runtime.runs.last().unwrap().id()).unwrap();
    assert!(!plain.contains("Captured lens guidance") && !plain.contains("three distinct tries"));
    assert!(!plain.contains("Future coordination guidance only"));
}
#[test]
fn chat_context_is_captured_and_does_not_follow_browser_defaults() {
    let mut state = State::default();
    let created = tool(&mut state, "control_chat_create", &json!({"lens":"research"})).unwrap();
    let id = created["id"].as_str().unwrap();
    send(&mut state, id, "Find a useful source", "test").unwrap();
    let page = crate::render(&state, "session", "engineering", id);
    assert!(page.contains("value='research' form='session-message' checked"));
    assert_eq!(detail(&state, id).unwrap()["lens"], "research");
    assert!(
        prompt(&state, state.runtime.runs[0].id())
            .unwrap()
            .contains("Selected context lenses: Research")
    );
    let count = state.chats.len();
    assert!(tool(&mut state, "control_chat_create", &json!({"lens":"unknown"})).is_err());
    assert_eq!(state.chats.len(), count);
    let legacy: Session =
        serde_json::from_value(json!({"id":"old","actor":{"type":"local_operator"},"title":"Old chat","messages":[]}))
            .unwrap();
    assert!(legacy.lens.is_none());
}
#[test]
fn chats_keep_context_separate_and_keep_original_identity() {
    let mut state = State::default();
    let first = create(&mut state);
    let second = create(&mut state);
    send(&mut state, &first, "Remember the cedar tree", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Completed;
    state.runtime.runs[0].result = "Cedar recorded".into();
    send(&mut state, &second, "Other chat", "test").unwrap();
    send(&mut state, &first, "What tree?", "test").unwrap();
    let context = prompt(&state, state.runtime.runs[2].id()).unwrap();
    assert!(context.contains("Cedar recorded"));
    assert!(!context.contains("Other chat"));
    state.chats[0].actor = Actor::Unknown;
    assert!(send(&mut state, &first, "/improve change authority", "test").is_err());
    assert!(detail(&state, &first).is_err());
}
#[test]
fn improvement_action_and_session_revision_are_preserved() {
    let mut state = State::default();
    let id = create(&mut state);
    send(&mut state, &id, "/improve refine the UI", "test").unwrap();
    assert_eq!(state.runtime.runs[0].action, Action::Improve);
    assert_eq!(detail(&state, &id).unwrap()["revision"], 1);
    assert!(
        !transcript(&state, &id)
            .unwrap()
            .render()
            .contains("http-equiv='refresh'")
    );
}
#[test]
fn automatic_updates_are_not_presented_as_user_messages() {
    let mut state = State::default();
    let id = create(&mut state);
    send(&mut state, &id, "Delegated task · completed", "test").unwrap();
    state.runtime.runs[0].kind = RunKind::DelegationResult;
    let html = transcript(&state, &id).unwrap().render();
    assert!(html.contains("aria-label='Control update'>Delegated task · completed"));
    assert!(!html.contains("aria-label='You'"));
    assert!(
        crate::conversation::Conversation::of(&state, &state.chats[0])
            .entry(0)
            .unwrap()
            .render()
            .starts_with("Control event:")
    );
    state.runtime.runs[0].kind = RunKind::RoomNotification;
    assert!(!transcript(&state, &id).unwrap().render().contains("aria-label='You'"));
    state.runtime.runs[0].kind = RunKind::DesignAnswer;
    assert!(transcript(&state, &id).unwrap().render().contains("aria-label='You'"));
    assert!(
        crate::conversation::Conversation::of(&state, &state.chats[0])
            .entry(0)
            .unwrap()
            .render()
            .starts_with("User:")
    );
}
#[test]
fn html_escapes_chat_and_api_does_not_accept_actor_overrides() {
    let mut state = State::default();
    let id = create(&mut state);
    tool(
        &mut state,
        "control_chat_send",
        &json!({"id":id,"message":"<script>bad</script>","actor":{"type":"unknown"}}),
    )
    .unwrap();
    assert!(transcript(&state, &id).unwrap().render().contains("&lt;script&gt;"));
    assert_eq!(state.runtime.runs[0].actor, Actor::LocalOperator);
    assert!(!valid_id("../../.env"));
}
#[test]
fn existing_chats_attach_to_rooms_unless_a_bot_or_listener_owns_the_inbox() {
    let mut state = State::default();
    let id = create(&mut state);
    send(&mut state, &id, "Watch the farm", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Completed;
    assert!(send(&mut state, &id, "/room lobby", "test").is_err());
    send(&mut state, &id, "/room general", "test").unwrap();
    assert_eq!(state.chats[0].room.as_deref(), Some(format!("general/{id}").as_str()));
    assert!(state.chats[0].messages.last().unwrap().reply.contains("#general"));
    send(&mut state, &id, "/listen", "test").unwrap();
    assert!(
        send(&mut state, &id, "/room research", "test").is_err(),
        "a listener owns the inbox"
    );
    send(&mut state, &id, "/listen off", "test").unwrap();
    send(&mut state, &id, "/bot on", "test").unwrap();
    assert!(
        send(&mut state, &id, "/room off", "test").is_err(),
        "a bot owns the inbox"
    );
    send(&mut state, &id, "/bot off", "test").unwrap();
    assert!(!crate::bots::defined(&state, &id));
    crate::rooms::ensure_inbox(&mut state, &id).unwrap();
    assert!(state.collective.room_watches.iter().any(|watch| watch.chat == id));
    send(&mut state, &id, "/room off", "test").unwrap();
    assert_eq!(state.chats[0].room, None);
    assert!(
        !state.collective.room_watches.iter().any(|watch| watch.chat == id),
        "inbox watches of the old room are dropped"
    );
}

fn tree() -> (State, String, String, String, String) {
    let mut state = State::default();
    let lead = create(&mut state);
    send(&mut state, &lead, "Lead the playtest", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Completed;
    let spawn = |state: &mut State, parent: &str, status: &str| {
        let chat = create(state);
        state.chats.iter_mut().find(|s| s.id == chat).unwrap().parent_chat = Some(parent.into());
        send(state, &chat, "Work", "test").unwrap();
        state.runtime.runs.last_mut().unwrap().status = RunStatus::named(status);
        chat
    };
    let child = spawn(&mut state, &lead, "completed");
    let grandchild = spawn(&mut state, &child, "running");
    let unrelated = create(&mut state);
    send(&mut state, &unrelated, "Other work", "test").unwrap();
    state.runtime.runs.last_mut().unwrap().status = RunStatus::Running;
    crate::bots::command(&mut state, &child, "on every 5").unwrap();
    (state, lead, child, grandchild, unrelated)
}
fn status<'a>(state: &'a State, chat: &str) -> &'a str {
    state
        .runtime
        .runs
        .iter()
        .rev()
        .find(|run| run.chat_id.as_deref() == Some(chat))
        .unwrap()
        .status
        .as_str()
}

#[test]
fn cancel_all_reaches_descendants_from_an_idle_chat() {
    let (mut state, lead, child, grandchild, unrelated) = tree();
    assert!(
        send(&mut state, &lead, "/cancel", "test").is_err(),
        "plain /cancel only targets this chat"
    );
    send(&mut state, &lead, "/cancel all", "test").unwrap();
    assert_eq!(status(&state, &grandchild), "cancelling");
    assert_eq!(status(&state, &unrelated), "running");
    assert!(!crate::bots::defined(&state, &child), "an idle bot stops at once");
    let reply = &state
        .chats
        .iter()
        .find(|s| s.id == lead)
        .unwrap()
        .messages
        .last()
        .unwrap()
        .reply;
    assert!(
        reply.contains("Cancelled 1 run(s) and stopped 1 bot(s) across 3 chat(s)"),
        "{reply}"
    );
}

#[test]
fn cancel_all_rolls_back_descendants_when_the_save_fails() {
    let (mut state, lead, _, _, _) = tree();
    let before = serde_json::to_vec(&state).unwrap();
    let checkpoint = Checkpoint::capture(&state, &std::iter::once(lead.as_str()).collect());
    send(&mut state, &lead, "/cancel all", "test").unwrap();
    checkpoint.restore(&mut state);
    assert_eq!(serde_json::to_vec(&state).unwrap(), before);
}

#[test]
fn chats_show_callsigns_and_every_client_sees_the_same_rename() {
    let mut state = State::default();
    let chat = create(&mut state);
    // A long first message does not name the chat; its callsign does.
    send(
        &mut state,
        &chat,
        "Own player1 in private Minecraft26.3 civilisation. Read /world first",
        "test",
    )
    .unwrap();
    let callsign = crate::callsigns::name(&state.chats, &chat).unwrap().into_owned();
    assert!(crate::callsigns::WORDS.contains(&callsign.as_str()));
    assert_eq!(list(&state)[0]["title"], callsign.as_str());
    assert_eq!(detail(&state, &chat).unwrap()["title"], callsign.as_str());
    // The typed client tool (TUI, Discord) and the composer command (web) rename alike.
    let renamed = tool(
        &mut state,
        "control_chat_rename",
        &serde_json::json!({"id":chat,"name":" Farm  lead "}),
    )
    .unwrap();
    assert_eq!(renamed["title"], "Farm lead");
    let runs = state.runtime.runs.len();
    send(&mut state, &chat, "/rename player1", "test").unwrap();
    assert_eq!(state.runtime.runs.len(), runs, "renaming starts no run");
    assert_eq!(
        state.chats[0].messages.last().unwrap().reply,
        "Renamed this DM to player1."
    );
    let rows = list(&state);
    let rows = control_client::chats::entries(rows.as_array().unwrap());
    assert_eq!(rows[0].title, "player1");
    assert_eq!(detail(&state, &chat).unwrap()["title"], "player1");
    assert_eq!(Page::of(&state, &chat).unwrap().title(), "player1");
    assert!(
        crate::render(&state, "session", "none", &chat)
            .contains("<span class=\"header-context\"><a href='/dms'>DM</a><span class='slash' aria-hidden='true'>/</span><span>player1</span></span>")
    );
    assert!(
        crate::navigation::Picker::of(&state.chats, &chat)
            .render()
            .contains("<span class='conversation-title'>player1</span>")
    );
    // Invalid names change nothing.
    assert_eq!(
        send(&mut state, &chat, "/rename", "test"),
        Err("Usage: /rename NAME".into())
    );
    assert!(
        tool(
            &mut state,
            "control_chat_rename",
            &serde_json::json!({"id":chat,"name":"x".repeat(40)})
        )
        .is_err()
    );
    assert!(
        tool(
            &mut state,
            "control_chat_rename",
            &serde_json::json!({"id":chat,"name":"a\u{7}b"})
        )
        .is_err()
    );
    assert_eq!(state.chats[0].name.as_deref(), Some("player1"));
}

/// Web and TUI both send `/services` as chat text; it is answered in place and
/// starts no model turn.
#[test]
fn services_command_replies_in_the_chat_without_a_turn() {
    let mut state = State::default();
    let chat = create(&mut state);
    send(&mut state, &chat, "/services", "test").unwrap();
    let message = state.chats[0].messages.last().unwrap();
    assert!(
        message.run_id.is_none() && message.reply.starts_with("No running services in this DM's team"),
        "{}",
        message.reply
    );
    assert!(state.runtime.runs.is_empty());
    assert!(send(&mut state, &chat, "/services stop", "test").is_err());
    assert!(
        send(&mut state, &chat, "/services stop svc-missing", "test")
            .unwrap_err()
            .contains("No running service")
    );
}

#[test]
fn queue_mode_defaults_false_round_trips_and_omits_when_disabled() {
    let mut state = State::default();
    let chat = create(&mut state);
    assert!(!state.chats[0].queue_mode);
    let raw = serde_json::to_string(&*state.chats[0]).unwrap();
    assert!(!raw.contains("queue_mode"), "disabled queue_mode is omitted: {raw}");
    let legacy: Session = serde_json::from_str(&raw).unwrap();
    assert!(!legacy.queue_mode);
    let page = render(&state, &chat).unwrap();
    assert!(page.contains("name='queue_mode_present' value='1'"));
    assert!(page.contains("<input type='checkbox' name='queue_mode' value='1'>"));
    assert!(!page.contains("name='queue_mode' value='1' checked"));

    send(&mut state, &chat, "/queue on", "test").unwrap();
    assert!(state.chats[0].queue_mode);
    assert!(state.runtime.runs.is_empty());
    let restored: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    assert!(restored.chats[0].queue_mode);
    let page = render(&restored, &chat).unwrap();
    assert!(page.contains("<input type='checkbox' name='queue_mode' value='1' checked>"));

    assert!(send(&mut state, &chat, "/queue maybe", "test").is_err());
    assert!(state.chats[0].queue_mode);

    send(&mut state, &chat, "/queue off", "test").unwrap();
    assert!(!state.chats[0].queue_mode);
    let page = render(&state, &chat).unwrap();
    assert!(page.contains("<input type='checkbox' name='queue_mode' value='1'>"));
}

#[test]
fn queue_mode_queues_follow_up_behind_running_turn_without_disrupting_it() {
    // Default (queue_mode == false): existing behavior is unchanged.
    let mut default_state = State::default();
    let default_chat = create(&mut default_state);
    send(&mut default_state, &default_chat, "First task", "test").unwrap();
    default_state.runtime.runs[0].status = RunStatus::Running;
    send(&mut default_state, &default_chat, "Second task", "test").unwrap();
    assert_eq!(default_state.runtime.runs[1].kind, RunKind::Chat);
    assert_eq!(default_state.runtime.runs[1].status, RunStatus::Queued);

    // Opt-in queue_mode == true: idle DM starts normally; active DM queues as next turn.
    let mut state = State::default();
    let chat = create(&mut state);
    send(&mut state, &chat, "/queue on", "test").unwrap();
    send(&mut state, &chat, "Build a parser", "test").unwrap();
    assert_eq!(state.runtime.runs[0].kind, RunKind::Chat);
    state.runtime.runs[0].status = RunStatus::Running;
    let active_objective = state.runtime.runs[0].objective.clone();

    send(&mut state, &chat, "Add unit tests next", "test").unwrap();
    assert_eq!(state.runtime.runs.len(), 2);
    assert_eq!(state.runtime.runs[0].status, RunStatus::Running);
    assert_eq!(state.runtime.runs[0].objective, active_objective);
    assert_eq!(state.runtime.runs[1].kind, RunKind::Steering);
    assert_eq!(state.runtime.runs[1].status, RunStatus::Queued);
    assert!(state.runtime.runs[0].queue_order < state.runtime.runs[1].queue_order);
    // Scheduler keeps the queued turn waiting until the running turn finishes.
    assert_eq!(crate::scheduler::next(&state.runtime), None);

    let html = transcript(&state, &chat).unwrap().render();
    assert!(
        html.contains(
            "<article class='assistant-message turn-running' aria-label='Control'><span class='message-status turn-status turn-working' role='status'>Working…</span>"
        ),
        "{html}"
    );
    assert!(
        html.contains(
            "<article class='assistant-message' aria-label='Control'><span class='message-status turn-status turn-queued' role='status'>Queued · next turn</span>"
        ),
        "{html}"
    );

    state.runtime.runs[0].status = RunStatus::Completed;
    state.runtime.runs[0].result = "Parser complete".into();
    assert_eq!(crate::scheduler::next(&state.runtime), Some(1));
    let follow_up = state.runtime.runs[1].id().as_str().to_owned();
    let follow_up_prompt = prompt(&state, &follow_up).unwrap();
    assert!(follow_up_prompt.contains("Parser complete"));
    assert!(!follow_up_prompt.contains("/queue on"));
}

#[test]
fn transcript_working_indicator_is_purple_and_distinct_from_queued_and_settled_turns() {
    let mut state = State::default();
    let chat = create(&mut state);
    send(&mut state, &chat, "Done turn", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Completed;
    state.runtime.runs[0].result = "All done".into();
    send(&mut state, &chat, "Active turn", "test").unwrap();
    state.runtime.runs[1].status = RunStatus::Running;
    send(&mut state, &chat, "Waiting turn", "test").unwrap();
    assert_eq!(state.runtime.runs[2].status, RunStatus::Queued);

    let html = transcript(&state, &chat).unwrap().render();
    assert!(html.contains("class='assistant-message turn-running'"), "{html}");
    assert!(
        html.contains("<span class='message-status turn-status turn-working' role='status'>Working…</span>"),
        "{html}"
    );
    assert!(
        html.contains("<span class='message-status turn-status turn-queued' role='status'>Queued</span>"),
        "{html}"
    );
    assert_eq!(html.matches("turn-running").count(), 1);
    assert_eq!(html.matches("turn-working").count(), 1);
    assert_eq!(html.matches("turn-queued").count(), 1);
}

#[test]
fn running_turn_renders_visible_live_steps_checklist_and_caps_earlier_steps() {
    let mut state = State::default();
    let chat = create(&mut state);
    send(&mut state, &chat, "Run diagnostics", "test").unwrap();
    let run = &mut state.runtime.runs[0];
    run.status = RunStatus::Running;
    let long_cmd = format!("cargo test --package control-core {}", "x".repeat(120));
    let mut activity = vec![
        crate::usage::Activity {
            id: "diff-1".into(),
            kind: "file_change".into(),
            text: "src/lib.rs".into(),
            output: "@@ -1 +1 @@\n-a\n+b".into(),
            status: "completed".into(),
        },
        crate::usage::Activity {
            id: "msg-1".into(),
            kind: "message".into(),
            text: "Checking status".into(),
            output: String::new(),
            status: "running".into(),
        },
        crate::usage::Activity {
            id: "s-1".into(),
            kind: "mcp_tool_call".into(),
            text: "control_repo_read".into(),
            output: "ok".into(),
            status: "completed".into(),
        },
        crate::usage::Activity {
            id: "s-2".into(),
            kind: "command_execution".into(),
            text: "cargo check --lib".into(),
            output: "error".into(),
            status: "failed".into(),
        },
        crate::usage::Activity {
            id: "s-3".into(),
            kind: "command_execution".into(),
            text: "cargo\n  fmt   --check".into(),
            output: String::new(),
            status: "in_progress".into(),
        },
        crate::usage::Activity {
            id: "s-4".into(),
            kind: "mcp_tool_call".into(),
            text: long_cmd,
            output: String::new(),
            status: "queued".into(),
        },
    ];
    run.attempts.push(crate::usage::Attempt {
        status: crate::usage::AttemptStatus::Running,
        activity: activity.clone(),
        ..Default::default()
    });

    let html = transcript(&state, &chat).unwrap().render();
    let article = html
        .split("<article class='assistant-message turn-running' aria-label='Control'>")
        .nth(1)
        .unwrap()
        .split("</article>")
        .next()
        .unwrap();
    assert!(
        !article.contains("<details"),
        "live steps must be outside <details>: {article}"
    );
    assert!(
        article.contains(
            "<span class='message-status turn-status turn-working' role='status'>Working…</span><ol class='live-steps' aria-label='Current steps'>"
        ),
        "{article}"
    );
    assert!(
        article.contains("<li class='step-done'><span class='step-icon' aria-hidden='true'>✓</span><code>control_repo_read</code></li>"),
        "{article}"
    );
    assert!(
        article.contains("<li class='step-failed'><span class='step-icon' aria-hidden='true'>✕</span><code>cargo check --lib</code></li>"),
        "{article}"
    );
    assert!(
        article.contains("<li class='step-running'><span class='step-icon' aria-hidden='true'>●</span><code>cargo fmt --check</code></li>"),
        "{article}"
    );
    // Truncated single-line label ends with ellipsis and stays within 100 chars.
    let truncated_code = article
        .rsplit("<code>")
        .next()
        .unwrap()
        .split("</code>")
        .next()
        .unwrap();
    assert!(truncated_code.ends_with('…'), "{truncated_code}");
    assert!(truncated_code.chars().count() <= 100, "{truncated_code}");
    assert!(!article.contains("src/lib.rs"));
    assert!(!article.contains("Checking status"));
    assert!(!article.contains("live-steps-earlier"));

    // Exceeding 8 steps shows a subtle "+N earlier steps" hint and renders only the last 8.
    for index in 5..=11 {
        activity.push(crate::usage::Activity {
            id: format!("s-{index}"),
            kind: "mcp_tool_call".into(),
            text: format!("step_{index}"),
            output: String::new(),
            status: if index == 11 {
                "running".into()
            } else {
                "completed".into()
            },
        });
    }
    state.runtime.runs[0].attempts[0].activity = activity;
    let capped = transcript(&state, &chat).unwrap().render();
    assert!(
        capped.contains("<li class='live-steps-earlier'>+3 earlier steps</li>"),
        "{capped}"
    );
    let list = capped
        .split("<ol class='live-steps' aria-label='Current steps'>")
        .nth(1)
        .unwrap()
        .split("</ol>")
        .next()
        .unwrap();
    assert!(!list.contains("control_repo_read"));
    assert!(!list.contains("cargo check --lib"));
    assert!(!list.contains("cargo fmt --check"));
    assert!(list.contains("step_5"));
    assert!(list.contains("step_11"));
    assert_eq!(list.matches("<li class='step-").count(), 8);

    // Cancelling turns also keep their live steps visible on the latest attempt.
    state.runtime.runs[0].status = RunStatus::Cancelling;
    let cancelling = transcript(&state, &chat).unwrap().render();
    assert!(cancelling.contains("Stopping…"), "{cancelling}");
    assert!(
        cancelling.contains("<ol class='live-steps' aria-label='Current steps'>"),
        "{cancelling}"
    );
}

#[test]
fn settled_turn_collapses_steps_into_details_without_live_steps() {
    let mut state = State::default();
    let chat = create(&mut state);
    send(&mut state, &chat, "Check build", "test").unwrap();
    let run = &mut state.runtime.runs[0];
    run.status = RunStatus::Completed;
    *run.result = "Build passed.".into();
    let step = |id: &str, text: &str| crate::usage::Activity {
        id: id.into(),
        kind: "command_execution".into(),
        text: text.into(),
        output: "ok".into(),
        status: "completed".into(),
    };
    run.attempts = vec![
        crate::usage::Attempt {
            status: crate::usage::AttemptStatus::Failed,
            activity: vec![step("a1", "cargo check"), step("a2", "cargo test")],
            ..Default::default()
        },
        crate::usage::Attempt {
            status: crate::usage::AttemptStatus::Completed,
            activity: vec![step("b1", "cargo test --lib")],
            ..Default::default()
        },
    ];

    let html = transcript(&state, &chat).unwrap().render();
    assert!(!html.contains("live-steps"), "{html}");
    assert!(!html.contains("Recent activity"), "{html}");
    assert!(
        html.contains("<details class='run-activity' data-transcript-key='0-0-activity'><summary>Steps · 2</summary>"),
        "{html}"
    );
    assert!(
        html.contains(
            "<details class='run-activity' data-transcript-key='0-1-activity'><summary>Steps · 1 · attempt 2</summary>"
        ),
        "{html}"
    );
}

#[test]
fn parallel_subagents_panel_shows_live_counts_callsigns_steps_and_waiting_state() {
    let mut state = State::default();
    let parent = create(&mut state);
    send(&mut state, &parent, "Coordinate workers", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Running;

    let worker_a = create(&mut state);
    let worker_b = create(&mut state);
    let worker_c = create(&mut state);
    let grandchild = create(&mut state);
    let foreign = create(&mut state);
    state.chats[1].parent_chat = Some(parent.clone());
    state.chats[2].parent_chat = Some(parent.clone());
    state.chats[3].parent_chat = Some(parent.clone());
    state.chats[4].parent_chat = Some(worker_a.clone());
    state.chats[5].parent_chat = Some(parent.clone());
    state.chats[5].actor = crate::identity::Actor::Unknown;

    send(&mut state, &worker_a, "Fetch docs", "test").unwrap();
    send(&mut state, &worker_b, "Run tests", "test").unwrap();
    send(&mut state, &worker_c, "Ask operator", "test").unwrap();
    send(&mut state, &grandchild, "Queued helper", "test").unwrap();
    // Foreign-actor child run must never appear in parent's subagents panel.
    let mut foreign_run = state.runtime.runs[1].clone();
    foreign_run = foreign_run.with_id("foreign-run");
    foreign_run.chat_id = Some(foreign.clone());
    foreign_run.actor = crate::identity::Actor::Unknown;
    foreign_run.status = RunStatus::Running;
    state.runtime.runs.push(foreign_run);

    state.runtime.runs[1].status = RunStatus::Running;
    state.runtime.runs[1].attempts.push(crate::usage::Attempt {
        status: crate::usage::AttemptStatus::Running,
        activity: vec![
            crate::usage::Activity {
                id: "1".into(),
                kind: "mcp_tool_call".into(),
                text: "control_repo_read".into(),
                output: String::new(),
                status: "completed".into(),
            },
            crate::usage::Activity {
                id: "2".into(),
                kind: "mcp_tool_call".into(),
                text: "control_web_fetch".into(),
                output: String::new(),
                status: "in_progress".into(),
            },
        ],
        ..Default::default()
    });
    state.runtime.runs[2].status = RunStatus::Running;
    state.runtime.runs[2].attempts.push(crate::usage::Attempt {
        status: crate::usage::AttemptStatus::Running,
        activity: vec![crate::usage::Activity {
            id: "1".into(),
            kind: "command_execution".into(),
            text: format!("cargo test {}", "z".repeat(95)),
            output: String::new(),
            status: "running".into(),
        }],
        ..Default::default()
    });
    state.runtime.runs[3].status = RunStatus::Waiting;
    state.runtime.runs[4].status = RunStatus::Queued;

    let title_a = crate::callsigns::name_or_id(&state.chats, &worker_a).into_owned();
    let title_b = crate::callsigns::name_or_id(&state.chats, &worker_b).into_owned();
    let title_c = crate::callsigns::name_or_id(&state.chats, &worker_c).into_owned();
    let title_g = crate::callsigns::name_or_id(&state.chats, &grandchild).into_owned();

    // Parent actively running alongside 2 running + 1 queued + 1 waiting subagents.
    let html = transcript(&state, &parent).unwrap().render();
    assert!(
        html.contains("<section class='dm-subagents' aria-label='Subagents' data-transcript-key='dm-subagents'>"),
        "{html}"
    );
    assert!(
        html.contains("2 running in parallel · 1 queued · 1 waiting on you"),
        "{html}"
    );
    assert!(
        html.contains(&format!(
            "<li class='subagent-row subagent-running'><span class='subagent-icon' aria-hidden='true'>●</span><a target='_top' href='/dm/{worker_a}'>{title_a}</a><span class='subagent-detail'>Working · <code>control_web_fetch</code></span></li>"
        )),
        "{html}"
    );
    assert!(html.contains(&format!("href='/dm/{worker_b}'>{title_b}</a>")), "{html}");
    assert!(
        html.contains(&format!(
            "<li class='subagent-row subagent-waiting'><span class='subagent-icon' aria-hidden='true'>?</span><a target='_top' href='/dm/{worker_c}'>{title_c}</a><span class='subagent-detail'>Waiting for your decision</span></li>"
        )),
        "{html}"
    );
    assert!(
        html.contains(&format!(
            "<li class='subagent-row subagent-queued'><span class='subagent-icon' aria-hidden='true'>◌</span><a target='_top' href='/dm/{grandchild}'>{title_g}</a><span class='subagent-detail'>Queued</span></li>"
        )),
        "{html}"
    );
    assert!(!html.contains(&foreign), "foreign actor child must not leak: {html}");

    // When parent is idle/settled while subagents are still active, show "Waiting on N subagents".
    state.runtime.runs[0].status = RunStatus::Completed;
    state.runtime.runs[3].status = RunStatus::Completed;
    state.runtime.runs[4].status = RunStatus::Failed;
    let waiting_html = transcript(&state, &parent).unwrap().render();
    assert!(
        waiting_html.contains("Waiting on 2 subagents · 2 running in parallel"),
        "{waiting_html}"
    );
    assert!(
        waiting_html.contains("<span class='subagent-icon' aria-hidden='true'>✓</span>"),
        "{waiting_html}"
    );
    assert!(
        waiting_html.contains("<span class='subagent-icon' aria-hidden='true'>✕</span>"),
        "{waiting_html}"
    );
}

#[test]
fn finished_subagents_collapse_cleanly_into_details() {
    let mut state = State::default();
    let parent = create(&mut state);
    let child_a = create(&mut state);
    let child_b = create(&mut state);
    state.chats[1].parent_chat = Some(parent.clone());
    state.chats[2].parent_chat = Some(parent.clone());
    send(&mut state, &parent, "Ship it", "test").unwrap();
    send(&mut state, &child_a, "Audit A", "test").unwrap();
    send(&mut state, &child_b, "Audit B", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Completed;
    state.runtime.runs[1].status = RunStatus::Completed;
    state.runtime.runs[2].status = RunStatus::Failed;

    let title_a = crate::callsigns::name_or_id(&state.chats, &child_a).into_owned();
    let title_b = crate::callsigns::name_or_id(&state.chats, &child_b).into_owned();

    let html = transcript(&state, &parent).unwrap().render();
    assert!(!html.contains("class='dm-subagents'"), "{html}");
    assert!(
        html.contains("<details class='run-activity' data-transcript-key='subagents'><summary>Subagents · 2 done</summary><ul class='subagent-list'>"),
        "{html}"
    );
    assert!(html.contains(&format!("href='/dm/{child_a}'>{title_a}</a>")), "{html}");
    assert!(html.contains(&format!("href='/dm/{child_b}'>{title_b}</a>")), "{html}");
    assert!(html.contains("Done</span>"), "{html}");
    assert!(html.contains("Failed</span>"), "{html}");
}

#[test]
fn subagents_ignore_colliding_chat_ids_from_other_actors() {
    let mut state = State::default();
    let parent = create(&mut state);
    let child = create(&mut state);
    state.chats[1].parent_chat = Some(parent.clone());
    state.chats[1].name = Some("Own Worker".into());
    send(&mut state, &child, "Own task", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Running;

    // A malformed foreign-actor session with a colliding chat ID must never
    // leak its title or produce a duplicate subagent entry.
    let mut colliding = state.chats[1].clone().into_inner();
    colliding.actor = crate::identity::Actor::Unknown;
    colliding.name = Some("Foreign Secret".into());
    state.chats.push(colliding.into());

    let html = transcript(&state, &parent).unwrap().render();
    assert!(html.contains("Own Worker"), "{html}");
    assert!(!html.contains("Foreign Secret"), "foreign actor title leaked: {html}");
    assert_eq!(html.matches("class='subagent-row ").count(), 1, "{html}");
}

#[test]
fn dm_page_places_right_sidebar_toggle_in_header_and_leaves_heading_empty() {
    let mut state = State::default();
    let chat = create(&mut state);
    let page = crate::render(&state, "session", "none", &chat);
    let header_end = page.find("</header>").expect("header closing tag");
    let header = &page[..header_end];
    let body = &page[header_end..];

    assert!(
        header.contains(&format!(
            "<details class='dm-panel-toggle' data-artifacts='/dm/{chat}/artifacts' data-previews='/dm/{chat}/previews'>"
        )),
        "right panel toggle must live in the header and stay closed by default"
    );
    assert!(
        !header.contains("<details open class='dm-panel-toggle'")
            && !header.contains("<details class='dm-panel-toggle' open"),
        "right panel must start collapsed on initial render"
    );
    assert!(
        header.contains("<span class='panel-icon panel-icon-right' aria-hidden='true'></span>"),
        "right panel toggle must mirror the left sidebar split-pane icon"
    );
    assert!(
        header.contains("<span class='dm-panel-badge request-count' aria-live='polite'></span>"),
        "right panel toggle must carry a pending-request badge"
    );
    assert!(
        header.contains("<aside class='dm-right-sidebar' id='dm-right-sidebar' aria-label='Artifacts and requests'>"),
        "full-height right sidebar must house unified Artifacts and Requests views"
    );
    assert!(
        header.contains("data-panel-tab='artifacts'") && header.contains("data-panel-tab='requests'"),
        "right sidebar must expose both Artifacts and Requests tabs"
    );
    assert!(
        header.contains("<details class='dm-menu'>"),
        "DM overflow menu belongs in the header alongside the right-panel toggle"
    );
    assert!(
        body.contains("<div class='conversation-heading'></div>"),
        "regular DMs keep the in-body heading empty so the transcript claims full vertical space"
    );
    assert!(
        !body.contains("chat-artifacts") && !body.contains("chat-requests"),
        "old inline top-of-chat drawer buttons must not steal vertical space"
    );
}

#[test]
fn dm_page_auto_opens_requests_sidebar_when_pending_requests_exist() {
    let mut state = State::default();
    let chat = create(&mut state);
    crate::projects::request(
        &mut state,
        &chat,
        "/tmp/demo-project",
        crate::projects::Requester::Agent { run: None },
    )
    .unwrap();
    assert_eq!(Requests::of(&state, &chat).unwrap().count(), 1);

    let page = crate::render(&state, "session", "none", &chat);
    let header_end = page.find("</header>").expect("header closing tag");
    let header = &page[..header_end];

    assert!(
        header.contains("<details class='dm-panel-toggle' open data-has-requests "),
        "pending requests must auto-open the unified right sidebar on Requests: {header}"
    );
    assert!(
        header.contains("<span class='dm-panel-badge request-count' aria-live='polite'>1</span>"),
        "toggle button must display the server-seeded pending request count immediately"
    );
    assert!(
        header.contains("id='dm-tab-artifacts' name='dm-panel-tab' value='artifacts'>"),
        "Artifacts tab must not be checked when pending requests exist"
    );
    assert!(
        header.contains("id='dm-tab-requests' name='dm-panel-tab' value='requests' checked>"),
        "Requests tab must be pre-checked server-side before the Requests iframe loads"
    );
}

#[test]
fn reorder_queue_permutes_queued_messages_and_queue_orders_for_dispatch_and_prompts() {
    let mut state = State::default();
    let chat = create(&mut state);
    send(&mut state, &chat, "/queue on", "test").unwrap();
    send(&mut state, &chat, "Active turn", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Running;

    // Another chat queues a run in between; reordering `chat` must preserve its
    // own queue_order multiset so cross-chat fairness never shifts.
    let other_chat = create(&mut state);
    send(&mut state, &chat, "First queued", "test").unwrap();
    send(&mut state, &other_chat, "Other chat turn", "test").unwrap();
    send(&mut state, &chat, "Second queued", "test").unwrap();
    send(&mut state, &chat, "Third queued", "test").unwrap();

    let r_first = state.runtime.runs[1].id().as_str().to_owned();
    let other_order = state.runtime.runs[2].queue_order;
    let r_second = state.runtime.runs[3].id().as_str().to_owned();
    let r_third = state.runtime.runs[4].id().as_str().to_owned();
    let original_orders = [
        state.runtime.runs[1].queue_order,
        state.runtime.runs[3].queue_order,
        state.runtime.runs[4].queue_order,
    ];
    let revision_before = state.chats[0].revision;

    // Drag third before first: [third, first, second].
    let reordered = reorder_queue(
        &mut state,
        &chat,
        &QueueReorder::Order(vec![r_third.clone(), r_first.clone(), r_second.clone()]),
    )
    .unwrap();
    assert_eq!(reordered, vec![r_third.clone(), r_first.clone(), r_second.clone()]);
    assert!(state.chats[0].revision > revision_before);
    assert_eq!(state.runtime.runs[2].queue_order, other_order);
    assert_eq!(
        [
            state.runtime.runs.get(&r_third).unwrap().queue_order,
            state.runtime.runs.get(&r_first).unwrap().queue_order,
            state.runtime.runs.get(&r_second).unwrap().queue_order,
        ],
        original_orders,
        "reordering must preserve the chat's exact queue_order multiset"
    );

    // Non-queued messages stay fixed; queued messages moved in place.
    let texts: Vec<&str> = state.chats[0].messages.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(
        texts,
        vec![
            "/queue on",
            "Active turn",
            "Third queued",
            "First queued",
            "Second queued"
        ]
    );

    // Transcript renders the draggable queue in the new execution order.
    let html = transcript(&state, &chat).unwrap().render();
    assert!(
        html.contains(&format!("data-queue-reorder='/dm/{chat}/queue'")),
        "{html}"
    );
    let pos_third = html.find(&format!("data-queue-run='{r_third}'")).unwrap();
    let pos_first = html.find(&format!("data-queue-run='{r_first}'")).unwrap();
    let pos_second = html.find(&format!("data-queue-run='{r_second}'")).unwrap();
    assert!(pos_third < pos_first && pos_first < pos_second, "{html}");

    // Scheduler dispatches third first, then first (which sees third's reply), then second.
    state.runtime.runs[0].status = RunStatus::Completed;
    state.runtime.runs[0].result = "Active finished".into();
    state.runtime.runs[2].status = RunStatus::Completed; // clear other chat from next()
    let next_index = crate::scheduler::next(&state.runtime).unwrap();
    assert_eq!(state.runtime.runs[next_index].id().as_str(), r_third);
    let third_prompt = prompt(&state, &r_third).unwrap();
    assert!(third_prompt.contains("Active finished"));
    assert!(!third_prompt.contains("First queued"));

    state.runtime.runs[next_index].status = RunStatus::Completed;
    state.runtime.runs[next_index].result = "Third finished".into();
    let next_index = crate::scheduler::next(&state.runtime).unwrap();
    assert_eq!(state.runtime.runs[next_index].id().as_str(), r_first);
    let first_prompt = prompt(&state, &r_first).unwrap();
    assert!(first_prompt.contains("Third finished"));
    assert!(!first_prompt.contains("Second queued"));
}

#[test]
fn reorder_queue_handles_step_races_and_rejects_foreign_or_duplicate_ids() {
    let mut state = State::default();
    let chat = create(&mut state);
    let foreign = create(&mut state);
    send(&mut state, &chat, "/queue on", "test").unwrap();
    send(&mut state, &chat, "Active", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Running;
    send(&mut state, &chat, "One", "test").unwrap();
    send(&mut state, &chat, "Two", "test").unwrap();
    send(&mut state, &chat, "Three", "test").unwrap();
    send(&mut state, &foreign, "Foreign", "test").unwrap();

    let r1 = state.runtime.runs[1].id().as_str().to_owned();
    let r2 = state.runtime.runs[2].id().as_str().to_owned();
    let r3 = state.runtime.runs[3].id().as_str().to_owned();
    let r_foreign = state.runtime.runs[4].id().as_str().to_owned();

    // Reject foreign, unknown, duplicate, or empty IDs.
    assert!(reorder_queue(&mut state, &chat, &QueueReorder::Order(vec![])).is_err());
    assert!(reorder_queue(&mut state, &chat, &QueueReorder::Order(vec![r_foreign.clone()])).is_err());
    assert!(reorder_queue(&mut state, &chat, &QueueReorder::Order(vec![r1.clone(), r1.clone()])).is_err());
    assert!(
        reorder_queue(
            &mut state,
            &chat,
            &QueueReorder::Step {
                run_id: r_foreign,
                direction: QueueStep::Up,
            }
        )
        .is_err()
    );

    // Step Up moves r2 before r1; stepping r2 Up again at index 0 is a clean no-op.
    let stepped = reorder_queue(
        &mut state,
        &chat,
        &QueueReorder::Step {
            run_id: r2.clone(),
            direction: QueueStep::Up,
        },
    )
    .unwrap();
    assert_eq!(stepped, vec![r2.clone(), r1.clone(), r3.clone()]);
    let at_top = reorder_queue(
        &mut state,
        &chat,
        &QueueReorder::Step {
            run_id: r2.clone(),
            direction: QueueStep::Up,
        },
    )
    .unwrap();
    assert_eq!(at_top, vec![r2.clone(), r1.clone(), r3.clone()]);

    // Race safety: r2 starts running and r4 is concurrently queued while a stale
    // drag payload [r3, r2, r1] arrives -> orders still-queued [r3, r1] and keeps r4 at the tail.
    state.runtime.runs.get_mut(&r2).unwrap().status = RunStatus::Running;
    send(&mut state, &chat, "Four", "test").unwrap();
    let r4 = state.runtime.runs.last().unwrap().id().as_str().to_owned();
    let raced = reorder_queue(
        &mut state,
        &chat,
        &QueueReorder::Order(vec![r3.clone(), r2, r1.clone()]),
    )
    .unwrap();
    assert_eq!(raced, vec![r3, r1, r4]);
}

#[test]
fn reorder_queue_refuses_to_shift_slots_with_memory_tree_edits() {
    let mut state = State::default();
    let chat = create(&mut state);
    send(&mut state, &chat, "/queue on", "test").unwrap();
    send(&mut state, &chat, "Active", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Running;
    send(&mut state, &chat, "Queued A", "test").unwrap();
    send(&mut state, &chat, "Queued B", "test").unwrap();
    let ra = state.runtime.runs[1].id().as_str().to_owned();
    let rb = state.runtime.runs[2].id().as_str().to_owned();

    // Dropping slot 2 (Queued A) via Memory Tree blocks swapping slot 2 with slot 3,
    // so Queued B can never silently inherit Queued A's redaction.
    let edits: crate::compaction::Edits = serde_json::from_value(serde_json::json!({
        "drops": [{"id": 1, "start": 2, "end": 3, "created_unix": 1}]
    }))
    .unwrap();
    state.chats[0].memory = Some(Box::new(edits));
    let refused = reorder_queue(&mut state, &chat, &QueueReorder::Order(vec![rb.clone(), ra.clone()]));
    assert!(refused.is_err());
    assert_eq!(state.chats[0].messages[2].text, "Queued A");
    assert_eq!(state.chats[0].messages[3].text, "Queued B");

    // Restoring that drop allows reordering again cleanly.
    state.chats[0].memory.as_deref_mut().unwrap().drops[0].restored_unix = Some(2);
    let ok = reorder_queue(&mut state, &chat, &QueueReorder::Order(vec![rb.clone(), ra.clone()])).unwrap();
    assert_eq!(ok, vec![rb, ra]);
}
