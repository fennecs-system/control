//! Agent messages wake nobody unless urgent. Retained messages ride with the
//! recipient's next wake as an unread digest, and an unattended recipient gets
//! that digest within the node's bound instead of being starved.
use super::*;
use crate::runtime::RunStatus;

const STATUS: &str = "Verified 090 deposited 5 oak logs in the shared chest";

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}
fn send(state: &mut State, run: &str, generation: &str, nonce: &str, chat: &str, text: &str, urgent: bool) -> Value {
    handle(
        state,
        &AttemptRef { run, generation, nonce },
        MessageCall {
            chat_id: chat.into(),
            text: text.into(),
            services: vec![],
            urgent,
        },
        |_| Ok(()),
    )
    .unwrap()
}
fn queued(state: &State) -> usize {
    state
        .runtime
        .runs
        .iter()
        .filter(|run| run.status == RunStatus::Queued)
        .count()
}
fn wakes<'a>(state: &'a State, chat: &str) -> Vec<&'a crate::runtime::Run> {
    state
        .runtime
        .runs
        .iter()
        .filter(|run| run.bot_turn.is_some() && run.chat_id.as_deref() == Some(chat))
        .collect()
}
/// Alice (running) and Cass (an approved, idle persistent bot) under one lead.
fn bot_peer() -> (State, String, String) {
    let (mut state, lead, alice, _) = family();
    let cass = spawned(&mut state, &lead);
    state.runtime.runs[0].status = RunStatus::Completed;
    let alice_run = activate(&mut state, &alice);
    for chat in &mut state.chats {
        chat.room = Some(format!("general/{lead}"));
    }
    crate::bots::command(&mut state, &cass, "on").unwrap();
    (state, alice_run, cass)
}

#[test]
fn only_urgent_messages_wake_and_only_where_they_could_before() {
    // A descendant that is not a bot: retained unless urgent.
    let (mut state, lead, child, _) = family();
    let lead_run = state.runtime.runs[0].id().as_str().to_owned();
    let quiet = send(&mut state, &lead_run, "attempt-a", "quiet", &child, STATUS, false);
    assert_eq!(
        (
            quiet["queued"].as_bool(),
            quiet["retained"].as_bool(),
            quiet.get("urgent")
        ),
        (Some(false), Some(true), None)
    );
    let record = state.runtime.runs.last().unwrap();
    assert_eq!(
        (record.status.as_str(), record.source.as_str()),
        ("completed", "agent-message")
    );
    assert!(record.attempts.is_empty());
    assert_eq!(queued(&state), 0, "a status update queues no turn");
    let loud = send(
        &mut state,
        &lead_run,
        "attempt-a",
        "loud",
        &child,
        "Stop: the chest moved",
        true,
    );
    assert_eq!(
        (loud["queued"].as_bool(), loud["urgent"].as_bool()),
        (Some(true), Some(true))
    );
    assert_eq!(
        queued(&state),
        1,
        "an urgent message to a descendant queues its follow-up"
    );
    let _ = lead;

    // A sibling that is not a bot is never woken by a peer, urgent or not.
    let (mut state, lead, alice, _) = family();
    let cass = spawned(&mut state, &lead);
    state.runtime.runs[0].status = RunStatus::Completed;
    let alice_run = activate(&mut state, &alice);
    for (nonce, urgent) in [("a", false), ("b", true)] {
        let sent = send(&mut state, &alice_run, "peer-attempt", nonce, &cass, STATUS, urgent);
        assert_eq!(sent["retained"], true);
    }
    crate::bots::reconcile_at_ms(&mut state, now() + 3_600_000).unwrap();
    assert_eq!(queued(&state), 0, "peers cannot grant an idle non-bot a turn");

    // A persistent bot: non-urgent stays asleep, urgent wakes.
    let (mut state, alice_run, cass) = bot_peer();
    send(&mut state, &alice_run, "peer-attempt", "status", &cass, STATUS, false);
    let start = now();
    crate::bots::reconcile_at_ms(&mut state, start).unwrap();
    crate::bots::reconcile_at_ms(&mut state, start + 31_000).unwrap();
    assert!(wakes(&state, &cass).is_empty(), "a status record does not wake a bot");
    send(
        &mut state,
        &alice_run,
        "peer-attempt",
        "request",
        &cass,
        "Please smelt the ore now",
        true,
    );
    crate::bots::reconcile_at_ms(&mut state, start + 32_000).unwrap();
    let woken = wakes(&state, &cass);
    assert_eq!(woken.len(), 1, "an urgent request wakes the bot");
    let objective = woken[0].objective.as_str();
    assert!(
        objective.contains("Unread agent messages (2;"),
        "the wake carries both as a digest: {objective}"
    );
    assert!(objective.contains(STATUS) && objective.contains("(urgent): Please smelt"));
}

