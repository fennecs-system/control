use super::*;
use crate::runtime::RunStatus;

#[test]
#[ignore = "synthetic release request-view benchmark, no credentials or models"]
fn requests_profile() {
    use std::{hint::black_box, time::Instant};
    for count in [0, 32] {
        let (mut state, parent, _) = requester();
        for index in 0..count {
            let child = spawned(&mut state, &parent, &format!("Worker {index}"));
            ask(&mut state, &format!("bench-{index}"), &child, Some(5)).unwrap();
        }
        let iterations = std::env::var("CONTROL_PROFILE_ITERATIONS")
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(200);
        let mut samples = Vec::new();
        for _ in 0..9 {
            let start = Instant::now();
            for _ in 0..iterations {
                black_box(crate::chat::transcript(black_box(&state), &parent).unwrap().render());
                black_box(crate::chat::requests(black_box(&state), &parent).unwrap());
            }
            samples.push(start.elapsed().as_nanos() / u128::from(iterations));
        }
        samples.sort_unstable();
        println!(
            "{}",
            json!({"case":"chat_and_requests","pending":count,"median_ns":samples[4],"min_ns":samples[0]})
        );
    }
}

fn fixture() -> (State, String) {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    state.chats[0].room = Some("general".into());
    // Most bot tests request a timer; the gene that allows one is selected.
    state.chats[0].lenses = Some(vec!["timers".into()]);
    crate::chat::send(&mut state, &chat, "Watch the game and coordinate", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Completed;
    (state, chat)
}
/// Records the host's refusal of the handoff of `runs[index]`'s last attempt.
fn reject_handoff(state: &mut State, index: usize, error: &str) {
    let run = &state.runtime.runs[index];
    let generation = run.attempts.last().unwrap().workspace_id.clone().unwrap();
    let chat = run.chat_id.clone().unwrap();
    state
        .chats
        .iter_mut()
        .find(|c| c.id == chat)
        .unwrap()
        .continuity
        .as_mut()
        .unwrap()
        .checkpointing
        .rejected = Some(crate::turn_context::Rejection {
        generation,
        error: error.into(),
    });
}
fn post(state: &mut State, chat: Option<&str>, text: &str) {
    let key = format!("k{}", state.collective.posts.len());
    state.collective.posts.push(
        crate::rooms::Post {
            room: "general".into(),
            text: text.into(),
            chat: chat.map(Into::into),
            run: None,
            key,
            delivery: Default::default(),
        }
        .into(),
    );
}
#[test]
fn model_selection_does_not_wake_a_bot_but_is_captured_on_its_next_callback() {
    let (mut state, chat) = fixture();
    state.runtime.models.push(crate::providers::Model::captured(
        crate::backend::Backend::Claude,
        "reviewer".into(),
    ));
    crate::chat::send(&mut state, &chat, "/model claude:reviewer", "test").unwrap();
    assert_eq!(state.runtime.runs.len(), 1);
    command_at(&mut state, &chat, "on", Now(0)).unwrap();
    peer_message_at(&mut state, &chat, 1, Now(1));
    reconcile_at(&mut state, 2, |_| Ok(())).unwrap();
    let runs = bot_runs(&state);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].target.backend, crate::backend::Backend::Claude);
    assert_eq!(runs[0].target.model.as_deref(), Some("reviewer"));
    assert_eq!(state.runtime.runs[0].target.backend, crate::backend::Backend::Codex);
}
fn bot_runs(state: &State) -> Vec<&crate::runtime::Run> {
    state.runtime.runs.iter().filter(|run| run.bot_turn.is_some()).collect()
}
#[test]
fn targeted_peer_wakes_require_bot_approval_and_share_its_cooldown_and_budget() {
    let (mut state, chat) = fixture();
    peer_message_at(&mut state, &chat, 1, Now(0));
    reconcile_at(&mut state, 1, |_| Ok(())).unwrap();
    assert!(
        bot_runs(&state).is_empty(),
        "ordinary workers gain no unattended scheduling authority"
    );
    command_at(&mut state, &chat, "on", Now(2)).unwrap();
    let mut definition = state.bots.supervisor.definitions().next().unwrap().clone();
    definition.budget.turns_per_window = 1;
    state.bots.supervisor.step(Event::Define(definition), Now(3));
    peer_message_at(&mut state, &chat, 2, Now(4));
    peer_message_at(&mut state, &chat, 3, Now(5));
    reconcile_at(&mut state, 6, |_| Ok(())).unwrap();
    assert_eq!(
        bot_runs(&state).len(),
        1,
        "multiple targeted messages coalesce into one approved turn"
    );
    let index = state
        .runtime
        .runs
        .iter()
        .position(|run| run.bot_turn.is_some())
        .unwrap();
    state.runtime.runs[index].status = RunStatus::Completed;
    reconcile_at(&mut state, 7, |_| Ok(())).unwrap();
    peer_message_at(&mut state, &chat, 4, Now(8));
    reconcile_at(&mut state, 31_000, |_| Ok(())).unwrap();
    assert_eq!(
        bot_runs(&state).len(),
        1,
        "peer traffic cannot bypass the exhausted turn budget"
    );
    reconcile_at(&mut state, WINDOW_MS + 10, |_| Ok(())).unwrap();
    assert_eq!(
        bot_runs(&state).len(),
        2,
        "the retained event is admitted when the existing budget reopens"
    );
}
#[test]
fn queued_peer_wakes_recheck_pause_and_stop_at_dispatch_and_survive_restart() {
    let (mut state, chat) = fixture();
    command_at(&mut state, &chat, "on", Now(0)).unwrap();
    peer_message_at(&mut state, &chat, 2, Now(1));
    reconcile_at(&mut state, 2, |_| Ok(())).unwrap();
    let queued = crate::scheduler::next_in(&state).unwrap();
    command_at(&mut state, &chat, "pause", Now(3)).unwrap();
    assert!(
        crate::scheduler::next_in(&state).is_none(),
        "a turn queued before pause cannot dispatch"
    );
    let mut state: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    assert!(crate::scheduler::next_in(&state).is_none());
    let human = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &human, "An unrelated interactive task", "test").unwrap();
    assert_eq!(
        crate::scheduler::next_in(&state),
        Some(state.runtime.runs.len() - 1),
        "a held bot does not block steering"
    );
    state.runtime.runs.last_mut().unwrap().status = RunStatus::Completed;
    command_at(&mut state, &chat, "resume", Now(4)).unwrap();
    assert_eq!(
        crate::scheduler::next_in(&state),
        Some(queued),
        "resume reuses the original turn instead of duplicating it"
    );
    command_at(&mut state, &chat, "off", Now(5)).unwrap();
    assert_eq!(state.runtime.runs[queued].status, RunStatus::Cancelled);
    reconcile_at(&mut state, 6, |_| Ok(())).unwrap();
    assert!(!defined(&state, &chat));
    peer_message_at(&mut state, &chat, 3, Now(7));
    reconcile_at(&mut state, 8, |_| Ok(())).unwrap();
    assert!(
        crate::scheduler::next_in(&state).is_none(),
        "later messages cannot restart an off bot"
    );
}
#[test]
fn processed_peer_evidence_retires_pending_callbacks_while_paused() {
    let (mut state, chat) = fixture();
    command_at(&mut state, &chat, "on", Now(0)).unwrap();
    command_at(&mut state, &chat, "pause", Now(1)).unwrap();
    peer_message_at(&mut state, &chat, 2, Now(2));
    assert!(state.bots.requests.is_empty());
    let effects = state.bots.supervisor.step(
        Event::Processed {
            bot: bot(&chat),
            topic: Topic::new("conversation", &chat),
            through: 2,
        },
        Now(3),
    );
    record(&mut state, effects);
    command_at(&mut state, &chat, "resume", Now(4)).unwrap();
    reconcile_at(&mut state, 5, |_| Ok(())).unwrap();
    assert!(
        bot_runs(&state).is_empty(),
        "processing by an active worker prevents a redundant wake"
    );
}
#[test]
fn publication_precedes_deferred_peer_admission_for_an_ordinary_active_worker() {
    use control_context::{
        turn_mailbox::{Disposition, Range, WorkingState},
        working_state::Payload,
    };
    let (mut state, chat) = fixture();
    command_at(&mut state, &chat, "on", Now(0)).unwrap();
    let run = state.runtime.runs[0].id().as_str().to_owned();
    state.runtime.runs[0].status = RunStatus::Running;
    state.agent_messages.push(serde_json::from_value(json!({"key":"peer-receipt","origin":"peer-run","chat":chat,"run":"peer-evidence","peer_cursor":2,"urgent":true})).unwrap());
    assert!(
        state.bots.requests.is_empty(),
        "retaining a peer receipt does not request a turn inside the tool"
    );
    reconcile_at(&mut state, 1, |_| Ok(())).unwrap();
    assert!(
        bot_runs(&state).is_empty(),
        "a reconcile between the active worker's read and publication must defer the wake"
    );
    assert!(state.bots.requests.is_empty());
    state.runtime.runs[0].status = RunStatus::Completed;
    state.chats[0].workspace = Some("published".into());
    state.chats[0].continuity = Some(Box::new(crate::turn_context::Managed {
        working: Some(WorkingState {
            revision: 1,
            run,
            generation: "ordinary-active-attempt".into(),
            checkpoint: "published".into(),
            payload: Payload {
                subgoal: "Dependency processed while working".into(),
                ..Default::default()
            },
            processed: vec![Range::Conversation {
                chat: chat.clone(),
                after: 0,
                through: 2,
            }],
            disposition: Disposition::Done,
        }),
        ..Default::default()
    }));
    let previous = serde_json::to_vec(&state).unwrap();
    assert!(reconcile_at(&mut state, 1, |_| Err(std::io::Error::other("disk full"))).is_err());
    assert_eq!(serde_json::to_vec(&state).unwrap(), previous);
    reconcile_at(&mut state, 2, |_| Ok(())).unwrap();
    assert!(
        bot_runs(&state).is_empty(),
        "already processed peer evidence must not admit an extra callback"
    );
    assert!(state.bots.requests.is_empty());

    let mut scoped: State = serde_json::from_slice(&previous).unwrap();
    let grant: crate::services::Grant =
        serde_json::from_value(json!({"id":"svc-peer","owner":{"node":"node-a","chat":"peer-owner"},"generation":1}))
            .unwrap();
    scoped.services.push(serde_json::from_value(json!({
            "resource":{"id":"svc-peer","owner":{"node":"node-a","chat":"peer-owner"},"generation":1,
                "image":format!("sha256:{}", "a".repeat(64)),"scope":{"network":"Offline","storage":"PrivateMemory"},"lease":[1,u64::MAX],"phase":"Requested"},
            "origin":{"run":"peer-run","attempt":"peer-attempt"},"actor":{"type":"local_operator"},"command":"true","uid":502,"gid":20
        })).unwrap());
    let mut evidence = scoped.runtime.runs[0].clone();
    evidence = evidence.with_id("peer-evidence");
    evidence.kind = RunKind::AgentMessage;
    evidence.source = "peer-message".into();
    evidence.queue_order += 1;
    evidence.resource_grants.push(grant.clone());
    scoped.runtime.runs.push(evidence);
    let mut owned: State = serde_json::from_slice(&serde_json::to_vec(&scoped).unwrap()).unwrap();
    let owned_service = serde_json::from_value(json!({
            "resource":{"id":"svc-owned","owner":{"node":"node-a","chat":chat},"generation":1,
                "image":format!("sha256:{}", "a".repeat(64)),"scope":{"network":"Offline","storage":"PrivateMemory"},"lease":[1,u64::MAX],"phase":"Requested"},
            "origin":{"run":"active-run","attempt":"active-attempt"},"actor":{"type":"local_operator"},"command":"true","uid":502,"gid":20
        })).unwrap();
    *owned.services = vec![owned_service];
    let own_grant = owned.services[0].grant();
    owned.runtime.runs.last_mut().unwrap().resource_grants = vec![own_grant];
    reconcile_at(&mut owned, 2, |_| Ok(())).unwrap();
    assert!(
        bot_runs(&owned).is_empty(),
        "implicit ownership already grants access; processed plain peer evidence needs no extra turn"
    );
    reconcile_at(&mut scoped, 2, |_| Ok(())).unwrap();
    assert_eq!(
        bot_runs(&scoped).len(),
        1,
        "reading a grant offer must not suppress its next-turn activation"
    );
    assert_eq!(bot_runs(&scoped)[0].resource_grants, vec![grant]);
}
#[test]
fn one_shot_wakes_do_not_enable_unattended_continuation() {
    let (mut state, chat) = fixture();
    command_at(&mut state, &chat, "on every 5", Now(0)).unwrap();
    assert!(continuation_enabled(&state, &chat));
    let mut definition = state.bots.supervisor.definitions().next().unwrap().clone();
    definition.restart = Restart::Temporary;
    state.bots.supervisor.step(Event::Define(definition), Now(1));
    assert!(defined(&state, &chat));
    assert!(!continuation_enabled(&state, &chat));
}
#[test]
fn a_new_bot_does_not_receive_another_bots_undrained_backlog() {
    let (mut state, first) = fixture();
    command_at(&mut state, &first, "on", Now(0)).unwrap();
    post(&mut state, None, "Only the first bot was subscribed");
    let second = crate::chat::create(&mut state);
    state.chats.iter_mut().find(|c| c.id == second).unwrap().room = Some("general".into());
    crate::chat::send(&mut state, &second, "Start a fresh playtest", "test").unwrap();
    state.runtime.runs.last_mut().unwrap().status = RunStatus::Completed;
    command_at(&mut state, &second, "on", Now(1)).unwrap();
    reconcile_at(&mut state, 2, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 1);
    assert_eq!(bot_runs(&state)[0].chat_id.as_deref(), Some(first.as_str()));
    post(&mut state, None, "Both are now subscribed");
    reconcile_at(&mut state, 3, |_| Ok(())).unwrap();
    assert!(
        bot_runs(&state)
            .iter()
            .any(|r| r.chat_id.as_deref() == Some(second.as_str()))
    );
}
#[test]
fn missing_handoff_recovery_is_durable_once_and_never_replays_failed_effects() {
    let (mut state, chat) = fixture();
    command_at(&mut state, &chat, "on", Now(0)).unwrap();
    state.chats[0].continuity = Some(Box::new(crate::turn_context::Managed::default()));
    post(&mut state, Some("peer"), "A relevant callback");
    reconcile_at(&mut state, 1000, |_| Ok(())).unwrap();
    let index = state.runtime.runs.len() - 1;
    let id = state.runtime.runs[index].id().as_str().to_owned();
    let generation = format!("{id}-attempt-1");
    let run = &mut state.runtime.runs[index];
    run.status = RunStatus::Completed;
    *run.result = "Verified the worker entrypoint at /workspace/task/main.rs".into();
    run.attempts.push(crate::usage::Attempt {
        context_trace: Some(Box::new(crate::turn_context::TraceRef {
            generation: generation.clone(),
            at: 0,
            sha256: String::new(),
            bytes: 0,
            version: 1,
        })),
        workspace_id: Some(generation),
        artifact: Some("published".into()),
        turn_mailbox: Some(Box::default()).into(),
        ..Default::default()
    });
    state.chats[0].workspace = Some("published".into());
    assert!(needs_recovery(&state, index));
    for status in ["failed", "interrupted", "cancelled", "waiting", "continued"] {
        state.runtime.runs[index].status = RunStatus::named(status);
        assert!(
            !needs_recovery(&state, index),
            "{status} requires its own recovery/decision path"
        );
    }
    state.runtime.runs[index].status = RunStatus::Completed;
    state.chats[0].workspace = Some("newer-checkpoint".into());
    assert!(!needs_recovery(&state, index));
    state.chats[0].workspace = Some("published".into());
    state.chats[0].project = Some(crate::projects::Project {
        pending: true,
        ..Default::default()
    });
    assert!(
        !needs_recovery(&state, index),
        "folder approval must not become an automatic retry loop"
    );
    state.chats[0].project = None;
    state.bots.approvals.push(Approval {
        id: "pending".into(),
        chat: chat.clone(),
        requester: chat.clone(),
        origin: id.clone(),
        every_minutes: None,
        room: true,
        decision: Decision::Pending,
        acknowledged: false,
    });
    assert!(!needs_recovery(&state, index), "operator approval is a genuine wait");
    state.bots.approvals.clear();
    state.runtime.runs[index].spawns.push(serde_json::from_value(json!({"generation":"attempt","nonce":"n","input":{"objectives":["Inspect a dependency"]},"children":[],"notify":true})).unwrap());
    assert!(
        !needs_recovery(&state, index),
        "asynchronous child completion already supplies a callback"
    );
    state.runtime.runs[index].spawns.clear();
    // A rejected handoff earns an immediate recovery turn; see
    // `a_turn_without_any_handoff_waits_instead_of_continuing` for the other case.
    reject_handoff(&mut state, index, "Processed source budget exceeded");
    let before = serde_json::to_vec(&state).unwrap();
    assert!(reconcile_at(&mut state, 40_000, |_| Err(io::Error::other("disk full"))).is_err());
    assert_eq!(serde_json::to_vec(&state).unwrap(), before);
    reconcile_at(&mut state, 40_000, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 2);
    let successor = state.runtime.runs.last().unwrap();
    assert_eq!(
        successor.bot_turn.as_ref().unwrap().recovery.as_deref(),
        Some(id.as_str())
    );
    assert_eq!(successor.bot_turn.as_ref().unwrap().reasons, [Reason::Continue]);
    let stored = serde_json::to_vec(&state).unwrap();
    let mut recovered: State = serde_json::from_slice(&stored).unwrap();
    reconcile_at(&mut recovered, 41_000, |_| Ok(())).unwrap();
    assert_eq!(
        bot_runs(&recovered).len(),
        2,
        "recovery retains the outstanding successor after restart"
    );

    let mut steered: State = serde_json::from_slice(&before).unwrap();
    crate::chat::send(&mut steered, &chat, "Use the new direction instead", "test").unwrap();
    assert!(
        !needs_recovery(&steered, index),
        "newer user input supplies the next writer"
    );
    let mut direct: State = serde_json::from_slice(&before).unwrap();
    direct.chats[0].continuity.as_mut().unwrap().working = Some(control_context::turn_mailbox::WorkingState {
        revision: 1,
        run: direct.runtime.runs[0].id().as_str().to_owned(),
        generation: "earlier".into(),
        checkpoint: "published".into(),
        payload: control_context::working_state::Payload {
            subgoal: "Earlier goal completed".into(),
            ..Default::default()
        },
        processed: vec![],
        disposition: control_context::turn_mailbox::Disposition::Done,
    });
    assert!(
        !needs_recovery(&direct, index),
        "a room callback cannot silently reopen a completed goal"
    );
    direct.runtime.runs[index].bot_turn = None;
    direct.runtime.runs[index].kind = RunKind::Chat;
    assert!(
        needs_recovery(&direct, index),
        "new authorised input can start more work after an earlier goal completed"
    );
    reconcile_at(&mut direct, 40_000, |_| Ok(())).unwrap();
    assert_eq!(
        bot_runs(&direct).len(),
        1,
        "a direct managed chat session also recovers without a human continue"
    );
    let stored = serde_json::to_vec(&direct).unwrap();
    let mut direct: State = serde_json::from_slice(&stored).unwrap();
    reconcile_at(&mut direct, 41_000, |_| Ok(())).unwrap();
    assert_eq!(
        bot_runs(&direct).len(),
        1,
        "the direct-session recovery stamp is durable"
    );
}
#[test]
fn committed_idle_wait_does_not_turn_telemetry_into_constant_restarts() {
    use control_context::{
        turn_mailbox::{Disposition, WorkingState},
        working_state::Payload,
    };
    let (mut state, chat) = fixture();
    command_at(&mut state, &chat, "on", Now(0)).unwrap();
    let id = state.runtime.runs[0].id().as_str().to_owned();
    state.chats[0].workspace = Some("published".into());
    state.chats[0].continuity = Some(Box::new(crate::turn_context::Managed {
        working: Some(WorkingState {
            revision: 1,
            run: id,
            generation: "attempt".into(),
            checkpoint: "published".into(),
            payload: Payload {
                subgoal: "Wait for a meaningful condition".into(),
                ..Default::default()
            },
            processed: vec![],
            disposition: Disposition::Wait {
                topics: vec![],
                recheck_seconds: Some(60),
            },
        }),
        ..Default::default()
    }));
    reconcile_at(&mut state, 1000, |_| Ok(())).unwrap();
    post(&mut state, Some("peer"), "An unchanged observation");
    reconcile_at(&mut state, 2000, |_| Ok(())).unwrap();
    assert!(bot_runs(&state).is_empty());
    reconcile_at(&mut state, 60_999, |_| Ok(())).unwrap();
    assert!(bot_runs(&state).is_empty());
    reconcile_at(&mut state, 61_000, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 1, "the bounded recheck preserves liveness");
}
#[test]
fn committed_runnable_work_resumes_once_and_failed_saves_retain_the_intent() {
    use control_context::{
        turn_mailbox::{Disposition, WorkingState},
        working_state::Payload,
    };
    let (mut state, chat) = fixture();
    command(&mut state, &chat, "on").unwrap();
    let id = state.runtime.runs[0].id().as_str().to_owned();
    state.chats[0].workspace = Some("published".into());
    state.chats[0].continuity = Some(Box::new(crate::turn_context::Managed {
        working: Some(WorkingState {
            revision: 1,
            run: id,
            generation: "attempt".into(),
            checkpoint: "published".into(),
            payload: Payload {
                subgoal: "Finish the goal".into(),
                ..Default::default()
            },
            processed: vec![],
            disposition: Disposition::Continue,
        }),
        ..Default::default()
    }));
    let before = serde_json::to_value(&state).unwrap();
    assert!(reconcile_at(&mut state, 1_000, |_| Err(io::Error::other("disk full"))).is_err());
    assert_eq!(serde_json::to_value(&state).unwrap(), before);
    reconcile_at(&mut state, 1_000, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 1);
    assert!(bot_runs(&state)[0].objective.contains("unfinished runnable work"));
    assert!(
        bot_runs(&state)[0]
            .objective
            .starts_with("Bot wake: continue the original goal in this active session.")
    );
    assert!(
        !bot_runs(&state)[0].objective.contains("room posts"),
        "a wake without room posts lists none"
    );
    let stored = serde_json::to_vec(&state).unwrap();
    let mut recovered: State = serde_json::from_slice(&stored).unwrap();
    recovered.runtime.runs.last_mut().unwrap().status = RunStatus::Completed;
    reconcile_at(&mut recovered, 40_000, |_| Ok(())).unwrap();
    assert_eq!(
        bot_runs(&recovered).len(),
        1,
        "one successor per committed working revision, including after restart"
    );
}

