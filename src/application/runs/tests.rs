use super::*;
use crate::runtime::RunStatus;

fn request(objective: &str) -> Submission {
    Submission {
        objective: objective.into(),
        kind: RunKind::PortDecision,
        source: "approval".into(),
        actor: Actor::LocalOperator,
        action: Action::Task,
    }
}

#[test]
fn continuations_keep_captured_settings_but_start_with_fresh_execution_state() {
    for model in [None, Some("captured-model".to_owned())] {
        let mut origin = request("original").into_run(
            "origin",
            4,
            crate::providers::Target {
                backend: crate::backend::Backend::Claude,
                model: model.clone(),
                ..Default::default()
            },
        );
        origin.status = RunStatus::Completed;
        origin.result = "old result".to_owned().into();
        origin.attempts.push(Default::default());
        origin.room_wake_used = true;
        origin.context = Some(control_context::Resolved {
            instructions: vec!["captured guidance".into()],
            ..Default::default()
        })
        .into();
        origin.lenses = Some(vec!["investigation".into()]);
        origin.persona = Some(crate::delegation::Persona {
            role: crate::delegation::Role::Worker,
            root: "root".into(),
            depth: 1,
            parent: Some("parent".into()),
            bundle: None,
        });
        let stale: crate::services::Grant = serde_json::from_value(serde_json::json!({
            "id":"service", "owner":{"node":"node", "chat":"chat"}, "generation":1,
        }))
        .unwrap();
        let current: crate::services::Grant = serde_json::from_value(serde_json::json!({
            "id":"service", "owner":{"node":"node", "chat":"chat"}, "generation":2,
        }))
        .unwrap();
        origin.resource_grants = vec![stale];
        let run = request("continue").into_continuation(&origin, "chat", "next", 9, vec![current.clone()]);
        assert_eq!(run.target.model, model);
        assert_eq!(run.target.backend, origin.target.backend);
        assert_eq!(*run.context, *origin.context);
        assert_eq!(run.lenses, origin.lenses);
        assert_eq!(run.persona, origin.persona);
        assert_eq!(run.resource_grants, vec![current]);
        assert_eq!(run.id, "next");
        assert_eq!(run.queue_order, 9);
        assert_eq!(run.chat_id.as_deref(), Some("chat"));
        assert_eq!(&*run.objective, "continue");
        assert_eq!(run.kind, RunKind::PortDecision);
        assert_eq!(run.source, "approval");
        assert_eq!(run.actor, Actor::LocalOperator);
        assert_eq!(run.action, Action::Task);
        assert_eq!(run.status, RunStatus::Queued);
        assert!(run.attempts.is_empty() && run.result.is_empty() && run.spawns.is_empty());
        assert!(run.question.is_none() && run.continuation.is_none() && run.delegation.is_none());
        assert!(run.bot_turn.is_none() && run.emitted.is_none() && !run.room_wake_used);
    }
}

#[test]
fn continuations_establish_lineage_when_the_origin_has_no_persona() {
    let origin = request("original").into_run("origin", 1, Default::default());
    let run = request("continue").into_continuation(&origin, "chat", "next", 2, Vec::new());
    let persona = run.persona.clone().unwrap();
    assert_eq!(persona.root, "origin");
    assert_eq!(persona.depth, 0);
    assert_eq!(persona.parent, None);
    assert_eq!(persona.role, crate::delegation::Role::Worker);
}

/// Every status as saved by builds before the enum, in variant order.
const SAVED: [&str; 10] = [
    "queued",
    "running",
    "cancelling",
    "waiting",
    "completed",
    "blocked",
    "failed",
    "interrupted",
    "cancelled",
    "continued",
];

#[test]
fn run_statuses_save_as_the_strings_older_builds_wrote() {
    let statuses = [
        RunStatus::Queued,
        RunStatus::Running,
        RunStatus::Cancelling,
        RunStatus::Waiting,
        RunStatus::Completed,
        RunStatus::Blocked,
        RunStatus::Failed,
        RunStatus::Interrupted,
        RunStatus::Cancelled,
        RunStatus::Continued,
    ];
    for (status, saved) in statuses.iter().zip(SAVED) {
        assert_eq!(serde_json::to_string(status).unwrap(), format!("\"{saved}\""));
        assert_eq!(status.as_str(), saved);
        assert_eq!(status.to_string(), saved);
        assert_eq!(
            &serde_json::from_str::<RunStatus>(&format!("\"{saved}\"")).unwrap(),
            status
        );
    }
}