#[test]
fn a_sleeping_bot_gets_retained_messages_within_the_digest_bound() {
    let (mut state, alice_run, cass) = bot_peer();
    state.runtime.execution.peer_digest_seconds = 60;
    send(&mut state, &alice_run, "peer-attempt", "status", &cass, STATUS, false);
    let start = now();
    crate::bots::reconcile_at_ms(&mut state, start).unwrap();
    crate::bots::reconcile_at_ms(&mut state, start + 59_000).unwrap();
    assert!(wakes(&state, &cass).is_empty());
    crate::bots::reconcile_at_ms(&mut state, start + 60_000).unwrap();
    let woken = wakes(&state, &cass);
    assert_eq!(woken.len(), 1, "the bound delivers the digest");
    assert!(woken[0].objective.contains("Unread agent messages (1;") && woken[0].objective.contains(STATUS));
}

#[test]
fn an_unattended_descendant_gets_one_digest_turn_after_the_bound() {
    let (mut state, lead, child, _) = family();
    state.runtime.execution.peer_digest_seconds = 30;
    let lead_run = state.runtime.runs[0].id().as_str().to_owned();
    for (nonce, text) in [("one", STATUS), ("two", "Second update: furnace is lit")] {
        send(&mut state, &lead_run, "attempt-a", nonce, &child, text, false);
    }
    let sent = now();
    crate::bots::reconcile_at_ms(&mut state, sent).unwrap();
    assert_eq!(queued(&state), 0, "within the bound nothing is queued");

    // A failed checkpoint leaves the digest pending and the state unchanged.
    let before = serde_json::to_vec(&state).unwrap();
    let mut save = |_: &mut State| Err(std::io::Error::other("disk full"));
    let due = sent + 31_000;
    assert!(crate::agent_message::digest::reconcile(&mut state, due, &mut save, |_| panic!("early wake")).is_err());
    assert_eq!(serde_json::to_vec(&state).unwrap(), before);

    let store = crate::Store::new(state);
    let staged = store
        .staged_with(
            |state, stage| {
                let (mut save, hold) = stage.split();
                crate::agent_message::digest::reconcile(state, due, &mut save, hold)
            },
            crate::store::scripted::durable,
        )
        .unwrap();
    let mut woke = false;
    staged.wait_with(|| woke = true).unwrap().unwrap();
    assert!(woke);
    let mut state = store.into_state().unwrap();
    let digest = state
        .runtime
        .runs
        .iter()
        .filter(|run| run.source == "agent-digest")
        .collect::<Vec<_>>();
    assert_eq!(digest.len(), 1, "one coalesced turn, not one per message");
    let run = digest[0];
    assert_eq!(
        (run.status.as_str(), run.kind, run.chat_id.as_deref()),
        ("queued", RunKind::AgentMessage, Some(child.as_str()))
    );
    assert!(
        run.objective.contains("(2 message(s)")
            && run.objective.contains(STATUS)
            && run.objective.contains("furnace is lit")
    );
    crate::bots::reconcile_at_ms(&mut state, sent + 3_600_000).unwrap();
    assert_eq!(
        state
            .runtime
            .runs
            .iter()
            .filter(|run| run.source == "agent-digest")
            .count(),
        1,
        "delivered once"
    );
    assert!(
        state.agent_messages.iter().all(|sent| !sent.digest),
        "delivered messages leave the overdue scan"
    );

    // Any other turn of the recipient takes the messages instead.
    let (mut state, _, child, _) = family();
    state.runtime.execution.peer_digest_seconds = 30;
    let lead_run = state.runtime.runs[0].id().as_str().to_owned();
    send(&mut state, &lead_run, "attempt-a", "one", &child, STATUS, false);
    crate::chat::send(&mut state, &child, "Operator steering", "test").unwrap();
    assert_eq!(queued(&state), 1, "operator input always queues its own turn");
    state.runtime.runs.last_mut().unwrap().status = RunStatus::Completed;
    crate::bots::reconcile_at_ms(&mut state, now() + 3_600_000).unwrap();
    assert_eq!(queued(&state), 0, "the operator's turn already carried the message");
    assert!(
        state.agent_messages.iter().all(|sent| !sent.digest),
        "a message another turn took is retired"
    );
    let _ = lead;
}

