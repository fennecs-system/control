use super::*;
use crate::runtime::RunStatus;

pub(super) fn family() -> (State, String, String, String) {
    let mut state = State::default();
    let lead = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &lead, "Lead the playtest", "test").unwrap();
    let run = &mut state.runtime.runs[0];
    run.status = RunStatus::Running;
    run.attempts.push(crate::usage::Attempt {
        workspace_id: Some("attempt-a".into()),
        ..Default::default()
    });
    let child = spawned(&mut state, &lead);
    let grandchild = spawned(&mut state, &child);
    (state, lead, child, grandchild)
}
pub(super) fn spawned(state: &mut State, parent: &str) -> String {
    let chat = crate::chat::create(state);
    state
        .chats
        .iter_mut()
        .find(|session| session.id == chat)
        .unwrap()
        .parent_chat = Some(parent.into());
    crate::chat::send(state, &chat, "Set up the bot", "test").unwrap();
    state.runtime.runs.last_mut().unwrap().status = RunStatus::Completed;
    chat
}
fn send(state: &mut State, nonce: &str, chat: &str) -> io::Result<Value> {
    let run = state.runtime.runs[0].id().as_str().to_owned();
    handle(
        state,
        &AttemptRef {
            run: &run,
            generation: "attempt-a",
            nonce,
        },
        MessageCall {
            chat_id: chat.into(),
            text: "Ports are free; retry".into(),
            services: vec![],
            urgent: true,
        },
        |_| Ok(()),
    )
}

#[test]
fn a_parent_continues_its_descendants_once_per_request() {
    let (mut state, lead, child, grandchild) = family();
    let first = send(&mut state, "n1", &child).unwrap();
    let queued = state.runtime.runs.last().unwrap();
    assert_eq!(
        (queued.kind.as_str(), queued.chat_id.as_deref(), queued.status.as_str()),
        ("agent-message", Some(child.as_str()), "queued")
    );
    assert!(queued.objective.contains("Ports are free; retry") && queued.objective.contains(&lead));
    assert_eq!(
        queued.kind.speaker(),
        control_context::agent_policy::MessageSpeaker::Control,
        "not a human turn that supersedes approvals"
    );
    let runs = state.runtime.runs.len();
    assert_eq!(
        send(&mut state, "n1", &child).unwrap()["run_id"],
        first["run_id"],
        "retries are idempotent"
    );
    assert_eq!(state.runtime.runs.len(), runs);
    assert!(
        send(&mut state, "n1", &grandchild).is_err(),
        "a request identity names one chat"
    );
    send(&mut state, "n2", &grandchild).unwrap();
    assert_eq!(
        state.runtime.runs.last().unwrap().chat_id.as_deref(),
        Some(grandchild.as_str())
    );
    assert!(
        state
            .chats
            .iter()
            .find(|session| session.id == grandchild)
            .unwrap()
            .messages
            .last()
            .unwrap()
            .text
            .starts_with(&format!("Message from {lead}"))
    );
}

#[test]
fn messages_reach_only_same_actor_task_scope_from_active_attempts() {
    let (mut state, lead, child, _) = family();
    let stranger = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &stranger, "Unrelated", "test").unwrap();
    assert!(send(&mut state, "n1", &stranger).is_err(), "not spawned by the sender");
    assert!(send(&mut state, "n2", &lead).is_err(), "not the sender itself");
    state
        .chats
        .iter_mut()
        .find(|session| session.id == child)
        .unwrap()
        .actor = crate::chat::discord_actor("d-123-456").unwrap();
    assert!(send(&mut state, "n3", &child).is_err(), "another actor's chat");
    let other = spawned(&mut state, &lead);
    assert!(send(&mut state, "bad nonce", &other).is_err());
    state.runtime.runs[0].attempts.last_mut().unwrap().workspace_id = Some("attempt-b".into());
    assert!(send(&mut state, "n4", &other).is_err(), "stale attempts");
}

pub(super) fn activate(state: &mut State, chat: &str) -> String {
    let index = crate::chat::latest_task(state, chat, &state.chats[0].actor).unwrap();
    let run = &mut state.runtime.runs[index];
    run.status = RunStatus::Running;
    run.attempts.push(crate::usage::Attempt {
        workspace_id: Some("peer-attempt".into()),
        ..Default::default()
    });
    run.id().as_str().to_owned()
}

