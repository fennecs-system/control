use super::*;
use crate::runtime::RunStatus;
use crate::{
    backend::Backend,
    identity::{Action, Actor},
    usage::Attempt,
};
fn reconcile(state: &mut State, save: impl FnMut(&mut State) -> std::io::Result<()>) -> Result<(), &'static str> {
    super::reconcile(state, save)
}
pub(super) fn active() -> (State, String) {
    let mut s = State::default();
    let chat = chat::create(&mut s);
    s.runtime
        .enqueue_for(
            "Build a page".into(),
            RunKind::Chat,
            "web",
            Actor::LocalOperator,
            Action::Task,
        )
        .unwrap();
    let run = s.runtime.runs.last_mut().unwrap();
    run.chat_id = Some(chat);
    run.status = RunStatus::Running;
    run.target.backend = Backend::Codex;
    run.target.model = Some("captured-model".into());
    run.attempts.push(Attempt {
        workspace_id: Some("parent-attempt".into()),
        parent_artifact: Some("immutable-baseline".into()),
        ..Default::default()
    });
    let id = run.id().as_str().to_owned();
    (s, id)
}
pub(super) fn input(n: usize) -> Input {
    Input {
        objectives: (0..n).map(|n| format!("Inspect page {n}")).collect(),
        model: None,
        role: None,
        persona: None,
        lenses: None,
        ephemeral: false,
    }
}
#[test]
fn configured_override_is_captured_for_the_batch_and_bad_override_creates_nothing() {
    let (mut state, id) = active();
    state
        .runtime
        .models
        .push(crate::providers::Model::captured(Backend::Claude, "reviewer".into()));
    let mut task = input(2);
    task.model = Some("claude:reviewer".into());
    request(&mut state, &id, "parent-attempt", "choice", task.clone(), |_| Ok(())).unwrap();
    assert!(
        state
            .runtime
            .runs
            .range(1..)
            .unwrap()
            .all(|run| run.target.backend == Backend::Claude && run.target.model.as_deref() == Some("reviewer"))
    );
    assert!(
        state.chats[1..]
            .iter()
            .all(|chat| chat.model.as_ref().unwrap().backend == Backend::Claude)
    );
    task.model = None;
    assert!(
        request(&mut state, &id, "parent-attempt", "choice", task, |_| panic!(
            "changed retry"
        ))
        .is_err()
    );
    let (mut state, id) = active();
    let mut task = input(1);
    task.model = Some("missing".into());
    let before = serde_json::to_vec(&state).unwrap();
    assert!(
        request(&mut state, &id, "parent-attempt", "bad", task, |_| panic!(
            "invalid selection"
        ))
        .is_err()
    );
    assert_eq!(serde_json::to_vec(&state).unwrap(), before);
}
#[test]
fn batch_is_nonblocking_isolated_deduplicated_and_available_after_restore() {
    let (mut s, id) = active();
    let first = request(&mut s, &id, "parent-attempt", "nonce", input(3), |_| Ok(())).unwrap();
    assert_eq!(s.runtime.runs[0].status, RunStatus::Running);
    assert!(!delegation::pausing(&s.runtime.runs[0]));
    assert_eq!(s.runtime.runs.len(), 4);
    assert_eq!(s.chats.len(), 4);
    for child in s.runtime.runs.range(1..).unwrap() {
        assert_eq!(child.status, RunStatus::Queued);
        assert_eq!(child.target.model.as_deref(), Some("captured-model"));
        assert_eq!(child.target.backend, Backend::Codex);
        assert_eq!(child.persona.as_ref().unwrap().parent.as_deref(), Some(id.as_str()));
        let chat = s.chats.iter().find(|c| Some(&c.id) == child.chat_id.as_ref()).unwrap();
        assert_eq!(chat.workspace.as_deref(), Some("immutable-baseline"));
        assert_eq!(chat.parent_chat, s.runtime.runs[0].chat_id);
        let status = crate::delegated_results::execute(
            crate::delegated_results::prepare(&s, &id, json!({"child":child.id(),"section":"status"})).unwrap(),
        )
        .unwrap();
        assert_eq!(status["status"], "queued");
    }
    let mut restored: State = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
    assert_eq!(
        first,
        request(&mut restored, &id, "parent-attempt", "nonce", input(3), |_| panic!(
            "No second admission save"
        ))
        .unwrap()
    );
    assert!(request(&mut restored, &id, "parent-attempt", "nonce", input(2), |_| Ok(())).is_err());
    assert_eq!(restored.runtime.runs.len(), 4);
    // A later human turn in the same chat can inspect the durable receipt.
    restored.runtime.runs[0].status = RunStatus::Completed;
    let parent_chat = restored.runtime.runs[0].chat_id.clone();
    restored
        .runtime
        .enqueue_for(
            "Check the agents".into(),
            RunKind::Chat,
            "web",
            Actor::LocalOperator,
            Action::Task,
        )
        .unwrap();
    let next = restored.runtime.runs.last_mut().unwrap();
    next.chat_id = parent_chat;
    next.status = RunStatus::Running;
    let next_id = next.id().as_str().to_owned();
    assert!(
        crate::delegated_results::prepare(
            &restored,
            &next_id,
            json!({"child":restored.runtime.runs[1].id(),"section":"status"})
        )
        .is_ok()
    );
    restored.runtime.runs[1].status = RunStatus::Running;
    assert!(
        crate::delegated_results::prepare(
            &restored,
            restored.runtime.runs[1].id(),
            json!({"child":restored.runtime.runs[2].id(),"section":"status"})
        )
        .is_err()
    );
}
#[test]
fn failed_save_rolls_back_and_full_queue_retains_backlog() {
    let (mut s, id) = active();
    let original = serde_json::to_vec(&s).unwrap();
    assert!(
        request(&mut s, &id, "parent-attempt", "nonce", input(3), |_| Err(
            std::io::Error::other("disk full")
        ))
        .is_err()
    );
    assert_eq!(serde_json::to_vec(&s).unwrap(), original);
    for _ in 0..30 {
        s.runtime
            .enqueue_for(
                "Pending".into(),
                RunKind::Chat,
                "test",
                Actor::LocalOperator,
                Action::Task,
            )
            .unwrap();
    }
    let accepted = request(&mut s, &id, "parent-attempt", "nonce", input(3), |_| Ok(())).unwrap();
    assert_eq!(accepted["requested"], 3);
    assert_eq!(accepted["materialized"], 1);
    assert_eq!(accepted["pending"], 2);
    reconcile(&mut s, |_| panic!("Full queue must not checkpoint a no-op")).unwrap();
}
#[test]
fn child_budget_authority_and_cancellation_are_shared_with_delegation() {
    let (mut s, id) = active();
    s.runtime.execution.max_agents_per_root = 8;
    assert!(request(&mut s, &id, "stale", "nonce", input(1), |_| Ok(())).is_err());
    s.runtime.runs[0].actor = Actor::Unknown;
    assert!(request(&mut s, &id, "parent-attempt", "nonce", input(1), |_| Ok(())).is_err());
    s.runtime.runs[0].actor = Actor::LocalOperator;
    request(&mut s, &id, "parent-attempt", "nonce", input(8), |_| Ok(())).unwrap();
    assert!(delegation::budget(&s, &s.runtime.runs[0], Role::Worker).is_err());
    assert!(request(&mut s, &id, "parent-attempt", "another", input(1), |_| Ok(())).is_err());
    crate::lifecycle::request_cancel(&mut s.runtime, &id, &Actor::LocalOperator).unwrap();
    assert!(
        s.runtime
            .runs
            .range(1..)
            .unwrap()
            .all(|run| run.status == RunStatus::Cancelled)
    );
    let (mut s, id) = active();
    s.runtime.runs[0].action = Action::Improve;
    s.runtime.runs[0].attempts[0].parent_artifact = None;
    assert!(request(&mut s, &id, "parent-attempt", "nonce", input(1), |_| Ok(())).is_err());
}
#[test]
fn fifty_agents_reserve_once_and_materialize_gradually_after_restart() {
    let (mut s, id) = active();
    let accepted = request(&mut s, &id, "parent-attempt", "fifty", input(50), |_| Ok(())).unwrap();
    assert_eq!(accepted["requested"], 50);
    assert_eq!(accepted["materialized"], 31);
    assert_eq!(accepted["pending"], 19);
    assert_eq!(accepted["children"].as_array().unwrap().len(), 10);
    assert_eq!(accepted["next_offset"], 10);
    // Fifty total reservations, not fifty plus the materialized children.
    assert!(delegation::budget_for(&s, &s.runtime.runs[0], Role::Worker, 14, false).is_ok());
    assert!(delegation::budget_for(&s, &s.runtime.runs[1], Role::Worker, 15, false).is_err());
    let snapshot = serde_json::to_vec(&s).unwrap();
    assert_eq!(
        request(&mut s, &id, "parent-attempt", "fifty", input(50), |_| panic!(
            "Retry must not write"
        ))
        .unwrap(),
        accepted
    );
    let mut s: State = serde_json::from_slice(&snapshot).unwrap();
    for child in s.runtime.runs.iter_mut().take(11).skip(1) {
        child.status = RunStatus::Completed;
    }
    s.runtime.runs[0].target.model = Some("new live model must not leak".into());
    let before = serde_json::to_vec(&s).unwrap();
    assert!(reconcile(&mut s, |_| Err(std::io::Error::other("disk full"))).is_err());
    assert_eq!(serde_json::to_vec(&s).unwrap(), before);
    reconcile(&mut s, |_| Ok(())).unwrap();
    assert_eq!(s.runtime.runs.len(), 42);
    assert_eq!(s.runtime.runs[0].spawns[0].pending(), 9);
    for child in s.runtime.runs.range(32..).unwrap() {
        assert_eq!(child.target.model.as_deref(), Some("captured-model"));
        let chat = s.chats.iter().find(|c| Some(&c.id) == child.chat_id.as_ref()).unwrap();
        assert_eq!(chat.workspace.as_deref(), Some("immutable-baseline"));
    }
    for run in s.runtime.runs.iter_mut() {
        run.status = RunStatus::Completed;
    }
    reconcile(&mut s, |_| Ok(())).unwrap();
    assert_eq!(s.runtime.runs.len(), 51);
    assert_eq!(s.runtime.runs[0].spawns[0].pending(), 0);
    reconcile(&mut s, |_| Ok(())).unwrap();
    assert_eq!(s.runtime.runs.len(), 52);
    assert_eq!(s.runtime.runs[51].kind, RunKind::AgentCompletion);
    reconcile(&mut s, |_| panic!("No completed backlog effects")).unwrap();
}
#[test]
fn later_originating_turn_pages_and_cancels_backlog_atomically() {
    let (mut s, id) = active();
    let accepted = request(&mut s, &id, "parent-attempt", "fifty", input(50), |_| Ok(())).unwrap();
    let batch = accepted["batch"].clone();
    s.runtime.runs[0].status = RunStatus::Completed;
    let originating = s.runtime.runs[0].chat_id.clone();
    s.runtime
        .enqueue_for(
            "Stop the batch".into(),
            RunKind::Chat,
            "test",
            identity::Actor::LocalOperator,
            identity::Action::Task,
        )
        .unwrap();
    let caller = s.runtime.runs.last_mut().unwrap();
    caller.status = RunStatus::Running;
    caller.chat_id = originating;
    let caller = caller.id().as_str().to_owned();
    let args = json!({"batch":batch,"offset":10,"limit":20});
    let page = manage(&mut s, &caller, "control_agent_spawn_status", &args, |_: &mut State| {
        panic!("Read cannot save")
    })
    .unwrap();
    assert_eq!(page["children"].as_array().unwrap().len(), 20);
    assert_eq!(page["next_offset"], 30);
    let before = serde_json::to_vec(&s).unwrap();
    assert!(
        manage(
            &mut s,
            &caller,
            "control_agent_spawn_cancel",
            &json!({"batch":batch}),
            |_: &mut State| Err(std::io::Error::other("full"))
        )
        .is_err()
    );
    assert_eq!(serde_json::to_vec(&s).unwrap(), before);
    manage(
        &mut s,
        &caller,
        "control_agent_spawn_cancel",
        &json!({"batch":batch}),
        |_: &mut State| Ok(()),
    )
    .unwrap();
    assert!(s.runtime.runs[0].spawns[0].cancelled);
    assert!(
        s.runtime
            .runs
            .range(1..32)
            .unwrap()
            .all(|run| run.status == RunStatus::Cancelled)
    );
    reconcile(&mut s, |_| panic!("Cancelled backlog cannot spawn")).unwrap();
    assert_eq!(s.runtime.runs.len(), 33);
    s.runtime.runs.last_mut().unwrap().chat_id = Some("unrelated-chat".into());
    assert!(
        manage(
            &mut s,
            &caller,
            "control_agent_spawn_status",
            &args,
            |_: &mut State| Ok(())
        )
        .is_err()
    );
}
#[test]
fn cancellation_revocation_and_intent_limits_fence_unmaterialized_work() {
    let (mut s, id) = active();
    s.runtime.execution.max_pending_agent_intents = 40;
    assert!(
        request(&mut s, &id, "parent-attempt", "fifty", input(50), |_| panic!(
            "Over budget cannot save"
        ))
        .is_err()
    );
    s.runtime.execution.max_pending_agent_intents = 256;
    request(&mut s, &id, "parent-attempt", "fifty", input(50), |_| Ok(())).unwrap();
    crate::lifecycle::request_cancel(&mut s.runtime, &id, &identity::Actor::LocalOperator).unwrap();
    reconcile(&mut s, |_| Ok(())).unwrap();
    assert!(s.runtime.runs[0].spawns[0].cancelled);
    assert_eq!(s.runtime.runs.len(), 32);
    let (mut s, id) = active();
    request(&mut s, &id, "parent-attempt", "fifty", input(50), |_| Ok(())).unwrap();
    s.runtime.runs[0].actor = identity::Actor::Unknown;
    reconcile(&mut s, |_| Ok(())).unwrap();
    assert!(s.runtime.runs[0].spawns[0].cancelled);
    assert_eq!(s.runtime.runs.len(), 32);
}
#[test]
fn node_backlog_budget_is_shared_across_independent_roots() {
    let (mut s, id) = active();
    request(&mut s, &id, "parent-attempt", "fifty", input(50), |_| Ok(())).unwrap();
    s.runtime.runs[0].status = RunStatus::Completed;
    s.runtime.execution.max_pending_agent_intents = 20;
    let next_chat = chat::create(&mut s);
    s.runtime
        .enqueue_for(
            "Another team".into(),
            RunKind::Chat,
            "test",
            identity::Actor::LocalOperator,
            identity::Action::Task,
        )
        .unwrap();
    let root = s.runtime.runs.last_mut().unwrap();
    root.status = RunStatus::Running;
    root.chat_id = Some(next_chat);
    root.attempts.push(crate::usage::Attempt {
        workspace_id: Some("other-attempt".into()),
        ..Default::default()
    });
    let root = root.id().as_str().to_owned();
    assert!(
        request(&mut s, &root, "other-attempt", "two", input(2), |_| panic!(
            "Node backlog must apply across roots"
        ))
        .is_err()
    );
    assert_eq!(s.runtime.runs[0].spawns[0].pending(), 19);
    assert!(s.runtime.runs.last().unwrap().spawns.is_empty());
}
#[test]
fn batch_cancel_follows_retained_continuations_and_fences_their_backlog() {
    let (mut s, id) = active();
    let root = request(&mut s, &id, "parent-attempt", "root-batch", input(1), |_| Ok(())).unwrap();
    let mut next = s.runtime.runs[1].clone();
    next = next.with_id("continued-child");
    next.kind = RunKind::DelegationResult;
    next.status = RunStatus::Running;
    next.attempts.push(crate::usage::Attempt {
        workspace_id: Some("continued-attempt".into()),
        parent_artifact: Some("child-baseline".into()),
        ..Default::default()
    });
    s.runtime.runs[1].status = RunStatus::Continued;
    s.runtime.runs[1].delegation = Some(Box::new(delegation::Delegation {
        input: delegation::Input {
            model: None,
            objective: "Review".into(),
            role: Role::Judge,
        },
        nonce: "judge".into(),
        generation: "old-attempt".into(),
        target: crate::providers::Target {
            backend: next.target.backend,
            model: Some("captured-model".into()),
            ..Default::default()
        },
        child: Some("completed-review".into()),
        continuation: Some(next.id().as_str().to_owned()),
    }));
    s.runtime.runs.push(next);
    request(
        &mut s,
        "continued-child",
        "continued-attempt",
        "more",
        input(50),
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(s.runtime.runs[2].spawns[0].pending(), 20);
    let before = serde_json::to_vec(&s).unwrap();
    let args = json!({"batch":root["batch"]});
    assert!(
        manage(&mut s, &id, "control_agent_spawn_cancel", &args, |_: &mut State| Err(
            std::io::Error::other("full")
        ))
        .is_err()
    );
    assert_eq!(serde_json::to_vec(&s).unwrap(), before);
    manage(&mut s, &id, "control_agent_spawn_cancel", &args, |_: &mut State| Ok(())).unwrap();
    assert_eq!(s.runtime.runs[2].status, RunStatus::Cancelling);
    assert!(s.runtime.runs[2].spawns[0].cancelled);
    assert!(
        s.runtime
            .runs
            .range(3..)
            .unwrap()
            .all(|run| run.status == RunStatus::Cancelled)
    );
    reconcile(&mut s, |_: &mut State| panic!("Descendant backlog must remain fenced")).unwrap();
}
#[test]
fn configured_team_above_legacy_graph_limit_remains_inspectable() {
    let (mut s, id) = active();
    s.runtime.execution.max_agents_per_root = 1100;
    s.runtime.execution.max_pending_agent_intents = 1100;
    request(&mut s, &id, "parent-attempt", "large-team", input(1030), |_| Ok(())).unwrap();
    while s.runtime.runs[0].spawns[0].pending() > 0 {
        for child in s.runtime.runs.iter_mut().skip(1) {
            child.status = RunStatus::Completed;
        }
        reconcile(&mut s, |_| Ok(())).unwrap();
    }
    assert_eq!(s.runtime.runs.len(), 1031);
    let last = s.runtime.runs.last().unwrap().id().as_str().to_owned();
    let plan = crate::delegated_results::prepare(&s, &id, json!({"child":last,"section":"status"})).unwrap();
    assert_eq!(crate::delegated_results::execute(plan).unwrap()["status"], "queued");
}
#[test]
#[ignore = "manual optimized profile of the no-backlog reconciliation path"]
fn profile_idle_backlog_reconciliation() {
    let (mut s, _) = active();
    s.runtime.runs[0].status = RunStatus::Completed;
    let template = s.runtime.runs[0].clone();
    for index in 0..20000 {
        let mut run = template.clone();
        run = run.with_id(format!("history-{index}"));
        s.runtime.runs.push(run);
    }
    let start = std::time::Instant::now();
    for _ in 0..1000 {
        reconcile(std::hint::black_box(&mut s), |_| {
            panic!("No backlog must not checkpoint")
        })
        .unwrap();
    }
    eprintln!(
        "idle spawn reconciliation over {} retained runs: {:?}/pass",
        s.runtime.runs.len(),
        start.elapsed() / 1000
    );
}
#[test]
fn a_judge_batch_starts_one_advisor_within_its_own_allowance_beside_the_review_judge() {
    let (mut s, id) = active();
    let judge = |n| Input {
        role: Some(Role::Judge),
        ..input(n)
    };
    // Strictly opt-in: no advisor option until the root chat selects the advisor lens.
    let error = request(&mut s, &id, "parent-attempt", "off", judge(1), |_| panic!("lens off")).unwrap_err();
    assert_eq!(error, crate::bots::ADVISOR_OFF);
    s.chats[0].lenses = Some(vec!["swarm".into()]);
    assert!(
        request(&mut s, &id, "parent-attempt", "swarm", judge(1), |_| panic!(
            "swarm excludes it"
        ))
        .is_err()
    );
    // Each gene offers only its own observer: a plain judge is an advisor.
    s.chats[0].lenses = Some(vec!["swarm".into(), "acceptance".into()]);
    let error = request(&mut s, &id, "parent-attempt", "other-gene", judge(1), |_| {
        panic!("no advisor gene")
    })
    .unwrap_err();
    assert_eq!(error, crate::bots::ADVISOR_OFF);
    s.chats[0].lenses = Some(vec!["swarm".into(), "advisor".into()]);
    assert!(
        request(&mut s, &id, "parent-attempt", "two", judge(2), |_| panic!(
            "one advisor per batch"
        ))
        .is_err()
    );
    request(&mut s, &id, "parent-attempt", "advisor", judge(1), |_| Ok(())).unwrap();
    let child = s.runtime.runs.last().unwrap();
    assert!(
        delegation::is_judge(child),
        "spawned with the existing judge persona, not a new role"
    );
    assert_eq!((child.kind, child.action), (RunKind::Spawned, Action::Task));
    assert!(child.resource_grants.is_empty(), "a judge receives no services");
    // The default allowance fits three observers: an advisor, a monitor and an acceptance check.
    request(&mut s, &id, "parent-attempt", "second", judge(1), |_| Ok(())).unwrap();
    request(&mut s, &id, "parent-attempt", "monitor", judge(1), |_| Ok(())).unwrap();
    let error = request(&mut s, &id, "parent-attempt", "third", judge(1), |_| {
        panic!("three observers per root")
    })
    .unwrap_err();
    assert!(error.contains("max_advisors_per_root"), "{error}");
    // The advisor does not consume the root's one blocking judge review.
    let parent = s.runtime.runs.get(&id).unwrap();
    assert!(delegation::budget_for(&s, parent, Role::Judge, 1, false).is_ok());
    // The cap is configuration: raise it for another, or 0 disables them.
    s.runtime.execution.max_advisors_per_root = 4;
    request(&mut s, &id, "parent-attempt", "third", judge(1), |_| Ok(())).unwrap();
    s.runtime.execution.max_advisors_per_root = 0;
    assert!(
        request(&mut s, &id, "parent-attempt", "fourth", judge(1), |_| panic!(
            "advisors disabled"
        ))
        .is_err()
    );
    request(&mut s, &id, "parent-attempt", "workers", input(1), |_| Ok(())).unwrap();
    assert!(
        !delegation::is_judge(s.runtime.runs.last().unwrap()),
        "omitting the role keeps workers"
    );
}
#[test]
fn an_advisor_never_uses_the_teams_member_capacity() {
    // Run 149: an advisor spawned up front took a player's place. Observers
    // run in the background on their own allowance.
    let (mut s, id) = active();
    s.chats[0].lenses = Some(vec!["advisor".into()]);
    s.runtime.execution.max_agents_per_root = 3;
    let judge = |n| Input {
        role: Some(Role::Judge),
        ..input(n)
    };
    request(&mut s, &id, "parent-attempt", "advisor", judge(1), |_| Ok(())).unwrap();
    // The whole member budget is still free for players.
    request(&mut s, &id, "parent-attempt", "players", input(3), |_| Ok(())).unwrap();
    assert_eq!(
        s.runtime
            .runs
            .iter()
            .filter(|run| run.kind == RunKind::Spawned && !delegation::is_judge(run))
            .count(),
        3
    );
    assert!(
        request(&mut s, &id, "parent-attempt", "fourth", input(1), |_| panic!(
            "over budget"
        ))
        .is_err()
    );
    // A full team does not hold back its advisor either; only the advisor
    // allowance does.
    let (mut s, id) = active();
    s.chats[0].lenses = Some(vec!["advisor".into()]);
    s.runtime.execution.max_agents_per_root = 2;
    request(&mut s, &id, "parent-attempt", "players", input(2), |_| Ok(())).unwrap();
    request(&mut s, &id, "parent-attempt", "advisor", judge(1), |_| Ok(())).unwrap();
    assert!(delegation::is_judge(s.runtime.runs.last().unwrap()));
    // Spawning it returned at once: the lead's turn keeps running.
    assert_eq!(s.runtime.runs.get(&id).unwrap().status, RunStatus::Running);
}
#[test]
fn spawned_workers_join_the_team_room_within_one_actor_and_tree() {
    // A depth-1 worker without its own link spawns under a linked lead.
    let (mut s, id) = active();
    let worker = s.chats[0].id.clone();
    let lead = chat::create(&mut s);
    let team = format!("general/{lead}");
    s.chats[1].room = Some(team.clone());
    s.chats[0].parent_chat = Some(lead.clone());
    let objectives = input(2);
    request(&mut s, &id, "parent-attempt", "team", objectives, |_| Ok(())).unwrap();
    let children = s
        .chats
        .iter()
        .filter(|chat| chat.parent_chat.as_deref() == Some(worker.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(children.len(), 2);
    assert!(
        children.iter().all(|chat| chat.room.as_deref() == Some(team.as_str())),
        "objectives never had to name the room"
    );
    // Another actor's link is never inherited, and nothing else is widened.
    s.chats[1].actor = Actor::Unknown;
    request(&mut s, &id, "parent-attempt", "foreign", input(1), |_| Ok(())).unwrap();
    assert_eq!(s.chats.last().unwrap().room, None);
    // An unrelated task's link is never inherited.
    s.chats[0].parent_chat = None;
    s.chats[1].actor = Actor::LocalOperator;
    request(&mut s, &id, "parent-attempt", "unrelated", input(1), |_| Ok(())).unwrap();
    assert_eq!(s.chats.last().unwrap().room, None);
}
#[test]
fn a_lead_with_an_advisor_still_reads_its_workers_results() {
    // Live run: a lead with four workers and one advisor could not read any
    // worker's files; the advisor's judge batch failed every provenance walk.
    let (mut s, id) = active();
    s.chats[0].lenses = Some(vec!["advisor".into()]);
    request(&mut s, &id, "parent-attempt", "workers", input(2), |_| Ok(())).unwrap();
    let worker = s.runtime.runs.last().unwrap().id().as_str().to_owned();
    let status = |s: &State, child: &str| {
        crate::delegated_results::prepare(s, &id, json!({"child":child,"section":"status"}))
            .and_then(crate::delegated_results::execute)
            .map(|value| value["status"].clone())
    };
    assert_eq!(status(&s, &worker).unwrap(), "queued");
    let judge = Input {
        role: Some(Role::Judge),
        ..input(1)
    };
    request(&mut s, &id, "parent-attempt", "advisor", judge, |_| Ok(())).unwrap();
    let advisor = s.runtime.runs.last().unwrap().id().as_str().to_owned();
    assert!(delegation::is_judge(s.runtime.runs.last().unwrap()));
    assert_eq!(status(&s, &worker).unwrap(), "queued");
    // The advisor's receipt is checked under its own batch's role, but an
    // observer is not a readable result: nothing new becomes readable.
    assert_eq!(
        status(&s, &advisor).unwrap_err(),
        "Result is not from this parent's delegated descendants."
    );
    // Receipts still bind: a child whose role differs from its batch is refused.
    s.runtime.runs.last_mut().unwrap().persona.as_mut().unwrap().role = Role::Worker;
    assert_eq!(status(&s, &worker).unwrap_err(), "Spawned child provenance mismatch.");
    s.runtime.runs.last_mut().unwrap().persona.as_mut().unwrap().role = Role::Judge;
    // The advisor's batch aborted the completion scan too, so no parent on the
    // node heard that its workers had finished.
    for run in s.runtime.runs.iter_mut().filter(|run| run.kind == RunKind::Spawned) {
        run.status = RunStatus::Completed;
    }
    for _ in 0..3 {
        reconcile(&mut s, |_| Ok(())).unwrap();
    }
    assert!(s.runtime.runs.iter().any(|run| run.kind == RunKind::AgentCompletion));
    // Once the workers are announced the scan reaches the advisor's batch.
    for run in s.runtime.runs.iter_mut() {
        run.status = RunStatus::Completed;
    }
    reconcile(&mut s, |_| Ok(())).unwrap();
}

/// Through the store's stage, a spawn's dispatcher wake is held until the
/// save admitting its children is durable: not before, not when storage
/// refuses (nothing is admitted) and not when storage fails after the release
/// (the children stay queued for the dispatcher's scan).
#[test]
fn a_staged_spawn_wakes_the_dispatcher_only_once_its_children_are_durable() {
    use crate::store::scripted::{Disk, quick, refused, stage};
    use control_journal::writer::Writer;
    use std::sync::atomic::{AtomicBool, Ordering};
    let (state, id) = active();
    let store = crate::Store::new(state);
    let spawn = |nonce: &'static str| {
        let id = id.clone();
        move |state: &mut State, stage: &mut crate::store::Stage<'_>| {
            request_with(state, &id, "parent-attempt", nonce, input(2), stage)
        }
    };
    let runs = |store: &crate::Store| store.read(|state| state.runtime.runs.len()).unwrap();

    let refusal = store.staged_with(spawn("refused"), refused).unwrap();
    assert!(refusal.wait_with(|| panic!("nothing to wake")).unwrap().is_err());
    assert_eq!(runs(&store), 1, "a refused spawn admits no child");

    let (entered, entered_rx) = std::sync::mpsc::channel();
    let (open, open_rx) = std::sync::mpsc::channel();
    let writer = Writer::new(
        &crate::test_support::threads(),
        Disk {
            gate: Some((entered, open_rx)),
            ..Disk::default()
        },
        quick,
    );
    let woke = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let spawned = scope.spawn(|| {
            store
                .staged_with(spawn("durable"), stage(&writer))
                .unwrap()
                .wait_with(|| woke.store(true, Ordering::SeqCst))
        });
        entered_rx.recv().unwrap();
        assert!(store.try_guard().is_some(), "the lock is released while the disk works");
        assert!(!woke.load(Ordering::SeqCst), "no wake before the children are durable");
        open.send(()).unwrap();
        assert!(spawned.join().unwrap().unwrap().is_ok());
    });
    assert!(woke.load(Ordering::SeqCst));
    assert_eq!(runs(&store), 3);

    let writer = Writer::new(&crate::test_support::threads(), Disk::failing(3), quick);
    let kept = store
        .staged_with(spawn("later"), stage(&writer))
        .unwrap()
        .wait_with(|| panic!("the wake is forgone"));
    assert!(kept.is_err(), "the caller hears it is not saved yet");
    assert_eq!(
        runs(&store),
        5,
        "others may have seen the children, so they stay queued"
    );
}