#[test]
fn digests_are_bounded_and_count_what_they_omit() {
    let (mut state, alice_run, cass) = bot_peer();
    let long = "x".repeat(1_900);
    for index in 0..20 {
        send(
            &mut state,
            &alice_run,
            "peer-attempt",
            &format!("n{index}"),
            &cass,
            &format!("{index} {long}"),
            false,
        );
    }
    send(
        &mut state,
        &alice_run,
        "peer-attempt",
        "urgent",
        &cass,
        "Need the key now",
        true,
    );
    crate::bots::reconcile_at_ms(&mut state, now()).unwrap();
    let woken = wakes(&state, &cass);
    assert_eq!(woken.len(), 1);
    let objective = woken[0].objective.as_str();
    let digest = &objective[objective.find("Unread agent messages").unwrap()..];
    assert!(digest.starts_with("Unread agent messages (21;"));
    assert_eq!(
        digest.lines().filter(|line| line.starts_with("- ")).count(),
        9,
        "eight quotes and a remainder line"
    );
    assert!(digest.contains("- and 13 more"));
    assert!(digest.len() < 2_048, "digest stays compact: {} bytes", digest.len());
    assert!(
        digest.contains("(urgent): Need the key now"),
        "urgent messages are quoted first"
    );
    assert!(
        digest.contains(": 19 x") && !digest.contains(": 0 x"),
        "then the newest; the oldest are counted"
    );
}

/// A message sent while its recipient's turn runs reaches that turn's next
/// request once; the turn it queued is then settled instead of starting on
/// stale input, also after a restart in between.
#[test]
fn a_message_delivered_into_a_running_turn_does_not_also_start_one() {
    let (mut state, _, child, _) = family();
    let lead_run = state.runtime.runs[0].id().as_str().to_owned();
    let index = crate::chat::latest_task(&state, &child, &state.chats[0].actor).unwrap();
    state.runtime.runs[index].status = RunStatus::Queued;
    let admitted = crate::worker::checkpoint_next(&mut state, |_| Ok(())).unwrap();
    let child_run = state.runtime.runs[admitted].id().as_str().to_owned();
    send(
        &mut state,
        &lead_run,
        "attempt-a",
        "loud",
        &child,
        "Stop: the chest moved",
        true,
    );
    assert_eq!(queued(&state), 1, "queued in case the turn ends first");
    let block = crate::turn_context::inbox(&mut state, &child_run, |_| Ok(())).unwrap();
    assert_eq!(block.matches("Stop: the chest moved").count(), 1, "{block}");
    assert!(
        crate::turn_context::inbox(&mut state, &child_run, |_| Ok(())).is_none(),
        "exactly once"
    );
    let mut state: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    crate::bots::reconcile_at_ms(&mut state, now()).unwrap();
    assert_eq!(queued(&state), 0, "already delivered: no second turn");
    let settled = state.runtime.runs.last().unwrap();
    assert_eq!((settled.status.as_str(), settled.attempts.len()), ("completed", 0));
    // After the turn ends, an undelivered urgent message still starts one.
    state.runtime.runs.get_mut(&child_run).unwrap().status = RunStatus::Completed;
    send(
        &mut state,
        &lead_run,
        "attempt-a",
        "later",
        &child,
        "Now the gate",
        true,
    );
    crate::bots::reconcile_at_ms(&mut state, now()).unwrap();
    assert_eq!(queued(&state), 1);
}