#[test]
fn saved_runs_load_and_save_back_byte_for_byte() {
    // The shape of scores/tests.rs's legacy record, saved in field order.
    let saved = |status: &str| {
        format!(
            r#"{{"spawns":[],"room_wake_used":false,"emitted":"{status}","persona":null,"delegation":null,"question":null,"continuation":null,"backend":"codex","model":null,"queue_order":0,"context":null,"lenses":null,"chat_id":"chat","attempts":[],"actor":{{"type":"unknown"}},"action":"task","id":"run","objective":"work","kind":"task","status":"{status}","source":"test","result":""}}"#
        )
    };
    // An unknown status (none is written today; none appears in fixtures)
    // survives a load and save unchanged and counts as finished.
    for status in SAVED.into_iter().chain(["paused-by-an-older-build", ""]) {
        let text = saved(status);
        let run: Record = serde_json::from_str(&text).unwrap();
        assert_eq!(serde_json::to_string(&run).unwrap(), text);
        assert_eq!(run.emitted.as_ref(), Some(&run.status));
    }
    let unknown: Record = serde_json::from_str(&saved("paused-by-an-older-build")).unwrap();
    assert_eq!(
        unknown.status,
        RunStatus::Unrecognised("paused-by-an-older-build".into())
    );
    assert!(unknown.status.is_finished() && !unknown.status.is_resumable());
    assert!(!unknown.status.is_stopped() && !unknown.status.is_unstopped());
}

#[test]
fn run_status_predicates_keep_their_sets() {
    let set = |test: fn(&RunStatus) -> bool| {
        SAVED
            .into_iter()
            .filter(|saved| test(&serde_json::from_str(&format!("\"{saved}\"")).unwrap()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        set(RunStatus::is_active),
        ["queued", "running", "cancelling", "waiting"]
    );
    assert_eq!(
        set(RunStatus::is_finished),
        [
            "completed",
            "blocked",
            "failed",
            "interrupted",
            "cancelled",
            "continued"
        ]
    );
    assert_eq!(
        set(RunStatus::is_resumable),
        ["blocked", "failed", "interrupted", "cancelled"]
    );
    assert_eq!(set(RunStatus::is_proceeding), ["queued", "running", "waiting"]);
    assert_eq!(set(RunStatus::occupies_slot), ["running", "cancelling"]);
    assert_eq!(
        set(RunStatus::is_stopped),
        ["cancelling", "blocked", "failed", "interrupted", "cancelled"]
    );
    assert_eq!(
        set(RunStatus::is_unstopped),
        ["queued", "running", "waiting", "completed", "continued"]
    );
}

#[test]
fn the_run_ledger_finds_runs_by_id_through_every_reshaping_edit() {
    let run = |id: &str| request(id).into_run(id, 1, Default::default());
    let mut runs: Runs = ["a", "b", "c"].into_iter().map(run).collect();
    let found = |runs: &Runs, id: &str| runs.get(id).map(|run| run.objective.to_string());
    assert_eq!(runs.position("b"), Some(1));
    assert_eq!(found(&runs, "c").as_deref(), Some("c"));
    // Rolling back a failed save truncates; the dropped ids are gone and the
    // kept ones still resolve, including ids pushed again afterwards.
    runs.push(run("d"));
    runs.truncate(2);
    assert_eq!((runs.get("c").is_none(), runs.get("d").is_none()), (true, true));
    assert_eq!(runs.position("b"), Some(1));
    runs.push(run("d"));
    assert_eq!(runs.position("d"), Some(2));
    assert_eq!(runs.pop().map(|run| run.id().as_str().to_owned()).as_deref(), Some("d"));
    assert!(runs.get("d").is_none());
    // A duplicate id resolves to its first run, as the linear search did.
    let mut twin = run("a");
    *twin.objective = "second a".into();
    runs.push(twin);
    assert_eq!(runs.position("a"), Some(0));
    runs.get_mut("a").unwrap().status = RunStatus::Completed;
    assert_eq!(runs[0].status, RunStatus::Completed);
    // Saved as the plain array it was; loading rebuilds the index.
    let saved = serde_json::to_string(&runs).unwrap();
    let plain: Vec<Record> = runs.iter().map(|run| (**run).clone()).collect();
    assert_eq!(saved, serde_json::to_string(&plain).unwrap());
    let loaded: Runs = serde_json::from_str(&saved).unwrap();
    assert_eq!(
        ["a", "b"].map(|id| loaded.position(id)),
        [Some(0), Some(1)],
        "index rebuilt on load"
    );
    assert_eq!(loaded.len(), 3);
}
#[test]
fn latest_is_the_highest_queue_order_of_the_chat_and_actor_and_the_later_run_on_a_tie() {
    let run = |id: &str, chat: &str, order: u64| {
        let mut run = request(id).into_run(id, order, Default::default());
        run.chat_id = Some(chat.into());
        run
    };
    let mut other_actor = run("e", "chat", 9);
    other_actor.actor = Actor::Discord {
        user_id: "1".parse().unwrap(),
        channel_id: "2".parse().unwrap(),
    };
    let runs: Runs = [
        run("a", "chat", 1),
        run("b", "chat", 3),
        run("c", "chat", 3),
        run("d", "chat", 2),
        other_actor,
        run("f", "other", 7),
    ]
    .into_iter()
    .collect();
    assert_eq!(latest(&runs, "chat", &Actor::LocalOperator), Some(2));
    assert_eq!(
        latest(&runs.iter().take(2).cloned().collect(), "chat", &Actor::LocalOperator),
        Some(1)
    );
    assert_eq!(latest(&runs, "missing", &Actor::LocalOperator), None);
}