#[test]
fn room_messages_wake_a_bot_once_and_its_finished_turn_releases_the_next() {
    let (mut state, chat) = fixture();
    assert_eq!(
        command(&mut state, &chat, "on"),
        Ok("Bot started. It sleeps until room messages or its timer wake it.")
    );
    assert_eq!(status(&state, &chat).as_deref(), Some("Bot · sleeping · room #general"));
    reconcile_at(&mut state, 1_000, |_| Ok(())).unwrap();
    assert!(bot_runs(&state).is_empty(), "no events yet");
    post(&mut state, Some("c-other"), "Alice found iron");
    reconcile_at(&mut state, 2_000, |_| Ok(())).unwrap();
    let runs = bot_runs(&state);
    assert_eq!(runs.len(), 1);
    assert_eq!(
        (runs[0].source.as_str(), runs[0].chat_id.as_deref()),
        ("bot", Some(chat.as_str()))
    );
    assert!(runs[0].objective.contains("new messages in room #general"));
    assert!(
        runs[0]
            .objective
            .contains("This wake lists the room posts that woke you"),
        "a room-post wake says its posts are listed"
    );
    assert!(state.chats[0].messages.last().unwrap().text.starts_with("Bot woke:"));
    post(&mut state, Some("c-other"), "Cass needs wood");
    post(&mut state, Some(&chat), "own post");
    reconcile_at(&mut state, 3_000, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 1, "one turn at a time");
    let first = state
        .runtime
        .runs
        .iter()
        .position(|run| run.bot_turn.is_some())
        .unwrap();
    state.runtime.runs[first].status = RunStatus::Completed;
    reconcile_at(&mut state, 40_000, |_| Ok(())).unwrap();
    assert_eq!(
        bot_runs(&state).len(),
        2,
        "pending messages wake the next turn after the cooldown"
    );
    assert_eq!(status(&state, &chat).as_deref(), Some("Bot · queued · room #general"));
}

#[test]
fn recorded_room_updates_do_not_wake_or_acknowledge_and_notifications_still_wake() {
    let (mut state, chat) = fixture();
    command(&mut state, &chat, "on").unwrap();
    let cursor = crate::rooms::inbox_cursor(&state, &chat);
    for _ in 0..100 {
        post(&mut state, Some("peer"), "Retained progress observation");
        state.collective.posts.last_mut().unwrap().delivery = crate::rooms::Delivery::Record;
    }
    assert!(reconcile_at(&mut state, 1_000, |_| Err(std::io::Error::other("disk"))).is_err());
    reconcile_at(&mut state, 1_000, |_| Ok(())).unwrap();
    assert!(bot_runs(&state).is_empty());
    assert_eq!(crate::rooms::inbox_cursor(&state, &chat), cursor);
    state = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    reconcile_at(&mut state, 2_000, |_| Ok(())).unwrap();
    assert!(bot_runs(&state).is_empty());
    post(&mut state, Some("peer"), "Dependency ready; continue the build");
    reconcile_at(&mut state, 3_000, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 1);
    let first = state.runtime.runs.iter().position(|r| r.bot_turn.is_some()).unwrap();
    state.runtime.runs[first].status = RunStatus::Completed;
    post(&mut state, Some("lead"), "Recorded audit of the same milestone");
    state.collective.posts.last_mut().unwrap().delivery = crate::rooms::Delivery::Record;
    reconcile_at(&mut state, 40_000, |_| Ok(())).unwrap();
    assert_eq!(
        bot_runs(&state).len(),
        1,
        "a recorded lead update must not create an echo turn"
    );
    post(&mut state, None, "Human steering remains actionable");
    reconcile_at(&mut state, 80_000, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 2);
}

#[test]
fn timers_wake_bots_without_rooms_and_commands_validate() {
    let (mut state, chat) = fixture();
    state.chats[0].room = None;
    assert!(command(&mut state, &chat, "on").is_err(), "no room and no interval");
    assert!(command(&mut state, &chat, "on every 0").is_err());
    assert!(command(&mut state, &chat, "on every 2000").is_err());
    assert!(command(&mut state, &chat, "pause").is_err());
    assert!(command(&mut state, &chat, "dance").is_err());
    command(&mut state, &chat, "on every 5").unwrap();
    let started = now_ms();
    reconcile_at(&mut state, started + 60_000, |_| Ok(())).unwrap();
    assert!(bot_runs(&state).is_empty());
    reconcile_at(&mut state, started + 300_000, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 1);
    assert!(bot_runs(&state)[0].objective.contains("scheduled check-in"));
}

#[test]
fn listening_and_bots_are_exclusive_and_stop_waits_for_the_turn() {
    let (mut state, chat) = fixture();
    crate::rooms::listen(&mut state, &chat, true).unwrap();
    assert!(command(&mut state, &chat, "on").is_err());
    crate::rooms::listen(&mut state, &chat, false).unwrap();
    command(&mut state, &chat, "on").unwrap();
    post(&mut state, None, "operator: can any agent scout the cave?");
    reconcile_at(&mut state, 1_000, |_| Ok(())).unwrap();
    command(&mut state, &chat, "off").unwrap();
    assert_eq!(status(&state, &chat).as_deref(), Some("Bot · stopping · room #general"));
    let turn = state
        .runtime
        .runs
        .iter()
        .position(|run| run.bot_turn.is_some())
        .unwrap();
    state.runtime.runs[turn].status = RunStatus::Completed;
    reconcile_at(&mut state, 2_000, |_| Ok(())).unwrap();
    assert!(!defined(&state, &chat));
    post(&mut state, None, "after stop");
    reconcile_at(&mut state, 50_000, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 1);
}

#[test]
fn failed_saves_roll_back_and_full_queues_keep_the_request() {
    let (mut state, chat) = fixture();
    command(&mut state, &chat, "on").unwrap();
    post(&mut state, None, "hello");
    let runs = state.runtime.runs.len();
    assert!(reconcile_at(&mut state, 1_000, |_| Err(std::io::Error::other("disk"))).is_err());
    assert_eq!(state.runtime.runs.len(), runs);
    assert_eq!(state.bots.room_cursor, 0, "the post is offered again");
    for index in 0..crate::scheduler::MAX_PENDING {
        state.runtime.enqueue(format!("filler {index}"), RunKind::Chat, "test");
    }
    reconcile_at(&mut state, 1_000, |_| Ok(())).unwrap();
    assert!(bot_runs(&state).is_empty());
    assert_eq!(state.bots.requests.len(), 1, "the requested turn waits for queue space");
    for run in state.runtime.runs.iter_mut() {
        if run.source == "test" {
            run.status = RunStatus::Completed;
        }
    }
    reconcile_at(&mut state, 2_000, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 1);
    assert!(state.bots.requests.is_empty());
}

#[test]
fn command_steps_never_drop_turn_requests_for_any_bot() {
    let (mut state, chat) = fixture();
    command_at(&mut state, &chat, "on", Now(0)).unwrap();
    command_at(&mut state, &chat, "pause", Now(1)).unwrap();
    post(&mut state, Some("c-other"), "while paused");
    reconcile_at(&mut state, 2, |_| Ok(())).unwrap();
    assert!(bot_runs(&state).is_empty());
    command_at(&mut state, &chat, "resume", Now(3)).unwrap();
    assert_eq!(
        state.bots.requests.len(),
        1,
        "resuming with pending events records the turn"
    );
    reconcile_at(&mut state, 4, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 1);

    let other = crate::chat::create(&mut state);
    let index = state.chats.iter().position(|session| session.id == other).unwrap();
    state.chats[index].room = None;
    crate::chat::send(&mut state, &other, "Check the farm", "test").unwrap();
    state.runtime.runs.last_mut().unwrap().status = RunStatus::Completed;
    command_at(&mut state, &other, "on every 1", Now(10)).unwrap();
    command_at(&mut state, &chat, "pause", Now(60_010)).unwrap();
    assert!(
        state.bots.requests.iter().any(|request| request.chat.0 == other),
        "another bot's due timer turn is recorded during this command"
    );
    reconcile_at(&mut state, 60_020, |_| Ok(())).unwrap();
    assert!(
        bot_runs(&state)
            .iter()
            .any(|run| run.chat_id.as_deref() == Some(other.as_str()))
    );
}

#[test]
fn requested_turns_survive_a_restart_and_are_queued_once() {
    let (mut state, chat) = fixture();
    command_at(&mut state, &chat, "on", Now(0)).unwrap();
    for index in 0..crate::scheduler::MAX_PENDING {
        state.runtime.enqueue(format!("filler {index}"), RunKind::Chat, "test");
    }
    post(&mut state, Some("c-other"), "while the queue is full");
    reconcile_at(&mut state, 1, |_| Ok(())).unwrap();
    assert_eq!(state.bots.requests.len(), 1);
    let mut restored: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    for run in restored.runtime.runs.iter_mut() {
        if run.source == "test" {
            run.status = RunStatus::Completed;
        }
    }
    reconcile_at(&mut restored, 2, |_| Ok(())).unwrap();
    reconcile_at(&mut restored, 3, |_| Ok(())).unwrap();
    assert_eq!(
        bot_runs(&restored).len(),
        1,
        "the persisted request is queued exactly once"
    );
    assert!(restored.bots.requests.is_empty());
}