/// Puts `chat` into a published `Disposition::Wait { topics }` handoff on its
/// latest completed run so `bots::reconcile_at_ms` installs the wait in the
/// supervisor.
fn park_waiting_on(state: &mut State, chat: &str, topics: Vec<String>) {
    use control_context::{
        turn_mailbox::{Disposition, WorkingState},
        working_state::Payload,
    };
    let index = crate::chat::latest_task(state, chat, &state.chats[0].actor).unwrap();
    let run_id = state.runtime.runs[index].id().as_str().to_owned();
    let session = state.chats.iter_mut().find(|session| session.id == chat).unwrap();
    session.workspace = Some("published".into());
    let revision = session
        .continuity
        .as_ref()
        .and_then(|c| c.working.as_ref())
        .map_or(1, |w| w.revision + 1);
    session.continuity = Some(Box::new(crate::turn_context::Managed {
        working: Some(WorkingState {
            revision,
            run: run_id,
            generation: "attempt-wait".into(),
            checkpoint: "published".into(),
            payload: Payload {
                subgoal: "Wait for dependency".into(),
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
fn non_urgent_dm_to_waiting_bot_reports_wait_topics_and_urgent_breaks_through() {
    // Reproduces the benchmark deadlock: worker Cass waits on a claim held by
    // the lead; lead sends non-urgent DMs, gets structured waiting feedback,
    // and then wakes Cass with urgent=true.
    let (mut state, lead, child, _) = family();
    let lead_run = state.runtime.runs[0].id().as_str().to_owned();
    for chat in &mut state.chats {
        chat.room = Some(format!("general/{lead}"));
    }
    crate::bots::command(&mut state, &child, "on").unwrap();
    let (claimed, _) = crate::rooms::claims::call(
        &mut state,
        &lead,
        &format!("general/{lead}"),
        &json!({"key": "castle-gateway", "action": "acquire"}),
    )
    .unwrap();
    let rev = claimed["claim"]["revision"].as_u64().unwrap();
    let claim_topic = crate::rooms::claims::wait_topic(&state, &child, "general/castle-gateway").unwrap();
    assert_eq!(claim_topic, format!("claim:general/{lead}/castle-gateway#{rev}"));

    park_waiting_on(&mut state, &child, vec![claim_topic.clone()]);
    let t0 = now();
    crate::bots::reconcile_at_ms(&mut state, t0).unwrap();
    assert!(wakes(&state, &child).is_empty());

    // Non-urgent DM from lead is retained and reports structured Wait feedback.
    let deferred = send(
        &mut state,
        &lead_run,
        "attempt-a",
        "quiet-1",
        &child,
        "Gateway is running, please resume",
        false,
    );
    assert_eq!(
        (
            deferred["queued"].as_bool(),
            deferred["retained"].as_bool(),
            deferred.get("urgent")
        ),
        (Some(false), Some(true), None)
    );
    assert_eq!(deferred["recipient_waiting_on"], json!([claim_topic]));
    let hint = deferred["hint"].as_str().expect("waiting hint");
    assert!(
        hint.contains(&claim_topic) && hint.contains("urgent: true"),
        "actionable hint names topic and urgent: true: {hint}"
    );
    // Idempotent retry returns the same structured feedback.
    assert_eq!(
        send(
            &mut state,
            &lead_run,
            "attempt-a",
            "quiet-1",
            &child,
            "Gateway is running, please resume",
            false,
        ),
        deferred
    );

    // Even past the digest bound, the non-urgent DM does not wake a selective Wait.
    crate::bots::reconcile_at_ms(&mut state, t0 + 3_600_000).unwrap();
    assert!(
        wakes(&state, &child).is_empty(),
        "non-urgent DM retains selective Wait semantics"
    );

    // Urgent DM breaks through Wait { topics } and wakes the recipient cleanly.
    let urgent = send(
        &mut state,
        &lead_run,
        "attempt-a",
        "wake-1",
        &child,
        "Gateway is live — resume now",
        true,
    );
    assert_eq!(
        (
            urgent["queued"].as_bool(),
            urgent["retained"].as_bool(),
            urgent["urgent"].as_bool(),
            urgent.get("recipient_waiting_on"),
            urgent.get("hint"),
        ),
        (Some(false), Some(true), Some(true), None, None)
    );
    crate::bots::reconcile_at_ms(&mut state, t0 + 3_600_001).unwrap();
    let woken = wakes(&state, &child);
    assert_eq!(woken.len(), 1, "urgent=true breaks through Wait and wakes the bot");
    let objective = woken[0].objective.as_str();
    assert!(
        objective.contains("Unread agent messages (2;")
            && objective.contains("(urgent): Gateway is live — resume now")
            && objective.contains("Gateway is running, please resume"),
        "wake carries both urgent and earlier retained messages: {objective}"
    );

    // While the woken turn is queued/active, non-urgent DMs carry no Wait hint.
    let while_active = send(&mut state, &lead_run, "attempt-a", "quiet-2", &child, STATUS, false);
    assert_eq!(
        (while_active.get("recipient_waiting_on"), while_active.get("hint")),
        (None, None)
    );
}

#[test]
fn peer_urgent_dm_wakes_waiting_bot_while_respecting_pause_conversation_wait_and_scope() {
    let (mut state, alice_run, cass) = bot_peer();
    let lead = state.chats[0].id.clone();
    let (claimed, _) = crate::rooms::claims::call(
        &mut state,
        &lead,
        &format!("general/{lead}"),
        &json!({"key": "castle-gateway", "action": "acquire"}),
    )
    .unwrap();
    let rev = claimed["claim"]["revision"].as_u64().unwrap();
    let claim_topic = crate::rooms::claims::wait_topic(&state, &cass, "general/castle-gateway").unwrap();
    assert_eq!(claim_topic, format!("claim:general/{lead}/castle-gateway#{rev}"));

    // Even before reconcile installs the wait in the supervisor, an unreconciled
    // published Wait handoff still surfaces structured waiting feedback.
    park_waiting_on(&mut state, &cass, vec![claim_topic.clone()]);
    let early = send(
        &mut state,
        &alice_run,
        "peer-attempt",
        "early",
        &cass,
        "Checking in",
        false,
    );
    assert_eq!(early["recipient_waiting_on"], json!([claim_topic]));
    assert!(early["hint"].as_str().is_some_and(|h| h.contains("urgent: true")));

    let t0 = now();
    crate::bots::reconcile_at_ms(&mut state, t0).unwrap();
    assert!(wakes(&state, &cass).is_empty());

    // Authorization/scope checks remain intact: an outsider cannot wake Cass even with urgent=true.
    let outsider_root = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &outsider_root, "Unrelated task", "test").unwrap();
    let outsider_run = activate(&mut state, &outsider_root);
    let refused = handle(
        &mut state,
        &AttemptRef {
            run: &outsider_run,
            generation: "peer-attempt",
            nonce: "outsider",
        },
        MessageCall {
            chat_id: cass.clone(),
            text: "Wake up".into(),
            services: vec![],
            urgent: true,
        },
        |_| panic!("unauthorized urgent message must not save"),
    );
    assert!(refused.is_err());
    crate::bots::reconcile_at_ms(&mut state, t0 + 1_000).unwrap();
    assert!(wakes(&state, &cass).is_empty(), "rejected call cannot release Wait");

    // Pause is still respected even when urgent=true arrives on a waiting bot.
    crate::bots::command(&mut state, &cass, "pause").unwrap();
    let while_paused = send(
        &mut state,
        &alice_run,
        "peer-attempt",
        "paused-quiet",
        &cass,
        STATUS,
        false,
    );
    assert_eq!(
        (while_paused.get("recipient_waiting_on"), while_paused.get("hint")),
        (None, None),
        "paused bot does not emit a Wait hint suggesting urgent: true will wake it"
    );
    send(
        &mut state,
        &alice_run,
        "peer-attempt",
        "paused-urgent",
        &cass,
        "Need help once resumed",
        true,
    );
    crate::bots::reconcile_at_ms(&mut state, t0 + 2_000).unwrap();
    assert!(wakes(&state, &cass).is_empty(), "paused bot stays asleep");

    // Resume clears pause and lets the pending urgent message wake Cass.
    crate::bots::command(&mut state, &cass, "resume").unwrap();
    crate::bots::reconcile_at_ms(&mut state, t0 + 3_000).unwrap();
    assert_eq!(wakes(&state, &cass).len(), 1);

    // Finish that turn and test open wait (`topics: []`) vs conversation wait.
    let woken_id = wakes(&state, &cass)[0].id().as_str().to_owned();
    state.runtime.runs.get_mut(&woken_id).unwrap().status = RunStatus::Completed;
    park_waiting_on(&mut state, &cass, vec![]);
    crate::bots::reconcile_at_ms(&mut state, t0 + 40_000).unwrap();

    let open_wait = send(
        &mut state,
        &alice_run,
        "peer-attempt",
        "open-quiet",
        &cass,
        "FYI update",
        false,
    );
    assert_eq!(open_wait["recipient_waiting_on"], json!([]));
    assert!(
        open_wait["hint"]
            .as_str()
            .is_some_and(|h| h.contains("open wait") && h.contains("urgent: true")),
        "open wait hint: {open_wait}"
    );
    send(
        &mut state,
        &alice_run,
        "peer-attempt",
        "open-urgent",
        &cass,
        "Act now",
        true,
    );
    crate::bots::reconcile_at_ms(&mut state, t0 + 41_000).unwrap();
    assert_eq!(wakes(&state, &cass).len(), 2, "urgent wakes open wait");

    // A wait that explicitly selected its own conversation wakes on non-urgent DMs,
    // so no Wait warning/hint is emitted.
    let second_id = wakes(&state, &cass)[1].id().as_str().to_owned();
    state.runtime.runs.get_mut(&second_id).unwrap().status = RunStatus::Completed;
    park_waiting_on(&mut state, &cass, vec![format!("conversation:{cass}")]);
    crate::bots::reconcile_at_ms(&mut state, t0 + 80_000).unwrap();

    let conv_wait = send(
        &mut state,
        &alice_run,
        "peer-attempt",
        "conv-quiet",
        &cass,
        "Here is the update you waited on",
        false,
    );
    assert_eq!(
        (conv_wait.get("recipient_waiting_on"), conv_wait.get("hint")),
        (None, None),
        "conversation wait wakes on non-urgent DM without warning"
    );
    crate::bots::reconcile_at_ms(&mut state, t0 + 81_000).unwrap();
    assert_eq!(
        wakes(&state, &cass).len(),
        3,
        "conversation wait wakes on non-urgent DM"
    );
}

#[test]
fn idempotent_retry_preserves_original_wait_feedback_after_recipient_wakes_or_changes_wait() {
    let (mut state, alice_run, cass) = bot_peer();
    let lead = state.chats[0].id.clone();
    let (claimed, _) = crate::rooms::claims::call(
        &mut state,
        &lead,
        &format!("general/{lead}"),
        &json!({"key": "castle-gateway", "action": "acquire"}),
    )
    .unwrap();
    let rev = claimed["claim"]["revision"].as_u64().unwrap();
    let claim_topic = crate::rooms::claims::wait_topic(&state, &cass, "general/castle-gateway").unwrap();
    assert_eq!(claim_topic, format!("claim:general/{lead}/castle-gateway#{rev}"));

    park_waiting_on(&mut state, &cass, vec![claim_topic.clone()]);
    let t0 = now();
    crate::bots::reconcile_at_ms(&mut state, t0).unwrap();

    let first = send(
        &mut state,
        &alice_run,
        "peer-attempt",
        "stable-1",
        &cass,
        "Gateway update",
        false,
    );
    assert_eq!(first["recipient_waiting_on"], json!([claim_topic]));
    assert!(first["hint"].as_str().is_some_and(|h| h.contains("urgent: true")));

    let retry = |state: &mut State| {
        handle(
            state,
            &AttemptRef {
                run: &alice_run,
                generation: "peer-attempt",
                nonce: "stable-1",
            },
            MessageCall {
                chat_id: cass.clone(),
                text: "Gateway update".into(),
                services: vec![],
                urgent: false,
            },
            |_| panic!("idempotent retry must not save"),
        )
        .unwrap()
    };

    // Wake the recipient: retrying the original request still returns the exact original feedback.
    send(&mut state, &alice_run, "peer-attempt", "wake", &cass, "Wake now", true);
    crate::bots::reconcile_at_ms(&mut state, t0 + 1_000).unwrap();
    assert_eq!(wakes(&state, &cass).len(), 1);
    assert_eq!(retry(&mut state), first, "retry after wake keeps original feedback");

    // Change the recipient's Wait topics to an open wait, then pause it, then survive serialization.
    let woken_id = wakes(&state, &cass)[0].id().as_str().to_owned();
    state.runtime.runs.get_mut(&woken_id).unwrap().status = RunStatus::Completed;
    park_waiting_on(&mut state, &cass, vec![]);
    crate::bots::reconcile_at_ms(&mut state, t0 + 40_000).unwrap();
    assert_eq!(
        retry(&mut state),
        first,
        "retry after Wait topics change keeps original feedback"
    );

    crate::bots::command(&mut state, &cass, "pause").unwrap();
    assert_eq!(retry(&mut state), first, "retry after pause keeps original feedback");

    let mut restored: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    assert_eq!(
        retry(&mut restored),
        first,
        "retry after checkpoint restore keeps original feedback"
    );

    // Legacy Sent receipts without `recipient_waiting_on` deserialize cleanly.
    let legacy: Sent = serde_json::from_value(json!({
        "key": "r/g/n",
        "origin": "r",
        "chat": cass,
        "run": "r2",
        "peer_cursor": 1
    }))
    .unwrap();
    assert_eq!(legacy.recipient_waiting_on, None);
    let legacy_result = MessageResult::from(&legacy);
    assert_eq!((legacy_result.recipient_waiting_on, legacy_result.hint), (None, None));
}

#[test]
fn unreconciled_wait_ignored_by_reconciler_reports_no_waiting_feedback() {
    // Case A: checkpoint does not match the chat's workspace head.
    let (mut state, alice_run, cass) = bot_peer();
    let lead = state.chats[0].id.clone();
    let (claimed, _) = crate::rooms::claims::call(
        &mut state,
        &lead,
        &format!("general/{lead}"),
        &json!({"key": "castle-gateway", "action": "acquire"}),
    )
    .unwrap();
    let rev = claimed["claim"]["revision"].as_u64().unwrap();
    let claim_topic = crate::rooms::claims::wait_topic(&state, &cass, "general/castle-gateway").unwrap();
    assert_eq!(claim_topic, format!("claim:general/{lead}/castle-gateway#{rev}"));

    park_waiting_on(&mut state, &cass, vec![claim_topic.clone()]);
    state
        .chats
        .iter_mut()
        .find(|session| session.id == cass)
        .unwrap()
        .workspace = Some("newer-head".into());
    let stale_checkpoint = send(
        &mut state,
        &alice_run,
        "peer-attempt",
        "stale-head",
        &cass,
        STATUS,
        false,
    );
    assert_eq!(
        (
            stale_checkpoint.get("recipient_waiting_on"),
            stale_checkpoint.get("hint")
        ),
        (None, None),
        "mismatched checkpoint head is ignored by reconciler and must not report Wait"
    );
    crate::bots::reconcile_at_ms(&mut state, now()).unwrap();
    assert_eq!(
        state
            .bots
            .supervisor()
            .waiting_topics(&control_bot::BotId(cass.clone())),
        None,
        "reconciler indeed ignored the mismatched checkpoint handoff"
    );

    // Case B: a later unprocessed instruction run supersedes the unreconciled Wait disposition.
    let (mut state, alice_run, cass) = bot_peer();
    let lead = state.chats[0].id.clone();
    crate::rooms::claims::call(
        &mut state,
        &lead,
        &format!("general/{lead}"),
        &json!({"key": "castle-gateway", "action": "acquire"}),
    )
    .unwrap();
    let claim_topic = crate::rooms::claims::wait_topic(&state, &cass, "general/castle-gateway").unwrap();

    park_waiting_on(&mut state, &cass, vec![claim_topic]);
    // Operator sends a newer instruction turn that completes without being in `working.processed`.
    crate::chat::send(&mut state, &cass, "New operator instruction", "test").unwrap();
    state.runtime.runs.last_mut().unwrap().status = RunStatus::Completed;

    let superseded = send(
        &mut state,
        &alice_run,
        "peer-attempt",
        "superseded",
        &cass,
        STATUS,
        false,
    );
    assert_eq!(
        (superseded.get("recipient_waiting_on"), superseded.get("hint")),
        (None, None),
        "superseded Wait handoff is ignored by reconciler and must not report Wait"
    );
    crate::bots::reconcile_at_ms(&mut state, now()).unwrap();
    assert_eq!(
        state.bots.supervisor().waiting_topics(&control_bot::BotId(cass)),
        None,
        "reconciler indeed ignored the superseded Wait disposition"
    );
}

#[test]
fn unreconciled_wait_overridden_by_active_goal_reports_no_waiting_feedback() {
    let (mut state, alice_run, cass) = bot_peer();
    let lead = state.chats[0].id.clone();
    crate::rooms::claims::call(
        &mut state,
        &lead,
        &format!("general/{lead}"),
        &json!({"key": "castle-gateway", "action": "acquire"}),
    )
    .unwrap();
    let claim_topic = crate::rooms::claims::wait_topic(&state, &cass, "general/castle-gateway").unwrap();

    // Active unmet goal on Cass whose latest turn made tool-call progress:
    // reconciliation will override Disposition::Wait with Steer::Continue.
    crate::observe::seed(&mut state.observations, &cass, Some("{\"stone_placed\":7}"));
    crate::chat::send(&mut state, &cass, "/goal stone_placed >= 300", "test").unwrap();
    let cass_index = crate::chat::latest_task(&state, &cass, &state.chats[0].actor).unwrap();
    state.runtime.runs[cass_index].attempts.push(crate::usage::Attempt {
        tool_calls: crate::goal::ToolCalls(2),
        ..Default::default()
    });
    park_waiting_on(&mut state, &cass, vec![claim_topic]);

    let quiet = send(
        &mut state,
        &alice_run,
        "peer-attempt",
        "goal-override",
        &cass,
        STATUS,
        false,
    );
    assert_eq!(
        (quiet.get("recipient_waiting_on"), quiet.get("hint")),
        (None, None),
        "active goal overriding Wait with Continue must not emit recipient_waiting_on: {quiet}"
    );
    assert_eq!(
        state.agent_messages.last().unwrap().recipient_waiting_on,
        None,
        "persisted receipt must not record stale waiting feedback"
    );

    // Reconciliation indeed continues Cass under the goal rather than installing Wait.
    crate::bots::reconcile_at_ms(&mut state, now()).unwrap();
    assert_eq!(
        state
            .bots
            .supervisor()
            .waiting_topics(&control_bot::BotId(cass.clone())),
        None
    );
    assert_eq!(wakes(&state, &cass).len(), 1, "active goal continued the bot");
}