/// A node with one API-key account the operator has not opened to agents.
const METERED: &str = r#"{"accounts":[{"backend":"codex","name":"metered","kind":"api_key"}]}"#;
#[test]
fn an_agent_on_a_subscription_cannot_spawn_onto_an_api_key_account_the_operator_did_not_open() {
    let metered = |json: &str| {
        let (mut state, id) = active();
        state
            .runtime
            .models
            .push(crate::providers::Model::captured(Backend::Codex, "gpt".into()));
        state.runtime.accounts = crate::accounts::Store::parse(json.as_bytes()).unwrap();
        (state, id)
    };
    let spawn = |state: &mut State, id: &str, model: &str| {
        let mut task = input(1);
        task.model = Some(model.into());
        let nonce: String = model
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        request(state, id, "parent-attempt", &nonce, task, |_| Ok(()))
    };
    // Named, and through the default when the operator made the key the default.
    for (json, model) in [
        (METERED, "codex+metered:gpt"),
        (
            &*METERED.replacen('{', r#"{"defaults":{"codex":"metered"},"#, 1),
            "codex:gpt",
        ),
    ] {
        let (mut state, id) = metered(json);
        let refused = spawn(&mut state, &id, model).unwrap_err();
        assert!(
            refused.contains("agents may use") && refused.contains("control accounts agents codex metered on"),
            "{model}: {refused}"
        );
        assert_eq!(state.runtime.runs.len(), 1, "{model}: nothing was spawned");
    }
    // Opened to agents by the operator: allowed.
    let (mut state, id) = metered(&METERED.replace(r#""api_key""#, r#""api_key","agents_may_use":true"#));
    spawn(&mut state, &id, "codex+metered:gpt").unwrap();
    assert_eq!(state.runtime.runs.last().unwrap().target.account.as_str(), "metered");
    // A run the operator started on the key may keep working from it.
    let (mut state, id) = metered(METERED);
    state.runtime.runs[0].target.account = crate::accounts::AccountName::try_from("metered").unwrap();
    spawn(&mut state, &id, "codex+metered:gpt").unwrap();
    let mut task = input(1);
    task.model = None;
    request(&mut state, &id, "parent-attempt", "inherit", task, |_| Ok(())).unwrap();
    assert!(
        state
            .runtime
            .runs
            .range(1..)
            .unwrap()
            .all(|run| run.target.account.as_str() == "metered"),
        "same-account spawns stay on the key"
    );
}

#[test]
fn ephemeral_spawn_marks_children_ephemeral_while_default_stays_persistent() {
    let (mut state, id) = active();
    request(&mut state, &id, "parent-attempt", "persist", input(1), |_| Ok(())).unwrap();
    assert!(!state.chats.last().unwrap().is_ephemeral());

    let mut ephemeral_task = input(1);
    ephemeral_task.ephemeral = true;
    request(&mut state, &id, "parent-attempt", "oneshot", ephemeral_task, |_| Ok(())).unwrap();
    assert!(state.chats.last().unwrap().is_ephemeral());
}