#[test]
fn large_room_backlogs_are_offered_in_bounded_passes() {
    let (mut state, chat) = fixture();
    command_at(&mut state, &chat, "on", Now(0)).unwrap();
    for index in 0..600 {
        post(&mut state, Some("c-other"), &format!("message {index}"));
    }
    reconcile_at(&mut state, 1, |_| Ok(())).unwrap();
    assert_eq!(state.bots.room_cursor, POSTS_PER_PASS);
    reconcile_at(&mut state, 2, |_| Ok(())).unwrap();
    reconcile_at(&mut state, 3, |_| Ok(())).unwrap();
    assert_eq!(state.bots.room_cursor, 600);
    assert_eq!(bot_runs(&state).len(), 1, "the backlog coalesces into one turn");
}

#[test]
fn bot_commands_through_chat_roll_back_when_the_save_fails() {
    let (mut state, chat) = fixture();
    let send = serde_json::json!({"id": chat, "message": "/bot on every 10"});
    assert!(
        crate::session_http::change_with_save(&mut state, "control_chat_send", &send, |_: &mut crate::State| Err(
            std::io::Error::other("disk")
        ))
        .is_err()
    );
    assert!(!defined(&state, &chat), "a failed save leaves no bot behind");
    crate::session_http::change_with_save(&mut state, "control_chat_send", &send, |_: &mut crate::State| Ok(()))
        .unwrap();
    assert_eq!(
        status(&state, &chat).as_deref(),
        Some("Bot · sleeping · room #general, every 10 min")
    );
    let listen = serde_json::json!({"id": chat, "message": "/listen"});
    assert!(
        crate::session_http::change_with_save(&mut state, "control_chat_send", &listen, |_: &mut crate::State| Ok(()))
            .is_err(),
        "/listen refuses while a bot runs"
    );
    let off = serde_json::json!({"id": chat, "message": "/listen off"});
    assert!(
        crate::session_http::change_with_save(&mut state, "control_chat_send", &off, |_: &mut crate::State| Ok(()))
            .is_err(),
        "/listen off cannot remove a bot's inbox"
    );
    assert!(state.collective.room_watches.iter().any(|watch| watch.chat == chat));
}