#[test]
fn siblings_exchange_targeted_callbacks_after_steering_finishes_without_a_root_bot() {
    let (mut state, lead, alice, _) = family();
    let cass = spawned(&mut state, &lead);
    state.runtime.runs[0].status = RunStatus::Completed;
    let alice_run = activate(&mut state, &alice);
    let cass_index = crate::chat::latest_task(&state, &cass, &state.chats[0].actor).unwrap();
    state.runtime.runs[cass_index].target.model = Some("recipient-model".into());
    let root_messages = state.chats[0].messages.len();
    let call = || MessageCall {
        chat_id: cass.clone(),
        text: "The handoff point is clear; collect the tool".into(),
        services: vec![],
        urgent: true,
    };
    let attempt = AttemptRef {
        run: &alice_run,
        generation: "peer-attempt",
        nonce: "direct",
    };
    let first = handle(&mut state, &attempt, call(), |_| Ok(())).unwrap();
    let queued = state.runtime.runs.last().unwrap();
    assert_eq!(queued.chat_id.as_deref(), Some(cass.as_str()));
    assert_eq!(
        queued.target.model.as_deref(),
        Some("recipient-model"),
        "the recipient retains its own captured execution settings"
    );
    assert_eq!(queued.kind, RunKind::AgentMessage);
    assert_eq!(
        queued.status,
        RunStatus::Completed,
        "an unapproved peer receives evidence, not an unattended turn"
    );
    assert_eq!(first["queued"], false);
    assert_eq!(first["retained"], true);
    assert_eq!(
        state
            .runtime
            .runs
            .iter()
            .filter(|run| run.status == RunStatus::Queued)
            .count(),
        0
    );
    assert!(queued.objective.contains("not operator steering"));
    assert!(!queued.objective.contains("agent that spawned you"));
    assert!(
        state.collective.posts.is_empty(),
        "targeted messages do not also broadcast room posts"
    );
    assert!(!crate::bots::defined(&state, &lead));
    assert_eq!(
        state.chats[0].messages.len(),
        root_messages,
        "no steering-chat relay or completion callback"
    );

    let mut restored: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    let count = restored.runtime.runs.len();
    assert_eq!(
        handle(&mut restored, &attempt, call(), |_| panic!("retry must not save")).unwrap(),
        first
    );
    assert_eq!(restored.runtime.runs.len(), count);
    let cass_run = activate(&mut restored, &cass);
    handle(
        &mut restored,
        &AttemptRef {
            run: &cass_run,
            generation: "peer-attempt",
            nonce: "reply",
        },
        MessageCall {
            chat_id: alice.clone(),
            text: "Pickup verified; the tool dependency is released".into(),
            services: vec![],
            urgent: true,
        },
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(
        restored.runtime.runs.last().unwrap().chat_id.as_deref(),
        Some(alice.as_str())
    );
    assert_eq!(
        restored
            .runtime
            .runs
            .iter()
            .filter(|run| run.chat_id.as_deref() == Some(&lead))
            .count(),
        1
    );
    assert_eq!(restored.chats[0].messages.len(), root_messages);
}

#[test]
fn peers_cannot_route_to_the_operator_or_cross_tasks_actors_and_broken_lineage() {
    let (mut state, lead, alice, _) = family();
    let cass = spawned(&mut state, &lead);
    let unrelated = crate::chat::create(&mut state);
    let outsider = spawned(&mut state, &unrelated);
    let alice_run = activate(&mut state, &alice);
    let attempt = AttemptRef {
        run: &alice_run,
        generation: "peer-attempt",
        nonce: "direct",
    };
    let send_to = |state: &mut State, target: &str| {
        handle(
            state,
            &attempt,
            MessageCall {
                chat_id: target.into(),
                text: "Coordinate".into(),
                services: vec![],
                urgent: true,
            },
            |_| panic!("rejected messages must not save"),
        )
    };
    let refused = send_to(&mut state, &lead).unwrap_err().to_string();
    assert!(
        refused.contains("control_room_post"),
        "steering is not an automatic peer relay; the refusal points at the task room: {refused}"
    );
    assert!(send_to(&mut state, &alice).is_err());
    assert!(send_to(&mut state, &outsider).is_err());
    for chat in &mut state.chats {
        chat.room = Some(format!("general/{lead}"));
    }
    assert!(
        send_to(&mut state, &outsider).is_err(),
        "joining a room does not grant cross-task messaging"
    );
    state.chats.iter_mut().find(|chat| chat.id == cass).unwrap().actor =
        crate::chat::discord_actor("d-123-456").unwrap();
    assert!(send_to(&mut state, &cass).is_err());
    state.chats.iter_mut().find(|chat| chat.id == cass).unwrap().actor = state.chats[0].actor.clone();
    state.chats[0].parent_chat = Some(alice.clone());
    assert!(
        send_to(&mut state, &cass).is_err(),
        "a cyclic task cannot authorize peers"
    );
    state.chats[0].parent_chat = Some("missing-root".into());
    assert!(send_to(&mut state, &cass).is_err());
}

#[test]
fn peers_preserve_stops_action_scope_judges_and_atomic_delivery() {
    let (mut state, lead, alice, _) = family();
    let cass = spawned(&mut state, &lead);
    let alice_run = activate(&mut state, &alice);
    let cass_index = crate::chat::latest_task(&state, &cass, &state.chats[0].actor).unwrap();
    let attempt = AttemptRef {
        run: &alice_run,
        generation: "peer-attempt",
        nonce: "direct",
    };
    let call = || MessageCall {
        chat_id: cass.clone(),
        text: "Coordinate".into(),
        services: vec![],
        urgent: true,
    };
    for status in ["cancelled", "cancelling", "failed", "interrupted", "blocked"] {
        state.runtime.runs[cass_index].status = RunStatus::named(status);
        assert!(
            handle(&mut state, &attempt, call(), |_| panic!("stopped work must not save")).is_err(),
            "{status}"
        );
    }
    state.runtime.runs[cass_index].status = RunStatus::Completed;
    state.runtime.runs[cass_index].action = identity::Action::Improve;
    assert!(handle(&mut state, &attempt, call(), |_| panic!("action changes must not save")).is_err());
    state.runtime.runs[cass_index].action = identity::Action::Task;
    let mut persona = crate::delegation::lineage(&state.runtime.runs[cass_index]);
    persona.role = crate::delegation::Role::Judge;
    state.runtime.runs[cass_index].persona = Some(persona);
    assert!(handle(&mut state, &attempt, call(), |_| panic!("judges must not save")).is_err());
    state.runtime.runs[cass_index].persona = None;
    state.chats.iter_mut().find(|chat| chat.id == cass).unwrap().room = Some("general".into());
    crate::bots::command(&mut state, &cass, "on").unwrap();
    crate::bots::command(&mut state, &cass, "pause").unwrap();
    let received = handle(&mut state, &attempt, call(), |_| Ok(())).unwrap();
    assert_eq!(
        received["queued"], false,
        "paused bots retain evidence without an automatic turn"
    );
    crate::bots::reconcile(&mut state, |_| Ok(())).unwrap();
    assert!(crate::scheduler::next_in(&state).is_none());
    crate::bots::command(&mut state, &cass, "resume").unwrap();
    let before = serde_json::to_vec(&state).unwrap();
    assert!(
        handle(
            &mut state,
            &AttemptRef {
                nonce: "failed-save",
                ..attempt
            },
            call(),
            |_| Err(io::Error::other("disk full"))
        )
        .is_err()
    );
    assert_eq!(serde_json::to_vec(&state).unwrap(), before);
}

#[test]
fn peer_messages_share_only_explicitly_selected_accessible_service_generations() {
    let (mut state, lead, alice, _) = family();
    let cass = spawned(&mut state, &lead);
    let service = late_service(&mut state, &lead);
    let alice_run = activate(&mut state, &alice);
    state
        .runtime
        .runs
        .get_mut(&alice_run)
        .unwrap()
        .attempts
        .last_mut()
        .unwrap()
        .node_id = Some("node-a".into());
    let attempt = AttemptRef {
        run: &alice_run,
        generation: "peer-attempt",
        nonce: "direct",
    };
    let call = || MessageCall {
        chat_id: cass.clone(),
        text: "Service ready".into(),
        services: vec![service.clone()],
        urgent: true,
    };
    assert!(
        handle(&mut state, &attempt, call(), |_| panic!(
            "ungranted services must not save"
        ))
        .is_err(),
        "peer messaging does not grant the sender access to the lead's service"
    );
    state.services[0].resource.owner.chat = alice.try_into().unwrap();
    handle(
        &mut state,
        &AttemptRef {
            nonce: "plain",
            ..attempt
        },
        MessageCall {
            chat_id: cass.clone(),
            text: "Ready".into(),
            services: vec![],
            urgent: true,
        },
        |_| Ok(()),
    )
    .unwrap();
    assert!(state.runtime.runs.last().unwrap().resource_grants.is_empty());
    let before = serde_json::to_vec(&state).unwrap();
    assert!(handle(&mut state, &attempt, call(), |_| Err(io::Error::other("disk full"))).is_err());
    assert_eq!(
        serde_json::to_vec(&state).unwrap(),
        before,
        "peer grants and message roll back together"
    );
    handle(&mut state, &attempt, call(), |_| Ok(())).unwrap();
    let queued = state.runtime.runs.last().unwrap();
    assert_eq!(queued.resource_grants, vec![state.services[0].grant()]);
    assert!(crate::services::direct(
        &state.services[0],
        &state.services[0].resource.owner.node,
        queued
    ));
}

#[test]
fn peer_archive_failure_rolls_back_message_receipt_and_grants_before_save() {
    let (mut state, lead, alice, _) = family();
    let cass = spawned(&mut state, &lead);
    let run = activate(&mut state, &alice);
    let before = serde_json::to_vec(&state).unwrap();
    let result = handle_with_archive(
        &mut state,
        &AttemptRef {
            run: &run,
            generation: "peer-attempt",
            nonce: "archive",
        },
        MessageCall {
            chat_id: cass,
            text: "New dependency evidence".into(),
            services: vec![],
            urgent: true,
        },
        |evidence| {
            assert_eq!(evidence.status, RunStatus::Completed);
            assert_eq!(evidence.source, "peer-message");
            Err(io::Error::other("journal full"))
        },
        |_| panic!("a failed archive must not checkpoint inline evidence"),
    );
    assert!(result.is_err());
    assert_eq!(serde_json::to_vec(&state).unwrap(), before);
}

#[test]
fn failed_saves_leave_nothing_queued() {
    let (mut state, _, child, _) = family();
    let before = serde_json::to_vec(&state).unwrap();
    let run = state.runtime.runs[0].id().as_str().to_owned();
    let result = handle(
        &mut state,
        &AttemptRef {
            run: &run,
            generation: "attempt-a",
            nonce: "n1",
        },
        MessageCall {
            chat_id: child.clone(),
            text: "Retry".into(),
            services: vec![],
            urgent: true,
        },
        |_| Err(io::Error::other("disk full")),
    );
    assert!(result.is_err());
    assert_eq!(serde_json::to_vec(&state).unwrap(), before);
}

#[test]
fn receipts_of_running_attempts_are_never_evicted() {
    let (mut state, _, child, _) = family();
    let active = state.runtime.runs[0].id().as_str().to_owned();
    let first = send(&mut state, "n0", &child).unwrap();
    state.agent_messages.extend((1..MAX_SENT).map(|index| Sent {
        key: format!("other/{index}"),
        origin: active.clone(),
        chat: child.clone(),
        run: format!("r{index}"),
        services: vec![],
        peer_cursor: None,
        note: false,
        urgent: false,
        digest: false,
        at_ms: 0,
        recipient_waiting_on: None,
        recipient_idle: false,
    }));
    assert!(
        send(&mut state, "n1", &child).is_err(),
        "a full cache of live receipts refuses instead of evicting"
    );
    assert_eq!(send(&mut state, "n0", &child).unwrap()["run_id"], first["run_id"]);
    for sent in state.agent_messages.iter_mut().skip(1) {
        sent.origin = "finished-run".into();
    }
    send(&mut state, "n1", &child).unwrap();
    assert_eq!(
        send(&mut state, "n0", &child).unwrap()["run_id"],
        first["run_id"],
        "stale receipts of finished attempts go first"
    );
}

fn late_service(state: &mut State, owner: &str) -> ResourceId {
    let id = ResourceId::try_from("svc-late".to_owned()).unwrap();
    state.runtime.runs[0].attempts[0].node_id = Some("node-a".into());
    state.services.push(
        serde_json::from_value(json!({
            "resource":{"id":id,"owner":{"node":"node-a","chat":owner},"generation":1,
                "image":format!("sha256:{}", "a".repeat(64)),"scope":{"network":"Offline","storage":"PrivateMemory"},
                "lease":[1,u64::MAX],"phase":"Requested"},
            "origin":{"run":state.runtime.runs[0].id(),"attempt":"attempt-a"},
            "actor":{"type":"local_operator"},"command":"sleep 60","uid":502,"gid":20
        }))
        .unwrap(),
    );
    id
}

#[test]
fn explicit_late_service_grants_reach_only_the_queued_turn_and_survive_continuation() {
    let (mut state, lead, child, _) = family();
    let service = late_service(&mut state, &lead);
    let node = state.services[0].resource.owner.node.clone();
    let before_child = state
        .runtime
        .runs
        .iter()
        .find(|run| run.chat_id.as_deref() == Some(&child))
        .unwrap()
        .clone();
    assert!(!crate::services::direct(&state.services[0], &node, &before_child));
    send(&mut state, "plain", &child).unwrap();
    assert!(
        !crate::services::direct(&state.services[0], &node, state.runtime.runs.last().unwrap()),
        "ordinary messages do not grant access"
    );
    let run = state.runtime.runs[0].id().as_str().to_owned();
    let call = || MessageCall {
        chat_id: child.clone(),
        text: "The new service is ready".into(),
        services: vec![service.clone()],
        urgent: true,
    };
    let attempt = AttemptRef {
        run: &run,
        generation: "attempt-a",
        nonce: "share",
    };
    let response = handle(&mut state, &attempt, call(), |_| Ok(())).unwrap();
    assert!(crate::services::direct(
        &state.services[0],
        &node,
        state.runtime.runs.last().unwrap()
    ));
    assert!(
        !crate::services::direct(&state.services[0], &node, &before_child),
        "running or finished attempts are immutable"
    );
    let count = state.runtime.runs.len();
    assert_eq!(handle(&mut state, &attempt, call(), |_| Ok(())).unwrap(), response);
    assert_eq!(state.runtime.runs.len(), count);
    let mut changed = call();
    changed.services.clear();
    assert!(
        handle(&mut state, &attempt, changed, |_| Ok(())).is_err(),
        "a nonce cannot change the grant selection"
    );
    let mut restored: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    let from = restored.runtime.runs.len() - 1;
    let continuation = crate::chat::continuation(
        &restored,
        &child,
        from,
        "Continue".into(),
        RunKind::AgentMessage,
        "test",
    )
    .unwrap();
    restored.runtime.runs.push(continuation);
    assert!(crate::services::direct(
        &restored.services[0],
        &node,
        restored.runtime.runs.last().unwrap()
    ));
    restored.services[0].resource.generation = serde_json::from_value(json!(2)).unwrap();
    assert!(
        !crate::services::direct(&restored.services[0], &node, restored.runtime.runs.last().unwrap()),
        "a replacement generation is not granted"
    );
}

#[test]
fn late_grants_survive_design_answers_inserted_before_the_grant_turn() {
    let (mut state, lead, child, _) = family();
    let service = late_service(&mut state, &lead);
    let child_index = crate::chat::latest_task(&state, &child, &state.chats[0].actor).unwrap();
    let run = &mut state.runtime.runs[child_index];
    run.status = RunStatus::Running;
    run.attempts.push(crate::usage::Attempt {
        workspace_id: Some("child-attempt".into()),
        ..Default::default()
    });
    let old_id = run.id().as_str().to_owned();
    let lead_run = state.runtime.runs[0].id().as_str().to_owned();
    handle(
        &mut state,
        &AttemptRef {
            run: &lead_run,
            generation: "attempt-a",
            nonce: "share",
        },
        MessageCall {
            chat_id: child.clone(),
            text: "Service ready".into(),
            services: vec![service],
            urgent: true,
        },
        |_| Ok(()),
    )
    .unwrap();
    let grant_index = state.runtime.runs.len() - 1;
    crate::design::tests::ask_without_io(&mut state, &old_id, "question", crate::design::tests::input()).unwrap();
    let old = &mut state.runtime.runs[child_index];
    old.status = RunStatus::Waiting;
    old.attempts[0].status = crate::usage::AttemptStatus::Waiting;
    old.attempts[0].artifact = Some("paused-workspace".into());
    crate::design::answer(&mut state, &child, None, "1", "test").unwrap();
    let answer_index = state.runtime.runs.len() - 1;
    assert_eq!(crate::scheduler::next(&state.runtime), Some(answer_index));
    assert!(
        state.runtime.runs[answer_index].resource_grants.is_empty(),
        "the earlier continuation must not receive a future grant"
    );
    state.runtime.runs[answer_index].status = RunStatus::Completed;
    assert_eq!(crate::scheduler::next(&state.runtime), Some(grant_index));
    state.runtime.runs[grant_index].status = RunStatus::Completed;
    state.runtime.runs[0].status = RunStatus::Completed;
    for source in ["agent", "human", "bot", "listener", "fork"] {
        let mut restored: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
        match source {
            "agent" => {
                restored.runtime.runs[0].status = RunStatus::Running;
                send(&mut restored, "next", &child).unwrap();
            }
            "human" => crate::chat::send(&mut restored, &child, "Continue", "test").unwrap(),
            "fork" => {
                crate::chat::fork(&mut restored, &child, "Use the service", "test").unwrap();
            }
            "listener" => {
                restored.chats.iter_mut().find(|chat| chat.id == child).unwrap().room = Some("general".into());
                crate::rooms::listen(&mut restored, &child, true).unwrap();
                restored.collective.posts.push(
                    crate::rooms::Post {
                        room: "general".into(),
                        text: "New evidence".into(),
                        chat: None,
                        run: None,
                        key: "test-post".into(),
                        delivery: Default::default(),
                    }
                    .into(),
                );
                crate::rooms::reconcile(&mut restored, |_| Ok(())).unwrap();
                assert_eq!(restored.runtime.runs.last().unwrap().kind, RunKind::RoomNotification);
            }
            _ => {
                restored.chats.iter_mut().find(|chat| chat.id == child).unwrap().room = Some("general".into());
                crate::bots::command(&mut restored, &child, "on").unwrap();
                restored.collective.posts.push(
                    crate::rooms::Post {
                        room: "general".into(),
                        text: "New evidence".into(),
                        chat: None,
                        run: None,
                        key: "test-post".into(),
                        delivery: Default::default(),
                    }
                    .into(),
                );
                crate::bots::reconcile(&mut restored, |_| Ok(())).unwrap();
                assert_eq!(restored.runtime.runs.last().unwrap().kind, RunKind::BotWake);
            }
        }
        assert!(
            crate::services::direct(
                &restored.services[0],
                &restored.services[0].resource.owner.node,
                restored.runtime.runs.last().unwrap()
            ),
            "{source} follow-up must inherit the logically latest grant"
        );
    }
}

#[test]
fn late_grants_reject_foreign_services_and_roll_back_atomically() {
    let (mut state, lead, child, grandchild) = family();
    let service = late_service(&mut state, &grandchild);
    let run = state.runtime.runs[0].id().as_str().to_owned();
    let call = || MessageCall {
        chat_id: child.clone(),
        text: "Continue".into(),
        services: vec![service.clone()],
        urgent: true,
    };
    let attempt = AttemptRef {
        run: &run,
        generation: "attempt-a",
        nonce: "share",
    };
    assert!(
        handle(&mut state, &attempt, call(), |_| Ok(())).is_err(),
        "being an ancestor does not itself grant service access"
    );
    state.services[0].resource.owner.chat = lead.try_into().unwrap();
    let before = serde_json::to_vec(&state).unwrap();
    assert!(handle(&mut state, &attempt, call(), |_| Err(io::Error::other("disk full"))).is_err());
    assert_eq!(
        serde_json::to_vec(&state).unwrap(),
        before,
        "grant, message and queued turn commit together"
    );
    state.services[0].resource.owner.node = "other-node".to_owned().try_into().unwrap();
    assert!(handle(&mut state, &attempt, call(), |_| Ok(())).is_err());
    state.services[0].resource.owner.node = "node-a".to_owned().try_into().unwrap();
    state.services[0].resource.phase = Phase::Stopped(control_core::resources::StopReason::Requested);
    assert!(handle(&mut state, &attempt, call(), |_| Ok(())).is_err());
}

#[path = "tests/advisor.rs"]
mod advisor;
#[path = "tests/persistent.rs"]
mod persistent;
#[path = "tests/urgency.rs"]
mod urgency;

/// A wrong argument shape names the field and shows one valid call, which is
/// itself the fix (so the generic room-read hint is not appended).
#[test]
fn a_wrong_argument_shape_names_the_field_and_shows_a_valid_call() {
    struct Unreached;
    impl MessageOps for Unreached {
        fn message(&self, _: &AttemptRef<'_>, _: MessageCall) -> io::Result<MessageResult> {
            unreachable!("decoding fails first")
        }
    }
    let attempt = AttemptRef {
        run: "r",
        generation: "g",
        nonce: "n",
    };
    let error = |args: Value| run(&Unreached, &attempt, &args).unwrap_err().to_string();
    let unknown = error(json!({"chat_id":"c-1","message":"hi"}));
    assert!(
        unknown.contains("unknown field `message`") && unknown.contains("`text`"),
        "{unknown}"
    );
    let missing = error(json!({"text":"hi"}));
    assert!(missing.contains("missing field `chat_id`"), "{missing}");
    for shown in [unknown, missing] {
        assert!(
            shown.contains(r#"Example: control_agent_message {"chat_id":"#),
            "{shown}"
        );
        assert_eq!(
            crate::worker_tools::fixes::actionable("control_agent_message", &shown),
            shown
        );
    }
}

/// Driven by the store's stage (`execute`), a delivered message wakes the
/// dispatcher only once its checkpoint is durable, and not at all when
/// storage refuses it (nothing is queued) or fails after the release.
#[test]
fn a_staged_message_wakes_the_dispatcher_only_once_durable() {
    use crate::store::scripted::{Disk, quick, refused, stage};
    use control_journal::writer::Writer;
    use std::sync::atomic::{AtomicBool, Ordering};
    let (state, _, child, _) = family();
    let run = state.runtime.runs[0].id().as_str().to_owned();
    let store = crate::Store::new(state);
    let deliver = |nonce: &'static str| {
        let (run, child) = (run.clone(), child.clone());
        move |state: &mut State, stage: &mut crate::store::Stage<'_>| {
            let (save, mut hold) = stage.split();
            let attempt = AttemptRef {
                run: &run,
                generation: "attempt-a",
                nonce,
            };
            let call = MessageCall {
                chat_id: child,
                text: "Retry".into(),
                services: vec![],
                urgent: true,
            };
            transact(
                state,
                &attempt,
                call,
                |_| Ok(()),
                save,
                || hold(crate::application::effects::Effects::wake()),
            )
        }
    };
    let runs = |store: &crate::Store| store.read(|state| state.runtime.runs.len()).unwrap();
    let before = runs(&store);
    let refusal = store.staged_with(deliver("n1"), refused).unwrap();
    assert!(refusal.wait_with(|| panic!("nothing to wake")).unwrap().is_err());
    assert_eq!(runs(&store), before, "a refused message queues nothing");

    let writer = Writer::new(&crate::test_support::threads(), Disk::default(), quick);
    let woke = AtomicBool::new(false);
    let delivered = store
        .staged_with(deliver("n2"), stage(&writer))
        .unwrap()
        .wait_with(|| woke.store(true, Ordering::SeqCst));
    assert!(delivered.unwrap().is_ok());
    assert!(woke.load(Ordering::SeqCst), "woken once durable");

    let writer = Writer::new(&crate::test_support::threads(), Disk::failing(3), quick);
    let kept = store
        .staged_with(deliver("n3"), stage(&writer))
        .unwrap()
        .wait_with(|| panic!("the wake is forgone"));
    assert!(kept.is_err(), "the caller hears it is not saved yet");
    assert_eq!(runs(&store), before + 2, "others may have seen it, so it stays queued");
}