#[test]
fn idle_passes_skip_work_until_an_event_or_deadline() {
    let (mut state, chat) = fixture();
    command_at(&mut state, &chat, "on every 5", Now(0)).unwrap();
    let mut saves = 0;
    reconcile_at(&mut state, 60_000, |_| {
        saves += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(saves, 0, "a sleeping bot with nothing due does no work");
    post(&mut state, Some("c-other"), "news");
    reconcile_at(&mut state, 61_000, |_| {
        saves += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(saves, 1, "new room posts are offered");
}

fn requester() -> (State, String, String) {
    let (mut state, parent) = fixture();
    let run = &mut state.runtime.runs[0];
    run.status = RunStatus::Running;
    run.attempts.push(crate::usage::Attempt {
        workspace_id: Some("attempt-a".into()),
        ..Default::default()
    });
    let child = spawned(&mut state, &parent, "Farm agent");
    (state, parent, child)
}
fn spawned(state: &mut State, parent: &str, title: &str) -> String {
    let child = crate::chat::create(state);
    let session = state.chats.iter_mut().find(|session| session.id == child).unwrap();
    session.parent_chat = Some(parent.into());
    session.room = Some("general".into());
    crate::chat::send(state, &child, "Farm wheat", "test").unwrap();
    state
        .chats
        .iter_mut()
        .find(|session| session.id == child)
        .unwrap()
        .title = title.into();
    state.runtime.runs.last_mut().unwrap().status = RunStatus::Completed;
    child
}
fn ask(state: &mut State, nonce: &str, chat: &str, every_minutes: Option<u64>) -> io::Result<Value> {
    let run = state.runtime.runs[0].id().as_str().to_owned();
    let attempt = AttemptRef {
        run: &run,
        generation: "attempt-a",
        nonce,
    };
    handle(
        state,
        &attempt,
        BotCall::Request {
            chat_id: chat.into(),
            every_minutes,
            room: true,
        },
        |_| Ok(()),
    )
}
#[test]
fn an_agent_sets_a_timer_only_when_its_team_selected_the_timers_gene() {
    // Run AD: players woke themselves every two minutes and spent more than
    // joystick play. A timer is opt-in for the team; events wake without one.
    let (mut state, _, child) = requester();
    state.chats[0].lenses = None;
    let refused = ask(&mut state, "timer-off", &child, Some(5)).unwrap_err().to_string();
    assert!(
        refused.contains("timers gene") && refused.contains("omit every_minutes"),
        "{refused}"
    );
    state.chats[0].lenses = Some(vec!["timers".into()]);
    assert!(ask(&mut state, "timer-on", &child, Some(5)).is_ok());
}
#[test]
fn descendant_bot_requests_reach_ancestors_and_fence_other_actors_and_trees() {
    let (mut state, parent, child) = requester();
    let grandchild = spawned(&mut state, &child, "Grandchild");
    let index = state.runtime.runs.len() - 1;
    state.runtime.runs[index].status = RunStatus::Running;
    state.runtime.runs[index].attempts.push(crate::usage::Attempt {
        workspace_id: Some("child-attempt".into()),
        ..Default::default()
    });
    let run = state.runtime.runs[index].id().as_str().to_owned();
    let before = decision_revision(&state);
    let value = handle(
        &mut state,
        &AttemptRef {
            run: &run,
            generation: "child-attempt",
            nonce: "nested-bot",
        },
        BotCall::Request {
            chat_id: grandchild.clone(),
            every_minutes: Some(5),
            room: true,
        },
        |_| Ok(()),
    )
    .unwrap();
    let id = value["request_id"].as_str().unwrap();
    assert_ne!(before, decision_revision(&state));
    assert_eq!(pending_count(&state, &parent), 1);
    assert_eq!(pending_count(&state, &child), 1);
    assert!(crate::chat::requests(&state, &parent).unwrap().contains(id));
    assert!(
        crate::chat::detail(&state, &parent).unwrap()["pending_bots"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["request_id"] == id)
    );
    let unrelated = crate::chat::create(&mut state);
    assert_eq!(pending_count(&state, &unrelated), 0);
    assert!(decide(&mut state, id, true, Some(&unrelated), Now(0)).is_err());
    let parent_index = state.chats.iter().position(|c| c.id == parent).unwrap();
    state.chats[parent_index].actor = identity::Actor::Unknown;
    assert_eq!(pending_count(&state, &parent), 0);
    assert!(decide(&mut state, id, true, Some(&parent), Now(0)).is_err());
    state.chats[parent_index].actor = identity::Actor::LocalOperator;
    let shared = crate::store::Store::new(state);
    let writer = control_journal::writer::Writer::new(
        &crate::test_support::threads(),
        crate::store::scripted::Disk::default(),
        crate::store::scripted::quick,
    );
    let payload = format!("id={id}&return_chat={parent}&allow=yes&response=json");
    let response = match http_with_save(
        &shared,
        "POST",
        "/tools/bots",
        payload.as_bytes(),
        crate::store::scripted::refused,
    )
    .unwrap()
    {
        crate::server::routes::Response::Built(bytes) => bytes,
        _ => panic!("expected built response"),
    };
    assert!(String::from_utf8(response).unwrap().starts_with("HTTP/1.1 400"));
    assert_eq!(pending_count(&shared.guard().unwrap(), &parent), 1);
    let response = match http_with_save(
        &shared,
        "POST",
        "/tools/bots",
        payload.as_bytes(),
        crate::store::scripted::stage(&writer),
    )
    .unwrap()
    {
        crate::server::routes::Response::Built(bytes) => bytes,
        _ => panic!("expected built response"),
    };
    assert!(String::from_utf8(response).unwrap().starts_with("HTTP/1.1 200"));
    let state = shared.guard().unwrap();
    assert!(defined(&state, &grandchild));
    assert_eq!(pending_count(&state, &parent), 0);
}
fn finish_requesting_turn(state: &mut State) {
    state.runtime.runs[0].status = RunStatus::Completed;
}

#[test]
fn an_agent_requests_bots_for_its_children_and_resumes_with_the_operators_decisions() {
    let (mut state, parent, child) = requester();
    let other = spawned(&mut state, &parent, "Mine agent");
    let first = ask(&mut state, "n1", &child, None).unwrap();
    let id = first["request_id"].as_str().unwrap().to_owned();
    assert_eq!(
        ask(&mut state, "n1", &child, None).unwrap()["request_id"],
        first["request_id"],
        "retries are idempotent"
    );
    let dup = ask(&mut state, "n2", &child, None).unwrap();
    assert_eq!(dup["status"], "already_pending");
    assert_eq!(
        dup["request_id"], first["request_id"],
        "one pending request per chat; duplicate returns existing pending request"
    );
    assert_eq!(pending_count(&state, &parent), 1);
    let second = ask(&mut state, "n3", &other, Some(10)).unwrap()["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!defined(&state, &child), "a request grants nothing");
    assert!(pending_panel(&pending(&state, &parent), &parent).contains(&format!("value='{id}'")));
    assert_eq!(pending_json(&state, &parent).as_array().unwrap().len(), 2);

    crate::chat::send(&mut state, &parent, &format!("/bot allow {id}"), "discord").unwrap();
    assert!(defined(&state, &child));
    finish_requesting_turn(&mut state);
    let runs = state.runtime.runs.len();
    reconcile_at(&mut state, 10, |_| Ok(())).unwrap();
    assert_eq!(
        state.runtime.runs.len(),
        runs,
        "the requester waits until every request is decided"
    );

    command_at(&mut state, &other, &format!("deny {second}"), Now(20)).unwrap();
    assert!(!defined(&state, &other));
    reconcile_at(&mut state, 30, |_| Ok(())).unwrap();
    let resumed = state.runtime.runs.last().unwrap();
    assert_eq!(
        (resumed.kind.as_str(), resumed.chat_id.as_deref()),
        ("bot-decision", Some(parent.as_str()))
    );
    assert!(
        resumed
            .objective
            .contains(crate::callsigns::name(&state.chats, &child).unwrap().as_ref())
            && resumed.objective.contains("approved")
            && resumed.objective.contains("denied")
    );
    assert!(pending_json(&state, &parent).as_array().unwrap().is_empty());
    let runs = state.runtime.runs.len();
    reconcile_at(&mut state, 40, |_| Ok(())).unwrap();
    assert_eq!(state.runtime.runs.len(), runs, "decisions resume the requester once");
}

#[test]
fn bots_may_request_bots_only_within_their_conversation() {
    let (mut state, parent, child) = requester();
    let grandchild = spawned(&mut state, &child, "Scout");
    assert!(
        ask(&mut state, "n1", &grandchild, None).is_ok(),
        "descendants through children"
    );
    let stranger = crate::chat::create(&mut state);
    state.chats.last_mut().unwrap().room = Some("general".into());
    crate::chat::send(&mut state, &stranger, "Unrelated", "test").unwrap();
    assert!(ask(&mut state, "n2", &stranger, None).is_err(), "unrelated chats");
    state.chats.iter_mut().find(|session| session.id == child).unwrap().room = None;
    assert!(ask(&mut state, "n3", &child, None).is_err(), "no room and no timer");
    assert!(ask(&mut state, "n4", &child, Some(0)).is_err());
    assert!(ask(&mut state, "n5", &child, Some(5)).is_ok());
    assert!(ask(&mut state, "bad nonce", &parent, Some(5)).is_err());
    state.runtime.runs[0].attempts.last_mut().unwrap().workspace_id = Some("attempt-b".into());
    assert!(ask(&mut state, "n6", &parent, Some(5)).is_err(), "stale attempts");
    let first = format!("allow {}", state.bots.approvals[0].id);
    assert!(
        command_at(&mut state, &stranger, &first, Now(1)).is_err(),
        "decided only from the requesting or target chat"
    );
}

#[test]
fn a_leads_helper_may_request_bots_for_controllers_another_helper_spawned() {
    let (mut state, parent, _child) = requester();
    let setup = spawned(&mut state, &parent, "Setup");
    let alice = spawned(&mut state, &setup, "Alice");
    let helper = spawned(&mut state, &parent, "Helper");
    let run = state
        .runtime
        .runs
        .iter_mut()
        .rev()
        .find(|run| run.chat_id.as_deref() == Some(helper.as_str()))
        .unwrap();
    run.status = RunStatus::Running;
    run.attempts.push(crate::usage::Attempt {
        workspace_id: Some("attempt-h".into()),
        ..Default::default()
    });
    let id = run.id().as_str().to_owned();
    let mut call = |chat: &str, nonce: &str| {
        handle(
            &mut state,
            &AttemptRef {
                run: &id,
                generation: "attempt-h",
                nonce,
            },
            BotCall::Request {
                chat_id: chat.into(),
                every_minutes: Some(5),
                room: true,
            },
            |_| Ok(()),
        )
    };
    assert!(call(&alice, "n1").is_ok(), "a cousin in the same conversation");
    let other = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &other, "Another lead", "test").unwrap();
    let stranger = spawned(&mut state, &other, "Stranger");
    let mut call = |chat: &str, nonce: &str| {
        handle(
            &mut state,
            &AttemptRef {
                run: &id,
                generation: "attempt-h",
                nonce,
            },
            BotCall::Request {
                chat_id: chat.into(),
                every_minutes: Some(5),
                room: true,
            },
            |_| Ok(()),
        )
    };
    assert!(call(&stranger, "n2").is_err(), "another conversation's agents");
    assert!(call(&other, "n3").is_err(), "another lead");
}

#[test]
fn decisions_for_a_superseded_requester_are_recorded_without_a_new_turn() {
    let (mut state, parent, child) = requester();
    let id = ask(&mut state, "n1", &child, None).unwrap()["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    finish_requesting_turn(&mut state);
    crate::chat::send(&mut state, &parent, "Something else", "test").unwrap();
    state.runtime.runs.last_mut().unwrap().status = RunStatus::Completed;
    command_at(&mut state, &parent, &format!("deny {id}"), Now(1)).unwrap();
    let runs = state.runtime.runs.len();
    reconcile_at(&mut state, 2, |_| Ok(())).unwrap();
    assert_eq!(state.runtime.runs.len(), runs);
    let session = state.chats.iter().find(|session| session.id == parent).unwrap();
    assert!(session.messages.last().unwrap().text.contains("denied"));
    assert!(state.bots.approvals.iter().all(|a| a.acknowledged));
}

#[test]
fn approval_dispatch_follows_checkpoint_and_failed_saves_leave_no_wake() {
    let (mut state, parent, child) = requester();
    let id = ask(&mut state, "n1", &child, None).unwrap()["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    finish_requesting_turn(&mut state);
    command_at(&mut state, &parent, &format!("deny {id}"), Now(1)).unwrap();
    let before = serde_json::to_vec(&state).unwrap();
    let checkpointed = std::cell::Cell::new(false);
    let wakes = std::cell::Cell::new(0);
    assert!(
        reconcile_with_wake_at(
            &mut state,
            2,
            |_| Err(io::Error::other("disk full")),
            |effects: Effects| if effects.after_held_save(&Ok::<(), ()>(())).wake {
                wakes.set(wakes.get() + 1)
            }
        )
        .is_err()
    );
    assert_eq!(wakes.get(), 0);
    assert_eq!(serde_json::to_vec(&state).unwrap(), before);
    reconcile_with_wake_at(
        &mut state,
        2,
        |state| {
            assert!(state.bots.approvals.iter().all(|a| a.acknowledged));
            assert_eq!(state.runtime.runs.last().unwrap().kind, RunKind::BotDecision);
            checkpointed.set(true);
            Ok(())
        },
        |effects: Effects| {
            assert!(checkpointed.get());
            if effects.after_held_save(&Ok::<(), ()>(())).wake {
                wakes.set(wakes.get() + 1);
            }
        },
    )
    .unwrap();
    assert_eq!(wakes.get(), 1);
    let mut restored: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    reconcile_with_wake_at(
        &mut restored,
        2,
        |_| Ok(()),
        |effects| assert_eq!(effects, Effects::none(), "no replay wake"),
    )
    .unwrap();
}

#[test]
fn the_chat_panel_route_decides_and_rolls_back_failed_saves() {
    let (mut state, parent, child) = requester();
    let id = ask(&mut state, "n1", &child, None).unwrap()["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let shared = crate::store::Store::new(state);
    let writer = control_journal::writer::Writer::new(
        &crate::test_support::threads(),
        crate::store::scripted::Disk::default(),
        crate::store::scripted::quick,
    );
    let body = format!("id={id}&return_chat={parent}&allow=yes&response=json");
    let out = match http_with_save(
        &shared,
        "POST",
        "/tools/bots",
        body.as_bytes(),
        crate::store::scripted::refused,
    )
    .expect("handled /tools/bots")
    {
        crate::server::routes::Response::Built(bytes) => bytes,
        _ => panic!("expected built response"),
    };
    assert!(String::from_utf8_lossy(&out).starts_with("HTTP/1.1 400"));
    assert!(
        !defined(&shared.guard().unwrap(), &child),
        "a failed save leaves no bot behind"
    );
    let out = match http_with_save(
        &shared,
        "POST",
        "/tools/bots",
        body.as_bytes(),
        crate::store::scripted::stage(&writer),
    )
    .unwrap()
    {
        crate::server::routes::Response::Built(bytes) => bytes,
        _ => panic!("expected built response"),
    };
    assert!(String::from_utf8_lossy(&out).contains("\"ok\":true"));
    assert!(defined(&shared.guard().unwrap(), &child));
    let out = match http_with_save(
        &shared,
        "POST",
        "/tools/bots",
        format!("id={id}&return_chat={parent}&deny=yes").as_bytes(),
        crate::store::scripted::stage(&writer),
    )
    .unwrap()
    {
        crate::server::routes::Response::Built(bytes) => bytes,
        _ => panic!("expected built response"),
    };
    assert!(
        String::from_utf8_lossy(&out).starts_with("HTTP/1.1 400"),
        "decided requests are not pending"
    );
    assert!(
        http_with_save(
            &shared,
            "POST",
            "/tools/ports",
            b"",
            crate::store::scripted::stage(&writer)
        )
        .is_none()
    );
}

#[test]
fn earlier_continued_runs_do_not_block_resuming_the_requester() {
    let (mut state, parent, child) = requester();
    let index = state.runtime.runs.len();
    crate::chat::send(&mut state, &parent, "Earlier delegated work", "test").unwrap();
    state.runtime.runs[index].status = RunStatus::Continued;
    state.runtime.runs.rebuild(|runs| runs.rotate_left(1));
    let id = ask_last(&mut state, "n1", &child).unwrap()["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    state.runtime.runs.last_mut().unwrap().status = RunStatus::Completed;
    command_at(&mut state, &parent, &format!("deny {id}"), Now(1)).unwrap();
    reconcile_at(&mut state, 2, |_| Ok(())).unwrap();
    assert_eq!(state.runtime.runs.last().unwrap().kind, RunKind::BotDecision);
}
fn ask_last(state: &mut State, nonce: &str, chat: &str) -> io::Result<Value> {
    let run = state.runtime.runs.last().unwrap().id().as_str().to_owned();
    let attempt = AttemptRef {
        run: &run,
        generation: "attempt-a",
        nonce,
    };
    handle(
        state,
        &attempt,
        BotCall::Request {
            chat_id: chat.into(),
            every_minutes: None,
            room: true,
        },
        |_| Ok(()),
    )
}

#[test]
fn a_one_shot_callback_can_request_the_next_stage_and_pause_is_durable() {
    let (mut state, chat) = fixture();
    watching(&mut state, &chat, "w-chain");
    assert!(arm_at(&mut state, &chat, Now(0)).unwrap());
    state.watches[0].observe_for_test(1, None);
    reconcile_at(&mut state, 1, |_| Ok(())).unwrap();
    let first = state.runtime.runs.len() - 1;
    assert!(arm_at(&mut state, &chat, Now(2)).unwrap());
    state.watches[0].observe_for_test(2, None);
    state.runtime.runs[first].status = RunStatus::Completed;
    let mut restored: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    reconcile_at(&mut restored, 3, |_| Ok(())).unwrap();
    assert_eq!(
        bot_runs(&restored).len(),
        2,
        "the explicit next callback survives restart"
    );
    restored.runtime.runs.last_mut().unwrap().status = RunStatus::Completed;
    reconcile_at(&mut restored, 4, |_| Ok(())).unwrap();
    assert!(
        !defined(&restored, &chat),
        "one rearm does not turn into a permanent bot"
    );

    command_at(&mut state, &chat, "off", Now(5)).unwrap();
    reconcile_at(&mut state, 6, |_| Ok(())).unwrap();
    command_at(&mut state, &chat, "on every 1", Now(7)).unwrap();
    let run = state.runtime.runs.last_mut().unwrap();
    run.status = RunStatus::Running;
    let mut attempt = crate::usage::Attempt::new();
    attempt.workspace_id = Some("pause-attempt".into());
    run.attempts.push(attempt);
    let run = run.id().as_str().to_owned();
    let attempt = AttemptRef {
        run: &run,
        generation: "pause-attempt",
        nonce: "pause",
    };
    assert!(
        handle(&mut state, &attempt, BotCall::Pause, |_| Err(io::Error::other(
            "disk full"
        )))
        .is_err()
    );
    assert_ne!(state.bots.supervisor.status(&bot(&chat)), Some(Status::Paused));
    handle(&mut state, &attempt, BotCall::Pause, |_| Ok(())).unwrap();
    assert_eq!(state.bots.supervisor.status(&bot(&chat)), Some(Status::Paused));
    state.runtime.runs.last_mut().unwrap().status = RunStatus::Completed;
    let count = state.runtime.runs.len();
    reconcile_at(&mut state, 1_000_000, |_| Ok(())).unwrap();
    assert_eq!(state.runtime.runs.len(), count, "a real pause stops timer wakes");
}

#[test]
fn control_initiated_turns_after_a_request_do_not_drop_its_resume() {
    let (mut state, parent, child) = requester();
    let id = ask(&mut state, "n1", &child, None).unwrap()["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    finish_requesting_turn(&mut state);
    let continuation = crate::chat::continuation(
        &state,
        &parent,
        0,
        "Message from the lead".into(),
        RunKind::AgentMessage,
        "agent-message",
    )
    .unwrap();
    state.runtime.runs.push(continuation);
    state.runtime.runs.last_mut().unwrap().status = RunStatus::Completed;
    command_at(&mut state, &parent, &format!("deny {id}"), Now(1)).unwrap();
    reconcile_at(&mut state, 2, |_| Ok(())).unwrap();
    assert_eq!(state.runtime.runs.last().unwrap().kind, RunKind::BotDecision);
}

fn watching(state: &mut State, chat: &str, id: &str) {
    state.watches.push(crate::watches::Watch {
        id: id.into(),
        name: "game".into(),
        chat: chat.into(),
        service: "svc".into(),
        generation: 1,
        permanent: true,
        command: "node bot.js".into(),
        stopped: false,
        wake_mode: Default::default(),
        wake_policy: Default::default(),
        notification_channel: false,
        notifications: None,
        suppressed_notifications: 0,
        salience: None,
        created_by: None,
        seen: 0,
        lines: 0,
        line_seq: 0,
        wake_seq: None,
        gap: None,
        exits: Vec::new(),
        last_exit: None,
        recent: Vec::new(),
    });
}
fn subscribed(state: &State, chat: &str) -> Vec<String> {
    state
        .bots
        .supervisor
        .definitions()
        .filter(|d| d.chat.0 == chat)
        .flat_map(|d| {
            d.sources.iter().filter_map(|s| match s {
                Source::Topic(t) if t.kind == "watch" => Some(t.name.clone()),
                _ => None,
            })
        })
        .collect()
}

#[test]
fn watch_read_receipts_retire_only_published_evidence_and_survive_restart() {
    use crate::watches::delivery::{prepare, record};
    use control_context::{
        turn_mailbox::{Disposition, Handoff, Mailbox},
        working_state::Payload,
    };
    for notifications in [false, true] {
        let (mut state, chat) = fixture();
        watching(&mut state, &chat, "w-result");
        state.watches[0].notification_channel = notifications;
        command_at(&mut state, &chat, "on", Now(0)).unwrap();
        state.runtime.runs[0].status = RunStatus::Running;
        let id = state.runtime.runs[0].id().as_str().to_owned();
        state.runtime.runs[0].attempts.push(crate::usage::Attempt {
            workspace_id: Some("attempt".into()),
            turn_mailbox: Some(Box::new(Mailbox::default())).into(),
            ..Default::default()
        });
        let cx = AttemptRef {
            run: &id,
            generation: "attempt",
            nonce: "read",
        };
        // The worker reads output before the bot adapter offers its wake.
        let observe = |state: &mut State, seq| {
            if notifications {
                state.watches[0].observe(&crate::watch_frame::Frame {
                    seq,
                    event: crate::watch_frame::Event::Notification(b"task result".to_vec()),
                });
            } else {
                state.watches[0].observe_for_test(seq, None);
            }
        };
        observe(&mut state, 1);
        let page = prepare(&state, &cx, "w-result", None).unwrap();
        let before = serde_json::to_value(&state).unwrap();
        assert!(
            record(&mut state, &cx, "w-result", &page, 1, false, |_| Err(io::Error::other(
                "disk full"
            )))
            .is_err()
        );
        assert_eq!(serde_json::to_value(&state).unwrap(), before);
        let receipt = record(&mut state, &cx, "w-result", &page, 1, false, |_| Ok(()))
            .unwrap()
            .unwrap();
        let replay = prepare(&state, &cx, "w-result", None).unwrap();
        assert_eq!((replay.after, replay.maximum), (0, Some(1)));
        assert!(
            crate::watches::delivery::prepare_view(&state, &cx, "w-result", None, false).is_err(),
            "a request identity cannot change its event/log view"
        );
        assert_eq!(
            record(&mut state, &cx, "w-result", &replay, 1, false, |_| panic!(
                "replay must not save"
            ))
            .unwrap(),
            Some(receipt.clone())
        );
        assert!(prepare(&state, &cx, "w-result", Some(99)).is_err());
        {
            let mut skipped: State = serde_json::from_value(serde_json::to_value(&state).unwrap()).unwrap();
            let other = AttemptRef { nonce: "skip", ..cx };
            let page = prepare(&skipped, &other, "w-result", Some(2)).unwrap();
            assert!(page.gap);
            let receipt = record(&mut skipped, &other, "w-result", &page, 4, false, |_| Ok(()))
                .unwrap()
                .unwrap();
            let replay = prepare(&skipped, &other, "w-result", Some(2)).unwrap();
            assert!(replay.gap);
            assert_eq!(
                record(&mut skipped, &other, "w-result", &replay, 4, false, |_| panic!(
                    "replay must not save"
                ))
                .unwrap(),
                Some(receipt.clone())
            );
            let mailbox = skipped.runtime.runs[0].attempts[0].turn_mailbox.as_mut().unwrap();
            assert!(
                mailbox
                    .stage(
                        "gap".into(),
                        Handoff {
                            base_revision: 0,
                            payload: Payload {
                                subgoal: "Missing evidence".into(),
                                ..Default::default()
                            },
                            processed: vec![receipt],
                            resynchronised: vec![],
                            disposition: Disposition::Done,
                            progress: None
                        },
                        0
                    )
                    .is_err()
            );
            skipped.watches[0].chat = "foreign".into();
            let page = prepare(&skipped, &other, "w-result", None).unwrap();
            assert_eq!(
                record(&mut skipped, &other, "w-result", &page, 5, false, |_| panic!(
                    "foreign observation must not save"
                ))
                .unwrap(),
                None
            );
            skipped.runtime.runs[0].status = RunStatus::Cancelled;
            assert!(record(&mut skipped, &other, "w-result", &page, 5, false, |_| Ok(())).is_err());
        }
        for n in 0..300 {
            let nonce = format!("empty-{n}");
            let other = AttemptRef { nonce: &nonce, ..cx };
            let page = prepare(&state, &other, "w-result", None).unwrap();
            assert_eq!(page.after, 1);
            record(&mut state, &other, "w-result", &page, 1, false, |_| Ok(())).unwrap();
        }
        assert_eq!(
            state.runtime.runs[0].attempts[0]
                .turn_mailbox
                .as_ref()
                .unwrap()
                .deliveries
                .len(),
            2,
            "empty polls reuse a receipt"
        );
        // A read alone has not advanced committed processing.
        assert!(
            state.chats[0]
                .continuity
                .as_ref()
                .and_then(|m| m.working.as_ref())
                .is_none()
        );
        let mailbox = state.runtime.runs[0].attempts[0].turn_mailbox.as_mut().unwrap();
        mailbox
            .stage(
                "handoff".into(),
                Handoff {
                    base_revision: 0,
                    payload: Payload {
                        subgoal: "Wait for the next result".into(),
                        ..Default::default()
                    },
                    processed: vec![receipt],
                    resynchronised: vec![],
                    disposition: Disposition::Wait {
                        topics: vec!["watch:w-result".into()],
                        recheck_seconds: None,
                    },
                    progress: None,
                },
                0,
            )
            .unwrap();
        let working = mailbox
            .publication(None, &id, "attempt", "published", |_| true)
            .unwrap()
            .unwrap();
        state.runtime.runs[0].status = RunStatus::Completed;
        state.chats[0].workspace = Some("published".into());
        state.chats[0].continuity = Some(Box::new(crate::turn_context::Managed {
            working: Some(working),
            ..Default::default()
        }));
        let mut state: State = serde_json::from_value(serde_json::to_value(state).unwrap()).unwrap();
        reconcile_at(&mut state, 1000, |_| Ok(())).unwrap();
        assert!(
            bot_runs(&state).is_empty(),
            "already processed watch output must not launch another model turn"
        );
        // Newer output arriving after that read must still wake exactly once.
        observe(&mut state, 2);
        reconcile_at(&mut state, 2000, |_| Ok(())).unwrap();
        assert_eq!(bot_runs(&state).len(), 1);
        assert!(matches!(
            &bot_runs(&state)[0].bot_turn.as_ref().unwrap().reasons[..],
            [Reason::Info { through: 2, .. }]
        ));
        reconcile_at(&mut state, 2001, |_| Ok(())).unwrap();
        assert_eq!(bot_runs(&state).len(), 1);
    }
}

#[test]
fn deleted_watch_sources_retire_at_publication_without_redelivery() {
    use crate::watches::delivery::{live, prepare, record};
    use control_context::{
        turn_mailbox::{Disposition, Handoff, Mailbox, Range, WorkingState},
        working_state::Payload,
    };
    let (mut state, chat) = fixture();
    watching(&mut state, &chat, "w-live");
    command_at(&mut state, &chat, "on", Now(0)).unwrap();
    // A persistent bot that armed a watch per task: its committed state is
    // already at the source budget, almost entirely deleted watches.
    let mut processed = (0..126)
        .map(|n| Range::Watch {
            watch: format!("w-gone-{n}"),
            after: 0,
            through: 3,
        })
        .collect::<Vec<_>>();
    processed.push(Range::Watch {
        watch: "w-live".into(),
        after: 0,
        through: 1,
    });
    processed.push(Range::Conversation {
        chat: chat.clone(),
        after: 0,
        through: 1,
    });
    let previous = WorkingState {
        revision: 7,
        run: "earlier".into(),
        generation: "earlier".into(),
        checkpoint: "earlier".into(),
        payload: Payload {
            subgoal: "Sleep each night".into(),
            ..Default::default()
        },
        processed,
        disposition: Disposition::Continue,
    };
    state.chats[0].continuity = Some(Box::new(crate::turn_context::Managed {
        working: Some(previous.clone()),
        ..Default::default()
    }));
    state.watches[0].observe_for_test(1, None);
    state.watches[0].observe_for_test(2, None);
    state.runtime.runs[0].status = RunStatus::Running;
    let id = state.runtime.runs[0].id().as_str().to_owned();
    state.runtime.runs[0].attempts.push(crate::usage::Attempt {
        workspace_id: Some("attempt".into()),
        turn_mailbox: Some(Box::new(Mailbox::default())).into(),
        ..Default::default()
    });
    let cx = AttemptRef {
        run: &id,
        generation: "attempt",
        nonce: "read",
    };
    let page = prepare(&state, &cx, "w-live", None).unwrap();
    assert_eq!(page.after, 1, "the live watch resumes from its committed watermark");
    let receipt = record(&mut state, &cx, "w-live", &page, 2, false, |_| Ok(()))
        .unwrap()
        .unwrap();
    // A new task watch would push the source count past the budget.
    let mut mailbox = state.runtime.runs[0].attempts[0]
        .turn_mailbox
        .as_ref()
        .unwrap()
        .as_ref()
        .clone();
    mailbox.baseline.push(Range::Watch {
        watch: "w-new".into(),
        after: 0,
        through: 0,
    });
    mailbox
        .stage(
            "handoff".into(),
            Handoff {
                base_revision: 7,
                payload: Payload {
                    subgoal: "Sleep each night".into(),
                    ..Default::default()
                },
                processed: vec![receipt],
                resynchronised: vec![],
                disposition: Disposition::Continue,
                progress: None,
            },
            7,
        )
        .unwrap();
    assert!(
        mailbox
            .publication(Some(&previous), &id, "attempt", "cp", |_| true)
            .is_err(),
        "without retirement the stuck state stays over budget"
    );
    watching(&mut state, &chat, "w-new");
    let working = mailbox
        .publication(Some(&previous), &id, "attempt", "cp", live(&state.watches))
        .unwrap()
        .unwrap();
    assert_eq!(working.revision, 8);
    assert!(
        !working
            .processed
            .iter()
            .any(|r| matches!(r, Range::Watch { watch, .. } if watch.starts_with("w-gone")))
    );
    assert!(
        working
            .processed
            .iter()
            .any(|r| matches!(r, Range::Watch { watch, through: 2, .. } if watch == "w-live"))
    );
    assert!(
        working
            .processed
            .iter()
            .any(|r| matches!(r, Range::Watch { watch, .. } if watch == "w-new"))
    );
    assert!(
        working
            .processed
            .iter()
            .any(|r| matches!(r, Range::Conversation { through: 1, .. }))
    );
    assert_eq!(working.processed.len(), 3);
    // Commit, then read again from a later attempt: the live watch does not
    // redeliver processed events, and a retired watch can issue no receipt.
    state.chats[0].continuity.as_mut().unwrap().working = Some(working);
    state.runtime.runs[0].attempts.push(crate::usage::Attempt {
        workspace_id: Some("later".into()),
        turn_mailbox: Some(Box::new(Mailbox::default())).into(),
        ..Default::default()
    });
    let later = AttemptRef {
        run: &id,
        generation: "later",
        nonce: "read",
    };
    assert_eq!(prepare(&state, &later, "w-live", None).unwrap().after, 2);
    let gone = prepare(&state, &later, "w-gone-0", None).unwrap();
    assert_eq!(
        record(&mut state, &later, "w-gone-0", &gone, 3, false, |_| panic!(
            "no receipt"
        ))
        .unwrap(),
        None
    );
}

#[test]
fn explicit_notifications_release_waits_without_log_matching_or_extra_turns() {
    use crate::watch_frame::{Event as WatchEvent, Frame};
    let (mut state, chat) = fixture();
    state.chats[0].room = None;
    watching(&mut state, &chat, "w-result");
    state.watches[0].notification_channel = true;
    state.watches[0].wake_policy = crate::watches::WakePolicy::ExitOnly {};
    command_at(&mut state, &chat, "on", Now(0)).unwrap();
    state.bots.supervisor.step(
        Event::Wait {
            bot: bot(&chat),
            topics: vec![watch("w-result")],
            until: None,
        },
        Now(1),
    );
    for seq in 1..=500 {
        state.watches[0].observe(&Frame {
            seq,
            event: WatchEvent::Line(b"task complete, ERROR or unchanged status is still only a log".to_vec()),
        });
    }
    reconcile_at(&mut state, 86_400_000, |_| Ok(())).unwrap();
    assert!(bot_runs(&state).is_empty());
    state.watches[0].observe(&Frame {
        seq: 501,
        event: WatchEvent::Notification(br#"{"task":"task-54","status":"completed"}"#.to_vec()),
    });
    let before = serde_json::to_value(&state).unwrap();
    assert!(reconcile_at(&mut state, 86_400_001, |_| Err(io::Error::other("disk full"))).is_err());
    assert_eq!(serde_json::to_value(&state).unwrap(), before);
    let mut state: State = serde_json::from_value(before).unwrap();
    reconcile_at(&mut state, 86_400_002, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 1);
    let run = bot_runs(&state)[0];
    assert!(matches!(
        &run.bot_turn.as_ref().unwrap().reasons[..],
        [Reason::Info {
            through: 501,
            info: Message::Notifications(1),
            ..
        }]
    ));
    assert!(run.objective.contains("task-54") && !run.objective.contains("unchanged status"));
    assert!(!state.watches[0].observe(&Frame {
        seq: 501,
        event: WatchEvent::Notification(b"replay".to_vec())
    }));
    reconcile_at(&mut state, 86_400_003, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 1);
    assert!(
        !state.watches[0]
            .notifications
            .as_ref()
            .unwrap()
            .recent
            .contains(&"replay".into())
    );
}
#[test]
fn salience_filtered_notifications_wake_once_including_a_debounce_released_while_quiet() {
    use crate::watch_frame::{Event as WatchEvent, Frame};
    let (mut state, chat) = fixture();
    state.chats[0].room = None;
    watching(&mut state, &chat, "w-scrape");
    state.watches[0].notification_channel = true;
    state.watches[0].wake_policy = crate::watches::WakePolicy::ExitOnly {};
    let filter = serde_json::from_value(
        serde_json::json!({"rules":[[{"kind":"change","field":"/hash"},{"kind":"debounce","seconds":30}]]}),
    )
    .unwrap();
    state.watches[0].salience = Some(Box::new(crate::watches::Salience::new(filter)));
    command_at(&mut state, &chat, "on", Now(0)).unwrap();
    for seq in 1..=200 {
        let hash = if seq < 150 { "a" } else { "b" };
        state.watches[0].observe_at(
            &Frame {
                seq,
                event: WatchEvent::Notification(format!(r#"{{"hash":"{hash}"}}"#).into_bytes()),
            },
            seq * 100,
        );
    }
    reconcile_at(&mut state, 20_000, |_| Ok(())).unwrap();
    assert!(bot_runs(&state).is_empty(), "held during the quiet period");
    // The routine has gone quiet; a later supervisor pass releases the hold.
    reconcile_at(&mut state, 50_000, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 1);
    assert!(matches!(
        &bot_runs(&state)[0].bot_turn.as_ref().unwrap().reasons[..],
        [Reason::Info {
            through: 200,
            info: Message::Notifications(1),
            ..
        }]
    ));
    assert!(bot_runs(&state)[0].objective.contains(r#"{"hash":"b"}"#));
    let summary = state.watches[0].summary();
    assert_eq!(
        (
            summary["salience"]["woke"].as_u64(),
            summary["salience"]["retained"].as_u64()
        ),
        (Some(1), Some(200))
    );
}
#[test]
fn selected_watch_wakes_keep_exact_cursors_across_save_failure_and_restart() {
    use crate::watch_frame::{Event as WatchEvent, Frame};
    let (mut state, chat) = fixture();
    state.chats[0].room = None;
    watching(&mut state, &chat, "w-select");
    state.watches[0].wake_policy = crate::watches::WakePolicy::Prefixes {
        prefixes: vec!["event:".into()],
    };
    command_at(&mut state, &chat, "on", Now(0)).unwrap();
    for seq in 1..=100 {
        state.watches[0].observe(&Frame {
            seq,
            event: WatchEvent::Line(b"status: unchanged".to_vec()),
        });
        reconcile_at(&mut state, seq, |_| Ok(())).unwrap();
    }
    assert!(bot_runs(&state).is_empty(), "telemetry alone admits no model turns");
    state.watches[0].observe(&Frame {
        seq: 101,
        event: WatchEvent::Line(b"event: completed".to_vec()),
    });
    state.watches[0].observe(&Frame {
        seq: 102,
        event: WatchEvent::Line(b"status: unchanged".to_vec()),
    });
    let before = serde_json::to_value(&state).unwrap();
    assert!(reconcile_at(&mut state, 103, |_| Err(io::Error::other("disk full"))).is_err());
    assert_eq!(serde_json::to_value(&state).unwrap(), before);
    let mut state: State = serde_json::from_value(before).unwrap();
    reconcile_at(&mut state, 104, |_| Ok(())).unwrap();
    let runs = bot_runs(&state);
    assert_eq!(runs.len(), 1);
    assert!(matches!(
        &runs[0].bot_turn.as_ref().unwrap().reasons[..],
        [Reason::Info {
            through: 101,
            info: Message::Lines(1),
            ..
        }]
    ));
    assert!(!runs[0].objective.contains("status: unchanged"));
    state.runtime.runs.last_mut().unwrap().status = RunStatus::Completed;
    state.watches[0].observe_for_test(103, Some(1));
    reconcile_at(&mut state, 40_000, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 2, "the owner's own process exit still wakes it");
    assert!(bot_runs(&state)[1].objective.contains("exited with code 1"));
    reconcile_at(&mut state, 40_001, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 2, "no duplicate successor");
}

#[test]
fn exit_only_watches_still_deliver_source_gaps_and_human_steering() {
    use crate::watch_frame::{Event as WatchEvent, Frame};
    let (mut state, chat) = fixture();
    watching(&mut state, &chat, "w-gap");
    state.watches[0].wake_policy = crate::watches::WakePolicy::ExitOnly {};
    command_at(&mut state, &chat, "on", Now(0)).unwrap();
    state.watches[0].observe(&Frame {
        seq: 4,
        event: WatchEvent::Line(b"status: unchanged".to_vec()),
    });
    reconcile_at(&mut state, 1, |_| Ok(())).unwrap();
    assert!(
        bot_runs(&state)[0]
            .objective
            .contains("missing source events after 0 through 3")
    );
    state.runtime.runs.last_mut().unwrap().status = RunStatus::Completed;
    post(&mut state, None, "Change direction");
    reconcile_at(&mut state, 40_000, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 2, "watch policy cannot hide human room input");
}

#[test]
fn a_bot_follows_its_chats_watches_and_wakes_on_lines_and_exits() {
    let (mut state, chat) = fixture();
    state.chats[0].room = None;
    watching(&mut state, &chat, "w-game");
    command_at(&mut state, &chat, "on", Now(0)).unwrap();
    assert_eq!(
        subscribed(&state, &chat),
        ["w-game"],
        "a chat with only a watch can run as a bot"
    );
    reconcile_at(&mut state, 1, |_| Ok(())).unwrap();
    assert!(bot_runs(&state).is_empty(), "no output yet");
    let w = state.watches.iter_mut().find(|w| w.id == "w-game").unwrap();
    (w.lines, w.line_seq) = (3, 3);
    w.exits.push(crate::watches::Exit {
        seq: 4,
        code: Some(1),
        signal: None,
        restarts: 0,
        gave_up: false,
    });
    reconcile_at(&mut state, 2, |_| Ok(())).unwrap();
    let runs = bot_runs(&state);
    assert_eq!(runs.len(), 1);
    assert!(
        runs[0].objective.contains("3 new lines from watch game (w-game)")
            && !runs[0].objective.contains("control_watch_events"),
        "{}",
        runs[0].objective
    );
    assert!(!pending_watch_events(&state), "offered events are cleared");
    let first = state
        .runtime
        .runs
        .iter()
        .position(|run| run.bot_turn.is_some())
        .unwrap();
    state.runtime.runs[first].status = RunStatus::Completed;
    reconcile_at(&mut state, 40_000, |_| Ok(())).unwrap();
    assert!(
        bot_runs(&state)[1]
            .objective
            .contains("watch game (w-game) exited with code 1 (1 time(s))"),
        "the exit waits for the next turn"
    );

    watching(&mut state, &chat, "w-logs");
    reconcile_at(&mut state, 40_001, |_| Ok(())).unwrap();
    assert_eq!(
        subscribed(&state, &chat),
        ["w-game", "w-logs"],
        "new watches subscribe the running bot"
    );
    state.watches.iter_mut().find(|w| w.id == "w-logs").unwrap().stopped = true;
    reconcile_at(&mut state, 40_002, |_| Ok(())).unwrap();
    assert_eq!(subscribed(&state, &chat), ["w-game"], "stopped watches unsubscribe it");
}

#[test]
fn the_bots_page_lists_sleeping_bots() {
    let (mut state, chat) = fixture();
    assert!(overview(&state, "").contains("No bots"));
    command_at(&mut state, &chat, "on every 10", Now(0)).unwrap();
    let page = overview(&state, "");
    assert!(
        page.contains("sleeping") && page.contains(&format!("/dm/{chat}")),
        "{page}"
    );
}

#[test]
fn an_armed_wake_fires_once_on_watch_output_then_ends() {
    let (mut state, chat) = fixture();
    state.chats[0].room = None;
    assert!(arm_at(&mut state, &chat, Now(0)).is_err(), "a wake needs a watch");
    watching(&mut state, &chat, "w-server");
    state.watches[0].lines = 4;
    assert_eq!(arm_at(&mut state, &chat, Now(0)), Ok(true));
    assert_eq!(arm_at(&mut state, &chat, Now(0)), Ok(false), "already armed");
    assert!(status(&state, &chat).unwrap().starts_with("Wake once"));
    reconcile_at(&mut state, 1, |_| Ok(())).unwrap();
    assert!(
        bot_runs(&state).is_empty(),
        "output from before the arm does not spend the wake"
    );
    let w = state.watches.iter_mut().find(|w| w.id == "w-server").unwrap();
    (w.lines, w.line_seq) = (1, 1);
    reconcile_at(&mut state, 2, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 1);
    let w = state.watches.iter_mut().find(|w| w.id == "w-server").unwrap();
    (w.lines, w.line_seq) = (5, 6);
    let turn = state
        .runtime
        .runs
        .iter()
        .position(|run| run.bot_turn.is_some())
        .unwrap();
    state.runtime.runs[turn].status = RunStatus::Completed;
    reconcile_at(&mut state, 3, |_| Ok(())).unwrap();
    assert!(!defined(&state, &chat), "the wake ends with its turn");
    reconcile_at(&mut state, 4, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 1, "later output does not wake an unarmed chat");
    command_at(&mut state, &chat, "on", Now(5)).unwrap();
    assert_eq!(
        arm_at(&mut state, &chat, Now(5)),
        Ok(false),
        "a bot already wakes on output"
    );
}

#[test]
fn watch_output_without_a_bot_is_dropped_rather_than_replayed_later() {
    let (mut state, chat) = fixture();
    watching(&mut state, &chat, "w-game");
    let w = state.watches.iter_mut().find(|w| w.id == "w-game").unwrap();
    (w.lines, w.line_seq) = (500, 500);
    reconcile_at(&mut state, 1, |_| Ok(())).unwrap();
    assert!(!pending_watch_events(&state));
    command_at(&mut state, &chat, "on", Now(2)).unwrap();
    reconcile_at(&mut state, 3, |_| Ok(())).unwrap();
    assert!(
        bot_runs(&state).is_empty(),
        "a new bot is not woken by output from before it existed"
    );
}

#[test]
fn a_finished_watch_still_delivers_its_last_output_and_exit() {
    let (mut state, chat) = fixture();
    watching(&mut state, &chat, "w-once");
    state.watches[0].permanent = false;
    command_at(&mut state, &chat, "on", Now(0)).unwrap();
    assert_eq!(subscribed(&state, &chat), ["w-once"]);
    let w = &mut state.watches[0];
    w.observe_for_test(1, None);
    w.observe_for_test(2, Some(0));
    assert!(!state.watches[0].active(), "a transient watch ends with its exit");
    reconcile_at(&mut state, 1, |_| Ok(())).unwrap();
    assert!(
        bot_runs(&state)[0].objective.contains("1 new lines from watch game"),
        "the room-and-watch bot hears the final line"
    );
    assert!(
        subscribed(&state, &chat).is_empty(),
        "and is unsubscribed once it is offered"
    );
    let first = state
        .runtime
        .runs
        .iter()
        .position(|run| run.bot_turn.is_some())
        .unwrap();
    state.runtime.runs[first].status = RunStatus::Completed;
    reconcile_at(&mut state, 40_000, |_| Ok(())).unwrap();
    assert!(
        bot_runs(&state)[1].objective.contains("exited with code 0"),
        "the exit was kept for the next turn"
    );
}

#[test]
fn paused_queued_bot_is_not_reported_working_but_an_active_turn_remains_visible() {
    let (mut state, chat) = fixture();
    command_at(&mut state, &chat, "on", Now(0)).unwrap();
    peer_message_at(&mut state, &chat, 1, Now(1));
    reconcile_at(&mut state, 2, |_| Ok(())).unwrap();
    let index = state
        .runtime
        .runs
        .iter()
        .position(|run| run.bot_turn.is_some())
        .unwrap();
    assert!(status(&state, &chat).unwrap().contains(" · queued · "));
    command_at(&mut state, &chat, "pause", Now(3)).unwrap();
    let mut restored: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    assert!(status(&restored, &chat).unwrap().contains(" · paused · "));
    assert!(!status(&restored, &chat).unwrap().contains("working"));
    let turn = restored.runtime.runs[index].bot_turn.as_ref().unwrap().turn;
    assert!(!restored.bots.supervisor.may_start(&bot(&chat), &TurnId(turn)));
    restored.runtime.runs[index].status = RunStatus::Running;
    assert!(
        status(&restored, &chat)
            .unwrap()
            .contains("paused · current turn running")
    );
    restored.runtime.runs[index].status = RunStatus::Cancelling;
    assert!(
        status(&restored, &chat)
            .unwrap()
            .contains("paused · current turn stopping")
    );
    restored.runtime.runs[index].status = RunStatus::Queued;
    command_at(&mut restored, &chat, "resume", Now(4)).unwrap();
    assert!(status(&restored, &chat).unwrap().contains(" · queued · "));
    assert!(restored.bots.supervisor.may_start(&bot(&chat), &TurnId(turn)));
}
fn waiting_on(state: &mut State, topics: Vec<String>) {
    use control_context::{
        turn_mailbox::{Disposition, WorkingState},
        working_state::Payload,
    };
    let id = state.runtime.runs[0].id().as_str().to_owned();
    state.chats[0].workspace = Some("published".into());
    state.chats[0].continuity = Some(Box::new(crate::turn_context::Managed {
        working: Some(WorkingState {
            revision: 1,
            run: id,
            generation: "attempt".into(),
            checkpoint: "published".into(),
            payload: Payload {
                subgoal: "Build once the wood claim is done".into(),
                ..Default::default()
            },
            processed: vec![],
            disposition: Disposition::Wait {
                topics,
                recheck_seconds: None,
            },
        }),
        ..Default::default()
    }));
}

#[test]
fn scheduled_bot_recovers_one_initial_turn_and_honours_its_interval_after_a_wait() {
    let mut state = State::default();
    let args = json!({
        "key":"weekly-check",
        "title":"Price check",
        "objective":"Record today's GPU quote",
        "context":"Use the tracking document",
        "every_minutes":1,
        "genes":["research"]
    });
    let (created, effects) = scheduled::create_with_offset(&mut state, &args, Tx::at(1_000_000_000), 0).unwrap();
    effects.forgo();
    let id = created["id"].as_str().unwrap();
    assert!(state.runtime.runs.is_empty());
    assert_eq!(state.bots.requests.len(), 1);

    let mut restored: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    let (retried, effects) = scheduled::create_with_offset(&mut restored, &args, Tx::at(2_000_000_000), 0).unwrap();
    assert_eq!(effects, Effects::none());
    effects.forgo();
    assert_eq!(retried, created);
    assert_eq!(restored.chats.len(), 1);
    assert_eq!(restored.bots.requests.len(), 1);
    assert!(reconcile_at(&mut restored, 2_000, |_| Err(io::Error::other("disk unavailable"))).is_err());
    assert!(restored.runtime.runs.is_empty());
    assert_eq!(restored.bots.requests.len(), 1);
    reconcile_at(&mut restored, 2_001, |_| Ok(())).unwrap();
    assert_eq!(restored.runtime.runs.len(), 1);
    let first = &mut restored.runtime.runs[0];
    assert_eq!(first.actor, identity::Actor::LocalOperator);
    assert_eq!(first.action, identity::Action::Task);
    assert!(first.objective.contains("Record today's GPU quote"));
    assert!(first.objective.contains("Use the tracking document"));
    assert_eq!(first.lenses.as_deref(), Some(&["research".to_owned()][..]));
    assert_eq!(first.bot_turn.as_ref().unwrap().bot, id);
    first.status = RunStatus::Completed;
    waiting_on(&mut restored, Vec::new());
    reconcile_at(&mut restored, 3_000, |_| Ok(())).unwrap();
    reconcile_at(&mut restored, 60_999, |_| Ok(())).unwrap();
    assert_eq!(restored.runtime.runs.len(), 1);

    let mut resumed: State = serde_json::from_slice(&serde_json::to_vec(&restored).unwrap()).unwrap();
    reconcile_at(&mut resumed, 61_000, |_| Ok(())).unwrap();
    assert_eq!(resumed.runtime.runs.len(), 2);
    let repeat = &resumed.runtime.runs[1];
    assert_eq!(repeat.kind, RunKind::BotWake);
    assert_eq!(repeat.chat_id.as_deref(), Some(id));
    assert!(repeat.objective.contains("Use the tracking document"));
    assert!(repeat.objective.contains("1970-01-01 00:01:01.000 UTC (occ 1:61000)"));
    assert!(!repeat.objective.contains("continue the original goal"));
    reconcile_at(&mut resumed, 63_000, |_| Ok(())).unwrap();
    assert_eq!(resumed.runtime.runs.len(), 2);
}
fn claim_fixture() -> (State, String, String) {
    let (mut state, chat) = fixture();
    let peer = crate::chat::create(&mut state);
    for member in &mut state.chats {
        member.room = Some(format!("general/{chat}"));
    }
    (state, chat, peer)
}
fn claim_wood(state: &mut State, owner: &str, args: serde_json::Value) -> u64 {
    let room = crate::rooms::resolve(state, owner, "general").unwrap();
    let (value, resolved) = crate::rooms::claims::call(state, owner, &room, &args).unwrap();
    if let Some(resolved) = resolved {
        claim_resolved_at(state, &resolved, Now(5_000));
    }
    value["claim"]["revision"].as_u64().unwrap()
}
#[test]
fn claim_waits_ignore_progress_and_chatter_and_wake_on_resolution() {
    let (mut state, chat, peer) = claim_fixture();
    crate::chat::send(&mut state, &peer, "Gather wood", "test").unwrap();
    command_at(&mut state, &chat, "on", Now(0)).unwrap();
    let revision = claim_wood(&mut state, &peer, json!({"key":"wood","action":"acquire"}));
    let topic = crate::rooms::claims::wait_topic(&state, &chat, "general/wood").unwrap();
    assert_eq!(topic, format!("claim:general/{chat}/wood#{revision}"));
    waiting_on(&mut state, vec![topic]);
    reconcile_at(&mut state, 1_000, |_| Ok(())).unwrap();
    assert!(
        wait_topics(&state, &chat).contains(&format!("conversation:{chat}")),
        "a persistent bot can select its own conversation for direct messages"
    );

    post(&mut state, Some(&peer), "Still chopping");
    offer_at(&mut state, &chat, 1, Now(2_000), Message::Retained);
    let revision = claim_wood(
        &mut state,
        &peer,
        json!({"key":"wood","action":"update","note":"12 logs","revision":revision}),
    );
    reconcile_at(&mut state, 3_000, |_| Ok(())).unwrap();
    assert!(
        bot_runs(&state).is_empty(),
        "posts, unselected messages and progress updates stay pending"
    );

    claim_wood(
        &mut state,
        &peer,
        json!({"key":"wood","action":"update","status":"done","revision":revision}),
    );
    reconcile_at(&mut state, 6_000, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 1, "the resolution releases the wait");
    let turn = bot_runs(&state)[0].bot_turn.as_ref().unwrap();
    assert!(turn.reasons.iter().any(|reason| matches!(
        reason,
        Reason::Info {
            info: Message::Resolved(crate::rooms::claims::Outcome::Done),
            ..
        }
    )));
    assert!(turn.reasons.len() >= 2, "retained chatter arrives with the release");
}
#[test]
fn urgent_peer_message_releases_a_claim_wait() {
    let (mut state, chat, peer) = claim_fixture();
    crate::chat::send(&mut state, &peer, "Gather wood", "test").unwrap();
    command_at(&mut state, &chat, "on", Now(0)).unwrap();
    let revision = claim_wood(&mut state, &peer, json!({"key":"wood","action":"acquire"}));
    let topic = crate::rooms::claims::wait_topic(&state, &chat, "general/wood").unwrap();
    assert_eq!(topic, format!("claim:general/{chat}/wood#{revision}"));
    waiting_on(&mut state, vec![topic]);
    reconcile_at(&mut state, 1_000, |_| Ok(())).unwrap();

    // Non-urgent chatter stays retained.
    offer_at(&mut state, &chat, 1, Now(2_000), Message::Retained);
    reconcile_at(&mut state, 3_000, |_| Ok(())).unwrap();
    assert!(bot_runs(&state).is_empty(), "non-urgent message stays retained");

    // Urgent peer coordination breaks through the claim wait cleanly.
    peer_message_at(&mut state, &chat, 2, Now(4_000));
    reconcile_at(&mut state, 5_000, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 1, "urgent peer message releases claim wait");
    let turn = bot_runs(&state)[0].bot_turn.as_ref().unwrap();
    assert!(turn.reasons.iter().any(|reason| matches!(
        reason,
        Reason::Info {
            info: Message::Peer,
            ..
        }
    )));
}
#[test]
fn a_resolution_before_the_wait_is_admitted_still_wakes() {
    let (mut state, chat, peer) = claim_fixture();
    command_at(&mut state, &chat, "on", Now(0)).unwrap();
    let revision = claim_wood(&mut state, &peer, json!({"key":"wood","action":"acquire"}));
    let topic = crate::rooms::claims::wait_topic(&state, &chat, "general/wood").unwrap();
    // Done between the handoff's validation and its publication.
    claim_wood(
        &mut state,
        &peer,
        json!({"key":"wood","action":"update","status":"done","revision":revision}),
    );
    waiting_on(&mut state, vec![topic]);
    reconcile_at(&mut state, 6_000, |_| Ok(())).unwrap();
    reconcile_at(&mut state, 7_000, |_| Ok(())).unwrap();
    assert_eq!(
        bot_runs(&state).len(),
        1,
        "admission checks the incarnation's outcome, so no wake is lost"
    );
}
#[test]
fn an_abandoned_producer_wakes_its_dependents_instead_of_leaving_them_asleep() {
    let (mut state, chat, peer) = claim_fixture();
    command_at(&mut state, &chat, "on", Now(0)).unwrap();
    crate::chat::send(&mut state, &peer, "Gather wood", "test").unwrap();
    claim_wood(&mut state, &peer, json!({"key":"wood","action":"acquire"}));
    let topic = crate::rooms::claims::wait_topic(&state, &chat, "general/wood").unwrap();
    waiting_on(&mut state, vec![topic]);
    reconcile_at(&mut state, 1_000, |_| Ok(())).unwrap();
    assert!(bot_runs(&state).is_empty());
    let peer_run = state
        .runtime
        .runs
        .iter()
        .position(|run| run.chat_id.as_deref() == Some(peer.as_str()))
        .unwrap();
    state.runtime.runs[peer_run].status = RunStatus::Cancelled;
    reconcile_at(&mut state, 2_000, |_| Ok(())).unwrap();
    reconcile_at(&mut state, 3_000, |_| Ok(())).unwrap();
    assert_eq!(
        bot_runs(&state).len(),
        1,
        "a cancelled owner resolves the claim as abandoned"
    );
    let turn = bot_runs(&state)[0].bot_turn.as_ref().unwrap();
    assert!(turn.reasons.iter().any(|reason| matches!(
        reason,
        Reason::Info {
            info: Message::Resolved(crate::rooms::claims::Outcome::Abandoned),
            ..
        }
    )));
}
#[test]
fn stopping_a_producer_bot_wakes_its_dependents_but_an_idle_one_does_not() {
    let (mut state, chat, peer) = claim_fixture();
    crate::chat::send(&mut state, &peer, "Gather wood", "test").unwrap();
    state
        .runtime
        .runs
        .iter_mut()
        .for_each(|run| run.status = RunStatus::Completed);
    command_at(&mut state, &chat, "on", Now(0)).unwrap();
    command_at(&mut state, &peer, "on", Now(0)).unwrap();
    claim_wood(&mut state, &peer, json!({"key":"wood","action":"acquire"}));
    let topic = crate::rooms::claims::wait_topic(&state, &chat, "general/wood").unwrap();
    waiting_on(&mut state, vec![topic]);
    reconcile_at(&mut state, 1_000, |_| Ok(())).unwrap();
    assert!(
        bot_runs(&state)
            .iter()
            .all(|run| run.chat_id.as_deref() != Some(chat.as_str())),
        "a healthy producer bot keeps its dependents asleep"
    );
    stop_all(&mut state, std::slice::from_ref(&peer));
    reconcile_at(&mut state, 40_000, |_| Ok(())).unwrap();
    let woken = bot_runs(&state)
        .into_iter()
        .filter(|run| run.chat_id.as_deref() == Some(chat.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(woken.len(), 1, "stopping the producer resolves its claim as abandoned");
    assert!(
        woken[0]
            .bot_turn
            .as_ref()
            .unwrap()
            .reasons
            .iter()
            .any(|reason| matches!(
                reason,
                Reason::Info {
                    info: Message::Resolved(crate::rooms::claims::Outcome::Abandoned),
                    ..
                }
            ))
    );
}
#[test]
fn node_wide_requests_route_a_descendant_bot_request_to_its_top_level_chat() {
    let (mut state, parent, child) = requester();
    let value = ask(&mut state, "node-wide", &child, Some(5)).unwrap();
    let id = value["request_id"].as_str().unwrap().to_owned();
    let view = crate::chat::pending_requests(&state);
    let groups = view.as_array().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["chat_id"], parent.as_str());
    let pending = control_client::operator::pending(&groups[0]);
    assert_eq!(
        (pending[0].kind, pending[0].id),
        (control_client::operator::Kind::Bot, id.as_str())
    );
    let control_client::operator::Command::Send(command) =
        control_client::operator::reply(&pending[0], "allow").unwrap()
    else {
        panic!()
    };
    crate::chat::send(&mut state, &parent, &command, "discord:1").unwrap();
    assert!(defined(&state, &child));
    // The same reply again finds nothing pending and changes nothing.
    assert!(crate::chat::send(&mut state, &parent, &command, "discord:2").is_err());
    assert!(crate::chat::pending_requests(&state).as_array().unwrap().is_empty());
}

#[path = "tests/advisor.rs"]
mod advisor;
#[path = "tests/antibody.rs"]
mod antibody;
#[path = "tests/auto_approval.rs"]
mod auto_approval;
#[path = "tests/handoff_cost.rs"]
mod handoff_cost;
#[path = "tests/reconcile_profile.rs"]
mod reconcile_profile;
#[path = "tests/recovery.rs"]
mod recovery;
#[path = "tests/timeout.rs"]
mod timeout;
#[test]
fn approval_state_reads_every_saved_decision_and_acknowledgement() {
    let approval = |decision: Decision, acknowledged: bool| Approval {
        id: "bot".into(),
        chat: "chat".into(),
        requester: "lead".into(),
        origin: "origin".into(),
        every_minutes: None,
        room: false,
        decision,
        acknowledged,
    };
    let cases = [
        (Decision::Pending, false, ApprovalState::Pending),
        // Impossible: only a decided approval is acknowledged. Read as pending,
        // as every reader checked the decision first.
        (Decision::Pending, true, ApprovalState::Pending),
        (Decision::Approved, false, ApprovalState::Decided),
        (Decision::Approved, true, ApprovalState::Acknowledged),
        (Decision::Denied, false, ApprovalState::Decided),
        (Decision::Denied, true, ApprovalState::Acknowledged),
    ];
    for (decision, acknowledged, state) in cases {
        assert_eq!(
            approval(decision, acknowledged).state(),
            state,
            "{decision:?} {acknowledged}"
        );
    }
    // A pending approval cannot be acknowledged; a decided one can.
    let mut pending = approval(Decision::Pending, false);
    pending.acknowledge();
    assert_eq!(pending.state(), ApprovalState::Pending);
    assert!(!pending.acknowledged);
    for decision in [Decision::Approved, Decision::Denied] {
        let mut decided = approval(decision, false);
        decided.acknowledge();
        assert_eq!(decided.state(), ApprovalState::Acknowledged);
    }
}

/// A bot whose published handoff ended with `disposition`, its chat holding
/// an active goal the declared observation does not meet.
fn goal_turn_end(disposition: control_context::turn_mailbox::Disposition, tool_calls: u32) -> (State, String) {
    use control_context::{turn_mailbox::WorkingState, working_state::Payload};
    let (mut state, chat) = fixture();
    command(&mut state, &chat, "on").unwrap();
    crate::observe::seed(&mut state.observations, &chat, Some("{\"stone_placed\":7}"));
    crate::chat::send(&mut state, &chat, "/goal stone_placed >= 300", "test").unwrap();
    state.runtime.runs[0].attempts.push(crate::usage::Attempt {
        tool_calls: crate::goal::ToolCalls(tool_calls),
        ..Default::default()
    });
    let id = state.runtime.runs[0].id().as_str().to_owned();
    state.chats[0].workspace = Some("published".into());
    state.chats[0].continuity = Some(Box::new(crate::turn_context::Managed {
        working: Some(WorkingState {
            revision: 1,
            run: id,
            generation: "attempt".into(),
            checkpoint: "published".into(),
            payload: Payload {
                subgoal: "Place stone".into(),
                ..Default::default()
            },
            processed: vec![],
            disposition,
        }),
        ..Default::default()
    }));
    (state, chat)
}
#[test]
fn an_unmet_goal_continues_a_waiting_bot_once_per_turn_end() {
    use control_context::turn_mailbox::Disposition;
    for disposition in [
        Disposition::Wait {
            topics: vec![],
            recheck_seconds: Some(600),
        },
        Disposition::Done,
        Disposition::Continue,
    ] {
        let (mut state, chat) = goal_turn_end(disposition, 2);
        let before = serde_json::to_value(&state).unwrap();
        assert!(reconcile_at(&mut state, 1_000, |_| Err(io::Error::other("disk full"))).is_err());
        assert_eq!(
            serde_json::to_value(&state).unwrap(),
            before,
            "a failed save keeps the goal untouched"
        );
        reconcile_at(&mut state, 1_000, |_| Ok(())).unwrap();
        reconcile_at(&mut state, 2_000, |_| Ok(())).unwrap();
        let runs = bot_runs(&state);
        assert_eq!(runs.len(), 1, "one continuation for one turn end");
        assert!(
            runs[0].objective.contains("Goal not met: stone_placed >= 300"),
            "{}",
            runs[0].objective
        );
        assert!(runs[0].objective.contains("stone_placed = 7"));
        let goal = state
            .chats
            .iter()
            .find(|c| c.id == chat)
            .unwrap()
            .goal
            .as_deref()
            .unwrap();
        assert!(goal.summary().ends_with("1/24 continuations"), "{}", goal.summary());
    }
}
#[test]
fn an_unmet_goal_continues_from_a_project_checkpoint_without_a_preview() {
    let (mut state, chat) = goal_turn_end(control_context::turn_mailbox::Disposition::Done, 2);
    state.chats[0].workspace = None;
    state.chats[0].project = Some(crate::projects::Project {
        grant: Some("project".into()),
        head: Some("published".into()),
        ..Default::default()
    });
    let attempt = &mut state.runtime.runs[0].attempts[0];
    attempt.project = Some("project".into());
    attempt.project_checkpoint = Some("published".into());
    assert!(attempt.artifact.is_none());
    reconcile_at(&mut state, 1_000, |_| Ok(())).unwrap();
    let runs = bot_runs(&state);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].chat_id.as_deref(), Some(chat.as_str()));
    assert!(runs[0].objective.contains("Goal not met: stone_placed >= 300"));
}
#[test]
fn an_unmet_goal_continues_after_a_zero_edit_project_turn_on_seed() {
    let (mut state, chat) = goal_turn_end(control_context::turn_mailbox::Disposition::Done, 2);
    state.chats[0].workspace = None;
    state.chats[0].project = Some(crate::projects::Project {
        grant: Some("grant-seed".into()),
        head: None,
        ..Default::default()
    });
    state.chats[0]
        .continuity
        .as_mut()
        .unwrap()
        .working
        .as_mut()
        .unwrap()
        .checkpoint = "grant-seed".into();
    let attempt = &mut state.runtime.runs[0].attempts[0];
    attempt.project = Some("grant-seed".into());
    attempt.project_parent = None;
    attempt.project_checkpoint = None;
    assert!(attempt.artifact.is_none());
    assert_eq!(attempt.checkpoint_ref(), Some("grant-seed"));
    reconcile_at(&mut state, 1_000, |_| Ok(())).unwrap();
    let runs = bot_runs(&state);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].chat_id.as_deref(), Some(chat.as_str()));
    assert!(runs[0].objective.contains("Goal not met: stone_placed >= 300"));
}
#[test]
fn a_parked_goal_holds_a_bot_whose_handoff_asked_to_continue() {
    use control_context::turn_mailbox::Disposition;
    let (mut state, chat) = goal_turn_end(Disposition::Continue, 0);
    // Two turns without a tool call already passed under this goal.
    let index = state.chats.iter().position(|c| c.id == chat).unwrap();
    let run = state.runtime.runs[0].id().as_str().to_owned();
    for _ in 0..2 {
        assert_eq!(
            crate::goal::turn_ended(&mut state, &chat, &run),
            crate::goal::Steer::Continue
        );
    }
    reconcile_at(&mut state, 1_000, |_| Ok(())).unwrap();
    reconcile_at(&mut state, 2_000, |_| Ok(())).unwrap();
    assert!(bot_runs(&state).is_empty(), "the stall breaker parks the bot");
    assert!(state.chats[index].goal.as_deref().unwrap().summary().contains("parked"));
    let desk = crate::design::desk(&state).unwrap();
    assert_eq!(crate::design::pending(&state, desk).len(), 1);
}

#[test]
fn a_woken_bot_never_lands_on_an_api_key_through_the_default_but_keeps_an_operator_named_one() {
    let (mut state, chat) = fixture();
    // The operator made a key the codex default after this chat's turn.
    state.runtime.accounts = crate::accounts::Store::parse(
        br#"{"defaults":{"codex":"metered"},"accounts":[{"backend":"codex","name":"metered","kind":"api_key"}]}"#,
    )
    .unwrap();
    let wake = |state: &mut State| {
        let request = Request {
            bot: bot(&chat),
            chat: ChatId(chat.clone()),
            turn: TurnId(1),
            reasons: Vec::new(),
        };
        queue(state, &request, Tx::at(1_000_000_000))
    };
    let mut chosen = crate::providers::Model::captured(crate::backend::Backend::Codex, "gpt-6.1-sol".into());
    state.chats[0].model = Some(chosen.clone());
    let runs = state.runtime.runs.len();
    assert!(
        wake(&mut state).is_err(),
        "the default is decided by the wake, not the operator"
    );
    assert_eq!(state.runtime.runs.len(), runs);
    // Named by the operator with /model: the wake runs on it.
    chosen.account = crate::accounts::AccountChoice::Named(crate::accounts::AccountName::try_from("metered").unwrap());
    state.chats[0].model = Some(chosen);
    let _ = wake(&mut state).unwrap();
    assert_eq!(state.runtime.runs.last().unwrap().target.account.as_str(), "metered");
}

#[test]
fn control_bot_request_upgrades_ephemeral_wake_once_bot_and_preserves_watches() {
    let (mut state, chat) = fixture();
    // Seed a historical room post before the upgrade to verify StartAt edge behavior.
    state.collective.posts.push(
        crate::rooms::Post {
            room: "general".into(),
            text: "ancient message".into(),
            chat: None,
            run: None,
            key: String::new(),
            delivery: Default::default(),
        }
        .into(),
    );
    // Start a watch and arm the ephemeral one-shot Wake once bot (like control_watch_start).
    watching(&mut state, &chat, "w-upgrade");
    assert_eq!(arm_at(&mut state, &chat, Now(0)), Ok(true));
    assert!(defined(&state, &chat));
    assert!(!state.bots.persists(&chat));
    assert!(status(&state, &chat).unwrap().starts_with("Wake once"));

    // Make the chat's latest run active so it can call control_bot_request for itself.
    let run = &mut state.runtime.runs[0];
    run.status = RunStatus::Running;
    run.attempts.push(crate::usage::Attempt {
        workspace_id: Some("upgrade-attempt".into()),
        ..Default::default()
    });
    let run_id = run.id().as_str().to_owned();

    // (a) Submitting control_bot_request on a chat with a Wake once bot succeeds.
    let requested = handle(
        &mut state,
        &AttemptRef {
            run: &run_id,
            generation: "upgrade-attempt",
            nonce: "req-1",
        },
        BotCall::Request {
            chat_id: chat.clone(),
            every_minutes: None,
            room: true,
        },
        |_| Ok(()),
    )
    .unwrap();
    let request_id = requested["request_id"].as_str().unwrap().to_owned();
    assert_eq!(requested["decision"], "pending");

    // (b1) A second request while the first is pending returns already_pending cleanly without creating a duplicate.
    let dup = handle(
        &mut state,
        &AttemptRef {
            run: &run_id,
            generation: "upgrade-attempt",
            nonce: "req-2",
        },
        BotCall::Request {
            chat_id: chat.clone(),
            every_minutes: None,
            room: true,
        },
        |_| panic!("already_pending must not save"),
    )
    .unwrap();
    assert_eq!(dup["status"], "already_pending");
    assert_eq!(dup["request_id"], request_id);
    assert_eq!(dup["decision"], "pending");
    assert_eq!(pending_count(&state, &chat), 1);

    // Operator approves the upgrade: ephemeral bot becomes persistent without losing its watch.
    decide(&mut state, &request_id, true, Some(&chat), Now(10)).unwrap();
    assert!(state.bots.persists(&chat));
    assert!(status(&state, &chat).unwrap().starts_with("Bot ·"));
    let def = state.bots.supervisor.definitions().find(|d| d.chat.0 == chat).unwrap();
    assert_eq!(def.restart, Restart::Permanent);
    assert!(
        def.sources.contains(&Source::Topic(watch("w-upgrade"))),
        "active watch must remain subscribed after upgrade"
    );
    assert!(
        def.sources.contains(&Source::Topic(room("general"))),
        "room source is attached on upgrade"
    );

    // (b2) Once upgraded to a persistent bot, another control_bot_request returns already_running cleanly.
    let again = handle(
        &mut state,
        &AttemptRef {
            run: &run_id,
            generation: "upgrade-attempt",
            nonce: "req-3",
        },
        BotCall::Request {
            chat_id: chat.clone(),
            every_minutes: None,
            room: true,
        },
        |_| panic!("already_running must not save"),
    )
    .unwrap();
    assert_eq!(again["status"], "already_running");
    assert_eq!(again["bot_id"], chat);
    assert_eq!(again["request_id"], request_id);

    // Finish the requesting turn, then verify the upgraded bot does NOT replay the ancient room post,
    // and DOES wake repeatedly on new watch lines (proving it is truly persistent, not one-shot).
    state.runtime.runs[0].status = RunStatus::Completed;
    reconcile_at(&mut state, 20, |_| Ok(())).unwrap();
    assert!(
        bot_runs(&state).is_empty(),
        "historical room posts before upgrade must not wake the upgraded bot"
    );
    state.watches[0].observe_for_test(1, None);
    reconcile_at(&mut state, 30, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 1);
    state.runtime.runs.last_mut().unwrap().status = RunStatus::Completed;
    reconcile_at(&mut state, 40, |_| Ok(())).unwrap();
    assert!(
        state.bots.persists(&chat),
        "upgraded bot persists after its first watch turn completes"
    );
    state.watches[0].observe_for_test(2, None);
    reconcile_at(&mut state, 40 + COOLDOWN_MS + 1, |_| Ok(())).unwrap();
    assert_eq!(
        bot_runs(&state).len(),
        2,
        "upgraded bot keeps waking on later watch events"
    );
}

#[test]
fn watch_wake_mode_prevents_daemon_and_progress_wake_floods_end_to_end() {
    use crate::watch_frame::{Event as WatchEvent, Frame};
    use crate::watches::{WakeMode, WakePolicy};

    // 1. Persistent infrastructure daemon with wake_mode=exit_only: stdout + notifications
    //    produce zero bot wakes, while process crash wakes once.
    let (mut state, chat) = fixture();
    state.chats[0].room = None;
    watching(&mut state, &chat, "w-gateway");
    state.watches[0].wake_mode = WakeMode::ExitOnly;
    state.watches[0].wake_policy = WakePolicy::AnyLine {};
    command_at(&mut state, &chat, "on", Now(0)).unwrap();
    for seq in 1..=25 {
        state.watches[0].observe(&Frame {
            seq,
            event: WatchEvent::Line(format!("gateway connection {seq} ok").into_bytes()),
        });
        reconcile_at(&mut state, seq, |_| Ok(())).unwrap();
    }
    state.watches[0].observe(&Frame {
        seq: 26,
        event: WatchEvent::Notification(br#"{"status":"completed","urgent":true}"#.to_vec()),
    });
    reconcile_at(&mut state, 26, |_| Ok(())).unwrap();
    assert!(
        bot_runs(&state).is_empty(),
        "exit_only daemon must never wake on stdout or notifications"
    );
    state.watches[0].observe_for_test(27, Some(137));
    reconcile_at(&mut state, 27, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 1, "exit_only daemon wakes on crash");
    assert!(bot_runs(&state)[0].objective.contains("exited with code 137"));

    // 2. Default terminal routine: intermediate progress heartbeats never wake mid-routine;
    //    urgent escalation and terminal exit each wake cleanly.
    let (mut state, chat) = fixture();
    state.chats[0].room = None;
    watching(&mut state, &chat, "w-routine");
    state.watches[0].permanent = false;
    state.watches[0].notification_channel = true;
    state.watches[0].wake_mode = WakeMode::Terminal;
    state.watches[0].wake_policy = WakePolicy::ExitOnly {};
    command_at(&mut state, &chat, "on", Now(0)).unwrap();
    for seq in 1..=10 {
        state.watches[0].observe(&Frame {
            seq,
            event: WatchEvent::Notification(format!(r#"{{"status":"running","progress":{}}}"#, seq * 10).into_bytes()),
        });
        reconcile_at(&mut state, seq, |_| Ok(())).unwrap();
    }
    assert!(
        bot_runs(&state).is_empty(),
        "intermediate progress heartbeats must not wake workers mid-routine"
    );
    assert_eq!(state.watches[0].suppressed_notifications, 10);
    state.watches[0].observe(&Frame {
        seq: 11,
        event: WatchEvent::Notification(br#"{"event":"progress","urgent":true,"msg":"needs input"}"#.to_vec()),
    });
    reconcile_at(&mut state, 11, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 1, "urgent escalation wakes mid-routine");
    state.runtime.runs.last_mut().unwrap().status = RunStatus::Completed;
    state.watches[0].observe_for_test(12, Some(0));
    reconcile_at(&mut state, 11 + COOLDOWN_MS + 1, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 2, "terminal exit wakes worker");

    // 3. Explicit all opt-in preserves legacy wake-on-every-notification behavior.
    let (mut state, chat) = fixture();
    state.chats[0].room = None;
    watching(&mut state, &chat, "w-verbose");
    state.watches[0].notification_channel = true;
    state.watches[0].wake_mode = WakeMode::All;
    state.watches[0].wake_policy = WakePolicy::ExitOnly {};
    command_at(&mut state, &chat, "on", Now(0)).unwrap();
    state.watches[0].observe(&Frame {
        seq: 1,
        event: WatchEvent::Notification(br#"{"status":"running","progress":10}"#.to_vec()),
    });
    reconcile_at(&mut state, 1, |_| Ok(())).unwrap();
    assert_eq!(bot_runs(&state).len(), 1, "wake=all opts into progress wakes");
}

#[test]
fn control_bot_request_is_idempotent_for_pending_and_running_bots_while_preserving_distinct_requests() {
    let (mut state, parent, child) = requester();
    let sibling = spawned(&mut state, &parent, "Builder B");
    let child_run_idx = state
        .runtime
        .runs
        .iter()
        .rposition(|run| run.chat_id.as_deref() == Some(child.as_str()))
        .unwrap();
    state.runtime.runs[child_run_idx].status = RunStatus::Running;
    state.runtime.runs[child_run_idx].attempts.push(crate::usage::Attempt {
        workspace_id: Some("child-attempt".into()),
        ..Default::default()
    });
    let child_run = state.runtime.runs[child_run_idx].id().as_str().to_owned();

    // 1. Lead files a pending bot request for child.
    let first = ask(&mut state, "req-1", &child, Some(5)).unwrap();
    let request_id = first["request_id"].as_str().unwrap().to_owned();
    assert_eq!(first["decision"], "pending");
    assert_eq!(state.bots.approvals.len(), 1);

    // 2a. Same requester retries with a different nonce (even omitting every_minutes):
    //     returns already_pending cleanly without mutating state or calling save.
    let parent_run = state.runtime.runs[0].id().as_str().to_owned();
    let pending_dup = handle(
        &mut state,
        &AttemptRef {
            run: &parent_run,
            generation: "attempt-a",
            nonce: "req-1-retry-different-nonce",
        },
        BotCall::Request {
            chat_id: child.clone(),
            every_minutes: None,
            room: true,
        },
        |_| panic!("already_pending must not save"),
    )
    .unwrap();
    assert_eq!(pending_dup["status"], "already_pending");
    assert_eq!(pending_dup["request_id"], request_id);
    assert_eq!(pending_dup["decision"], "pending");
    assert!(
        pending_dup["note"].as_str().unwrap().contains("control_design_ask"),
        "note warns against duplicating via control_design_ask: {pending_dup}"
    );
    assert_eq!(state.bots.approvals.len(), 1);

    // 2b. A different requester (child itself) calling control_bot_request while lead's
    //     request is pending is refused instead of told to yield/wait, because advance()
    //     only wakes pending.requester on approval/denial.
    let other_requester_err = handle(
        &mut state,
        &AttemptRef {
            run: &child_run,
            generation: "child-attempt",
            nonce: "child-self-req",
        },
        BotCall::Request {
            chat_id: child.clone(),
            every_minutes: None,
            room: true,
        },
        |_| panic!("different-requester conflict must not save"),
    )
    .unwrap_err()
    .to_string();
    assert!(
        other_requester_err.contains(&request_id)
            && other_requester_err.contains(&parent)
            && other_requester_err.contains("do not yield waiting")
            && other_requester_err.contains("control_design_ask"),
        "different requester gets clear non-waiting refusal naming existing request and requester: {other_requester_err}"
    );
    assert_eq!(state.bots.approvals.len(), 1);

    // 3. A genuinely distinct target chat (sibling) still files a new pending request normally.
    let second = ask(&mut state, "req-2", &sibling, None).unwrap();
    assert!(second.get("status").is_none(), "fresh request has no already_* status");
    assert_eq!(second["decision"], "pending");
    assert_ne!(second["request_id"], first["request_id"]);
    assert_eq!(state.bots.approvals.len(), 2);

    // 4. Approve child's request -> child now runs as a persistent bot.
    decide(&mut state, &request_id, true, Some(&parent), Now(10)).unwrap();
    assert!(state.bots.persists(&child));

    let running_dup = handle(
        &mut state,
        &AttemptRef {
            run: &child_run,
            generation: "child-attempt",
            nonce: "child-self-req-2",
        },
        BotCall::Request {
            chat_id: child.clone(),
            every_minutes: None,
            room: true,
        },
        |_| panic!("already_running must not save"),
    )
    .unwrap();
    assert_eq!(running_dup["status"], "already_running");
    assert_eq!(running_dup["bot_id"], child);
    assert_eq!(running_dup["request_id"], request_id);
    assert!(running_dup["bot"].as_str().unwrap().starts_with("Bot ·"));
    assert!(
        running_dup["note"].as_str().unwrap().contains("control_design_ask"),
        "note warns against duplicating via control_design_ask: {running_dup}"
    );

    // 5. Unrelated conversation is STILL refused (never leaks already_pending / already_running).
    let other_root = crate::chat::create(&mut state);
    state.chats.last_mut().unwrap().room = Some("general".into());
    crate::chat::send(&mut state, &other_root, "Other team", "test").unwrap();
    let other_run_idx = state.runtime.runs.len() - 1;
    state.runtime.runs[other_run_idx].status = RunStatus::Running;
    state.runtime.runs[other_run_idx].attempts.push(crate::usage::Attempt {
        workspace_id: Some("other-attempt".into()),
        ..Default::default()
    });
    let other_run = state.runtime.runs[other_run_idx].id().as_str().to_owned();
    let cross_tree = handle(
        &mut state,
        &AttemptRef {
            run: &other_run,
            generation: "other-attempt",
            nonce: "probe-running",
        },
        BotCall::Request {
            chat_id: child.clone(),
            every_minutes: None,
            room: true,
        },
        |_| panic!("cross-tree probe must not save"),
    )
    .unwrap_err()
    .to_string();
    assert!(
        cross_tree.contains("only for chats in this conversation"),
        "{cross_tree}"
    );

    // 6. Persona-filed pending request also returns already_pending cleanly.
    let persona_worker = spawned(&mut state, &parent, "Persona worker");
    let parent_run = state.runtime.runs[0].id().as_str().to_owned();
    let persona_req_id = persona_request(
        &mut state,
        &parent,
        &parent_run,
        &persona_worker,
        &[control_context::persona::Behaviour::Room],
    )
    .unwrap();
    let persona_dup = ask(&mut state, "req-persona-dup", &persona_worker, None).unwrap();
    assert_eq!(persona_dup["status"], "already_pending");
    assert_eq!(persona_dup["request_id"], persona_req_id);

    // 7. Denied request on sibling allows filing a fresh pending request cleanly.
    let second_id = second["request_id"].as_str().unwrap().to_owned();
    decide(&mut state, &second_id, false, Some(&parent), Now(20)).unwrap();
    let retried = ask(&mut state, "req-3", &sibling, None).unwrap();
    assert!(retried.get("status").is_none());
    assert_eq!(retried["decision"], "pending");
    assert_ne!(retried["request_id"], second["request_id"]);

    // 8. A stopping bot (Status::Stopping while a turn is active) is NOT already_running.
    state.runtime.runs[child_run_idx].status = RunStatus::Completed;
    peer_message_at(&mut state, &child, 1, Now(25));
    reconcile_at(&mut state, 26, |_| Ok(())).unwrap();
    assert_eq!(state.bots.supervisor.status(&bot(&child)), Some(Status::WaitingTurn));
    command_at(&mut state, &child, "off", Now(30)).unwrap();
    assert_eq!(state.bots.supervisor.status(&bot(&child)), Some(Status::Stopping));
    let stopping = ask(&mut state, "req-stopping", &child, None).unwrap_err().to_string();
    assert!(stopping.contains("stopping"), "{stopping}");
}

#[test]
fn different_requester_is_not_told_to_wait_on_another_chats_pending_bot_request() {
    let (mut state, parent, child) = requester();
    let child_run_idx = state
        .runtime
        .runs
        .iter()
        .rposition(|run| run.chat_id.as_deref() == Some(child.as_str()))
        .unwrap();
    state.runtime.runs[child_run_idx].status = RunStatus::Running;
    state.runtime.runs[child_run_idx].attempts.push(crate::usage::Attempt {
        workspace_id: Some("child-attempt".into()),
        ..Default::default()
    });
    let child_run = state.runtime.runs[child_run_idx].id().as_str().to_owned();

    let first = ask(&mut state, "lead-req", &child, None).unwrap();
    let request_id = first["request_id"].as_str().unwrap().to_owned();

    // Child asks for the same target chat while parent's request is pending: refused cleanly.
    let err = handle(
        &mut state,
        &AttemptRef {
            run: &child_run,
            generation: "child-attempt",
            nonce: "child-req",
        },
        BotCall::Request {
            chat_id: child.clone(),
            every_minutes: None,
            room: true,
        },
        |_| panic!("different-requester conflict must not save"),
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains(&request_id) && err.contains(&parent) && err.contains("only that requester is resumed"),
        "{err}"
    );

    // Operator denies parent's request: advance resumes ONLY parent, not child.
    finish_requesting_turn(&mut state);
    state.runtime.runs[child_run_idx].status = RunStatus::Completed;
    decide(&mut state, &request_id, false, Some(&parent), Now(10)).unwrap();
    reconcile_at(&mut state, 20, |_| Ok(())).unwrap();
    let resumed: Vec<&str> = state
        .runtime
        .runs
        .iter()
        .filter(|run| run.kind == RunKind::BotDecision)
        .filter_map(|run| run.chat_id.as_deref())
        .collect();
    assert_eq!(resumed, vec![parent.as_str()]);
}

#[test]
fn bot_request_missing_wake_source_message_never_suggests_disabled_timers() {
    let (mut state, _parent, child) = requester();
    let run = state.runtime.runs[0].id().as_str().to_owned();
    let generation = state.runtime.runs[0]
        .attempts
        .last()
        .and_then(|a| a.workspace_id.clone())
        .unwrap();
    let req = |state: &mut State, nonce: &str| {
        handle(
            state,
            &AttemptRef {
                run: &run,
                generation: &generation,
                nonce,
            },
            BotCall::Request {
                chat_id: child.clone(),
                every_minutes: None,
                room: false,
            },
            |_| panic!("missing wake source must not save"),
        )
        .unwrap_err()
        .to_string()
    };

    // Without timers gene and with a linked room, tell the agent to pass room=true (not every_minutes).
    state.chats[0].lenses = Some(vec!["swarm".into()]);
    state.chats.iter_mut().find(|c| c.id == child).unwrap().room = Some(format!("general/{}", state.chats[0].id));
    let linked_no_timers = req(&mut state, "linked-no-timers");
    assert!(
        linked_no_timers.contains("room=true") && !linked_no_timers.contains("every_minutes"),
        "{linked_no_timers}"
    );

    // Without timers gene and without a linked room, tell the agent to link a room or start a watch (not every_minutes).
    state.chats.iter_mut().find(|c| c.id == child).unwrap().room = None;
    let unlinked_no_timers = req(&mut state, "unlinked-no-timers");
    assert!(
        unlinked_no_timers.contains("link a room or start a watch") && !unlinked_no_timers.contains("every_minutes"),
        "{unlinked_no_timers}"
    );

    // With timers gene enabled and unlinked room, mentioning every_minutes is valid.
    state.chats[0].lenses = Some(vec!["timers".into()]);
    let unlinked_timers = req(&mut state, "unlinked-timers");
    assert!(unlinked_timers.contains("every_minutes"), "{unlinked_timers}");

    // With timers gene enabled and a linked room, suggest room=true, every_minutes, or a watch.
    state.chats.iter_mut().find(|c| c.id == child).unwrap().room = Some(format!("general/{}", state.chats[0].id));
    let linked_timers = req(&mut state, "linked-timers");
    assert!(
        linked_timers.contains("room=true") && linked_timers.contains("every_minutes"),
        "{linked_timers}"
    );

    // Passing room=true on a room-linked chat without timers succeeds cleanly.
    state.chats[0].lenses = Some(vec!["swarm".into()]);
    let ok = handle(
        &mut state,
        &AttemptRef {
            run: &run,
            generation: &generation,
            nonce: "linked-room-true",
        },
        BotCall::Request {
            chat_id: child.clone(),
            every_minutes: None,
            room: true,
        },
        |_| Ok(()),
    )
    .expect("room=true on room-linked chat succeeds without timers");
    assert_eq!(ok["decision"], "pending");
    assert_eq!(ok["room"], true);

    // Antibody observer without timers gene on the root may still bypass the non-advisor wake-source error.
    let mut ab_state = State::default();
    let ab_root = crate::chat::create(&mut ab_state);
    ab_state.chats[0].lenses = Some(vec!["antibody".into()]);
    crate::chat::send(&mut ab_state, &ab_root, "Patrol", "test").unwrap();
    let ab_run = ab_state.runtime.runs[0].id().as_str().to_owned();
    ab_state.runtime.runs[0].status = RunStatus::Running;
    ab_state.runtime.runs[0].attempts.push(crate::usage::Attempt {
        workspace_id: Some("ab-attempt".into()),
        ..Default::default()
    });
    let ab_child = crate::chat::create(&mut ab_state);
    ab_state.chats.last_mut().unwrap().parent_chat = Some(ab_root.clone());
    crate::chat::send(&mut ab_state, &ab_child, "Observe node", "test").unwrap();
    let ab_bundle = crate::personas::capture(&ab_state.personas, &ab_state.documents, "antibody").unwrap();
    ab_state.runtime.runs.last_mut().unwrap().persona = Some(crate::delegation::Persona {
        role: crate::delegation::Role::Judge,
        root: ab_root.clone(),
        depth: 1,
        parent: Some(ab_root),
        bundle: Some(Box::new(ab_bundle)),
    });
    let ab_ok = handle(
        &mut ab_state,
        &AttemptRef {
            run: &ab_run,
            generation: "ab-attempt",
            nonce: "ab-req",
        },
        BotCall::Request {
            chat_id: ab_child,
            every_minutes: Some(15),
            room: false,
        },
        |_| Ok(()),
    )
    .expect("antibody observer allows its patrol interval without root timers gene");
    assert_eq!(ab_ok["decision"], "pending");
    assert_eq!(ab_ok["every_minutes"], 15);
}