#[test]
fn lead_messages_tag_sender_as_lead_while_peer_and_non_root_parent_messages_stay_peer_framed() {
    let (mut state, lead, child, grandchild) = family();
    let sibling = spawned(&mut state, &lead);
    let lead_run = state.runtime.runs[0].id().as_str().to_owned();
    let lead_callsign = crate::callsigns::name(&state.chats, &lead).unwrap().into_owned();

    // Non-urgent lead DM to child: retained message + digest tagging.
    handle(
        &mut state,
        &AttemptRef {
            run: &lead_run,
            generation: "attempt-a",
            nonce: "lead-dm",
        },
        MessageCall {
            chat_id: child.clone(),
            text: "Coordinate gateway handoff with sibling".into(),
            services: vec![],
            urgent: false,
        },
        |_| Ok(()),
    )
    .unwrap();
    let lead_run_record = state.runtime.runs.last().unwrap();
    assert!(
        lead_run_record
            .objective
            .starts_with(&format!("Direction from your lead {lead}")),
        "lead objective tags sender as lead: {}",
        lead_run_record.objective
    );
    assert!(
        lead_run_record.objective.contains("Do not DM the lead back"),
        "{}",
        lead_run_record.objective
    );
    let child_msg = &state
        .chats
        .iter()
        .find(|c| c.id == child)
        .unwrap()
        .messages
        .last()
        .unwrap()
        .text;
    assert!(
        child_msg.starts_with(&format!("Message from {lead} (your lead — do not DM back")),
        "lead conversation message tags sender as lead: {child_msg}"
    );
    let (count, digest) = digest::digest(&state, &child, 0, |_| true).unwrap();
    assert_eq!(count, 1);
    assert!(
        digest.contains(&format!(
            "- {lead_callsign} [lead — do not DM back]: Coordinate gateway handoff"
        )),
        "digest resolves lead callsign and keeps no-DM tag: {digest}"
    );

    // Non-urgent lead DM to an idle non-bot child surfaces a clear hint about delayed digest vs urgent=true.
    let idle_lead_res = handle(
        &mut state,
        &AttemptRef {
            run: &lead_run,
            generation: "attempt-a",
            nonce: "lead-dm-hint",
        },
        MessageCall {
            chat_id: sibling.clone(),
            text: "Check status when ready".into(),
            services: vec![],
            urgent: false,
        },
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(idle_lead_res["queued"], false);
    assert!(
        idle_lead_res["hint"]
            .as_str()
            .is_some_and(|h| h.contains("idle") && h.contains("urgent: true")),
        "{idle_lead_res}"
    );

    // Peer-to-peer message to an idle non-bot sibling warns that retained peer messages will NOT wake it.
    let child_run = activate(&mut state, &child);
    let idle_peer_res = handle(
        &mut state,
        &AttemptRef {
            run: &child_run,
            generation: "peer-attempt",
            nonce: "peer-dm-idle-hint",
        },
        MessageCall {
            chat_id: sibling.clone(),
            text: "Finished models.js".into(),
            services: vec![],
            urgent: false,
        },
        |_| Ok(()),
    )
    .unwrap();
    assert!(
        idle_peer_res["hint"]
            .as_str()
            .is_some_and(|h| h.contains("idle") && h.contains("will NOT wake it on its own")),
        "{idle_peer_res}"
    );

    // Peer-to-peer message stays framed as ordinary peer coordination.
    let _ = &child_run;
    handle(
        &mut state,
        &AttemptRef {
            run: &child_run,
            generation: "peer-attempt",
            nonce: "peer-dm",
        },
        MessageCall {
            chat_id: sibling.clone(),
            text: "Gateway ready on east side".into(),
            services: vec![],
            urgent: true,
        },
        |_| Ok(()),
    )
    .unwrap();
    let peer_run_record = state.runtime.runs.last().unwrap();
    assert!(
        peer_run_record
            .objective
            .starts_with(&format!("Coordination from agent {child}")),
        "{}",
        peer_run_record.objective
    );
    let sibling_msg = &state
        .chats
        .iter()
        .find(|c| c.id == sibling)
        .unwrap()
        .messages
        .last()
        .unwrap()
        .text;
    assert_eq!(
        sibling_msg,
        &format!("Message from {child}\nGateway ready on east side")
    );

    // Non-root parent messaging its own child (grandchild) is NOT tagged as root lead,
    // because grandchildren are allowed to DM their non-root parent back.
    handle(
        &mut state,
        &AttemptRef {
            run: &child_run,
            generation: "peer-attempt",
            nonce: "sub-parent-dm",
        },
        MessageCall {
            chat_id: grandchild.clone(),
            text: "Check east wall".into(),
            services: vec![],
            urgent: true,
        },
        |_| Ok(()),
    )
    .unwrap();
    let grandchild_msg = &state
        .chats
        .iter()
        .find(|c| c.id == grandchild)
        .unwrap()
        .messages
        .last()
        .unwrap()
        .text;
    assert_eq!(grandchild_msg, &format!("Message from {child}\nCheck east wall"));
}

#[test]
fn lead_refusal_lists_contactable_peers_and_excludes_unreachable_chats() {
    let (mut state, lead, alice, _) = family();
    let cass = spawned(&mut state, &lead);
    state.chats.iter_mut().find(|c| c.id == cass).unwrap().title = "Build minecart rail".into();
    let cass_name = crate::callsigns::name(&state.chats, &cass).unwrap().into_owned();

    // Unreachable peers: cancelled sibling, foreign task worker, other actor, non-advisor judge.
    let stopped = spawned(&mut state, &lead);
    let stopped_idx = crate::chat::latest_task(&state, &stopped, &state.chats[0].actor).unwrap();
    state.runtime.runs[stopped_idx].status = RunStatus::Cancelled;

    let other_root = crate::chat::create(&mut state);
    let outsider = spawned(&mut state, &other_root);

    let other_actor = spawned(&mut state, &lead);
    state.chats.iter_mut().find(|c| c.id == other_actor).unwrap().actor =
        crate::chat::discord_actor("d-123-456").unwrap();

    let plain_judge = spawned(&mut state, &lead);
    let judge_idx = crate::chat::latest_task(&state, &plain_judge, &state.chats[0].actor).unwrap();
    let mut judge_persona = crate::delegation::lineage(&state.runtime.runs[judge_idx]);
    judge_persona.role = crate::delegation::Role::Judge;
    state.runtime.runs[judge_idx].persona = Some(judge_persona);

    // Approved team advisor IS contactable by members and should be listed with ", advisor".
    state.chats[0].lenses = Some(vec!["advisor".into()]);
    let advisor = spawned(&mut state, &lead);
    let advisor_idx = crate::chat::latest_task(&state, &advisor, &state.chats[0].actor).unwrap();
    let mut advisor_persona = crate::delegation::lineage(&state.runtime.runs[advisor_idx]);
    advisor_persona.role = crate::delegation::Role::Judge;
    state.runtime.runs[advisor_idx].persona = Some(advisor_persona);
    crate::bots::command(&mut state, &advisor, "on").unwrap();
    let advisor_name = crate::callsigns::name(&state.chats, &advisor).unwrap().into_owned();

    let alice_run = activate(&mut state, &alice);
    let refused = handle(
        &mut state,
        &AttemptRef {
            run: &alice_run,
            generation: "peer-attempt",
            nonce: "ping-lead",
        },
        MessageCall {
            chat_id: lead.clone(),
            text: "Can you coordinate?".into(),
            services: vec![],
            urgent: true,
        },
        |_| panic!("refused lead DM must not save"),
    )
    .unwrap_err()
    .to_string();

    assert!(refused.contains("Your lead is not a relay"), "{refused}");
    assert!(
        refused.contains(&format!("{cass} ({cass_name} — Build minecart rail)")),
        "contactable peer ID, callsign, and title should be listed: {refused}"
    );
    assert!(
        refused.contains(&format!("{advisor} ({advisor_name}, advisor)")),
        "approved team advisor should be listed: {refused}"
    );
    for excluded in [&alice, &stopped, &outsider, &other_actor, &plain_judge] {
        assert!(
            !refused.contains(excluded.as_str()),
            "unreachable chat {excluded} must not be listed: {refused}"
        );
    }
    assert!(
        refused.contains("\"revision\":<current-revision>") && refused.contains("control_room_read"),
        "refusal instructs callers to use their current revision instead of hard-coding 1: {refused}"
    );
    assert!(
        !refused.contains("\"revision\":1"),
        "refusal must not hard-code a stale revision=1: {refused}"
    );
    assert!(
        crate::worker_tools::fixes::names_fix(&refused),
        "lead refusal carries concrete callable fixes so generic design_ask hint is not appended: {refused}"
    );
    assert_eq!(
        crate::worker_tools::fixes::actionable("control_agent_message", &refused),
        refused
    );
}

#[test]
fn lead_refusal_highlights_lead_owned_open_and_blocking_room_claims() {
    let (mut state, lead, alice, _) = family();
    let cass = spawned(&mut state, &lead);
    let default_room = format!("general/{lead}");
    let eng_room = format!("engineering/{lead}");
    for chat in state.chats.iter_mut() {
        chat.room = Some(default_room.clone());
    }
    // Lead owns a blocking claim in another channel (`engineering/{lead}`) plus a working claim in `general/{lead}`.
    state.collective.claims.push(
        crate::rooms::claims::Claim {
            room: eng_room.clone(),
            key: "castle-gateway".into(),
            owner: lead.clone(),
            status: crate::rooms::claims::Status::Working,
            blocked_on: None,
            note: "Lead owns gateway".into(),
            revision: 1,
            incarnation: 1,
            abandoned: false,
            blocked_at: 0,
            advanced_at: 0,
        }
        .into(),
    );
    state.collective.claims.push(
        crate::rooms::claims::Claim {
            room: eng_room.clone(),
            key: "tower-bridge".into(),
            owner: alice.clone(),
            status: crate::rooms::claims::Status::Blocked,
            blocked_on: Some("castle-gateway".into()),
            note: "Waiting on gateway".into(),
            revision: 2,
            incarnation: 2,
            abandoned: false,
            blocked_at: 2,
            advanced_at: 0,
        }
        .into(),
    );
    state.collective.claims.push(
        crate::rooms::claims::Claim {
            room: default_room.clone(),
            key: "outer-moat".into(),
            owner: lead.clone(),
            status: crate::rooms::claims::Status::Working,
            blocked_on: None,
            note: "Secondary lead claim in default room".into(),
            revision: 3,
            incarnation: 3,
            abandoned: false,
            blocked_at: 0,
            advanced_at: 0,
        }
        .into(),
    );
    state.collective.claims.push(
        crate::rooms::claims::Claim {
            room: default_room.clone(),
            key: "finished-wall".into(),
            owner: lead.clone(),
            status: crate::rooms::claims::Status::Done,
            blocked_on: None,
            note: "Already complete".into(),
            revision: 4,
            incarnation: 4,
            abandoned: false,
            blocked_at: 0,
            advanced_at: 4,
        }
        .into(),
    );
    state.collective.claims.push(
        crate::rooms::claims::Claim {
            room: default_room.clone(),
            key: "quarry".into(),
            owner: cass,
            status: crate::rooms::claims::Status::Working,
            blocked_on: None,
            note: "Peer claim".into(),
            revision: 5,
            incarnation: 5,
            abandoned: false,
            blocked_at: 0,
            advanced_at: 0,
        }
        .into(),
    );

    let lead_messages = state.chats[0].messages.len();
    let alice_run = activate(&mut state, &alice);
    let refused = handle(
        &mut state,
        &AttemptRef {
            run: &alice_run,
            generation: "peer-attempt",
            nonce: "ping-lead-claim",
        },
        MessageCall {
            chat_id: lead,
            text: "Is castle-gateway ready?".into(),
            services: vec![],
            urgent: true,
        },
        |_| panic!("refused lead DM must not save"),
    )
    .unwrap_err()
    .to_string();

    assert_eq!(
        state.chats[0].messages.len(),
        lead_messages,
        "anti-relay invariant preserved: lead receives no DM"
    );
    assert!(refused.contains("Your lead is not a relay"), "{refused}");
    assert!(
        refused.contains(&format!("castle-gateway in {eng_room} (blocking)")),
        "lead-owned blocking claim preserves its channel room: {refused}"
    );
    assert!(
        refused.contains(&format!("outer-moat in {default_room}")),
        "second channel's lead claim also preserves its room: {refused}"
    );
    assert!(
        refused.contains(&format!(
            "\"room\":\"{eng_room}\",\"key\":\"<your-key>\",\"action\":\"update\",\"status\":\"blocked\",\"blocked_on\":\"castle-gateway\",\"revision\":<current-revision>"
        )),
        "suggested control_room_claim preserves room and uses <current-revision>: {refused}"
    );
    assert!(
        !refused.contains("\"revision\":1"),
        "refusal must not hard-code a stale revision=1: {refused}"
    );
    assert!(refused.contains("control_room_read"), "{refused}");
    assert!(
        crate::worker_tools::fixes::names_fix(&refused),
        "lead-claim refusal carries concrete callable fixes: {refused}"
    );
    assert!(!refused.contains("finished-wall"), "done claims omitted: {refused}");
    assert!(!refused.contains("quarry"), "peer-owned claims omitted: {refused}");
}
