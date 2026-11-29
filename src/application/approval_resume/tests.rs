use super::*;
use crate::runtime::RunStatus;
use crate::{
    application::runs::Submission,
    identity::{Action, Actor},
};

/// `super::decide` over a ledger of `runs`.
fn decide(runs: &[Run], chat: &str, origins: &[&str], cancelled_through: Option<u64>) -> Eligibility {
    super::decide(&runs.iter().cloned().collect(), chat, origins, cancelled_through)
}
fn run(id: &str, chat: &str, status: &str, kind: RunKind) -> Run {
    let mut run = Submission {
        objective: "task".into(),
        kind,
        source: "test".into(),
        actor: Actor::LocalOperator,
        action: Action::Task,
    }
    .into_run(id, 1, Default::default());
    run.chat_id = Some(chat.into());
    run.status = RunStatus::named(status);
    run
}

#[test]
fn live_turns_defer_even_with_a_newer_completed_turn_or_missing_request() {
    for status in ["queued", "running", "waiting", "cancelling"] {
        let runs = [
            run("origin", "chat", status, RunKind::Task),
            run("later", "chat", "completed", RunKind::BotWake),
        ];
        assert_eq!(decide(&runs, "chat", &["origin"], None), Eligibility::Wait);
        assert_eq!(decide(&runs, "chat", &[], None), Eligibility::Wait);
        assert_eq!(decide(&runs, "other", &["origin"], None), Eligibility::Note);
    }
}

#[test]
fn later_human_steering_is_relative_to_the_latest_matching_request() {
    let mut runs = vec![
        run("origin", "chat", "completed", RunKind::Task),
        run("steering", "chat", "completed", RunKind::Task),
        run("answer", "chat", "completed", RunKind::DesignAnswer),
    ];
    assert_eq!(decide(&runs, "chat", &["origin"], None), Eligibility::Note);
    assert_eq!(
        decide(&runs, "chat", &["origin", "steering"], None),
        Eligibility::Candidate(2)
    );
    runs.push(run("unrelated", "other", "running", RunKind::Task));
    assert_eq!(decide(&runs, "chat", &["steering"], None), Eligibility::Candidate(2));
    runs.push(run("new-steering", "chat", "completed", RunKind::Task));
    assert_eq!(decide(&runs, "chat", &["steering"], None), Eligibility::Note);
}

#[test]
fn human_turns_absorbed_by_the_requesting_turn_do_not_steer() {
    // A message queued while the requester ran, then delivered into it, is
    // retired as absorbed and must not suppress the decision's wake.
    let mut absorbed = run("steering", "chat", "queued", RunKind::Task);
    absorbed.absorb("origin");
    assert_eq!(absorbed.absorbed_by(), Some("origin"));
    let mut runs = vec![run("origin", "chat", "completed", RunKind::PortDecision), absorbed];
    assert_eq!(decide(&runs, "chat", &["origin"], None), Eligibility::Candidate(0));
    // Absorbed by another turn, it is still later human steering.
    runs[1].absorb("other");
    assert_eq!(decide(&runs, "chat", &["origin"], None), Eligibility::Note);
    // A turn that ran is never read as absorbed.
    runs[1] = run("steering", "chat", "completed", RunKind::Task);
    runs[1].result = "Processed in active run origin; see that session's response.".into();
    runs[1].attempts.push(Default::default());
    assert_eq!(decide(&runs, "chat", &["origin"], None), Eligibility::Note);
}

#[test]
fn missing_requests_and_unsuccessful_latest_turns_are_not_resumed() {
    for status in ["failed", "interrupted", "cancelled", "blocked"] {
        let runs = [
            run("origin", "chat", "completed", RunKind::Task),
            run("later", "chat", status, RunKind::BotWake),
        ];
        assert_eq!(decide(&runs, "chat", &["origin"], None), Eligibility::Note);
    }
    // A turn cut off before its handoff left a host checkpoint and resumes.
    for cause in [
        crate::attempt_control::Termination::StepLimit,
        crate::attempt_control::Termination::TimedOut,
    ] {
        let mut cut = run("origin", "chat", "failed", RunKind::Task);
        cut.attempts.push(crate::usage::Attempt {
            termination: Some(cause),
            ..Default::default()
        });
        assert_eq!(decide(&[cut], "chat", &["origin"], None), Eligibility::Candidate(0));
    }
    // A request made before the operator cancelled the chat is only noted; one
    // made by a later turn resumes as usual.
    let mut cut = run("origin", "chat", "failed", RunKind::Task);
    cut.attempts.push(crate::usage::Attempt {
        termination: Some(crate::attempt_control::Termination::StepLimit),
        ..Default::default()
    });
    assert_eq!(
        decide(std::slice::from_ref(&cut), "chat", &["origin"], Some(1)),
        Eligibility::Note
    );
    assert_eq!(decide(&[cut], "chat", &["origin"], Some(0)), Eligibility::Candidate(0));
    let runs = [run("origin", "chat", "completed", RunKind::Task)];
    assert_eq!(decide(&runs, "chat", &["missing"], None), Eligibility::Note);
    assert_eq!(decide(&[], "chat", &["origin"], None), Eligibility::Note);
}

#[test]
fn recording_uses_only_supplied_records_and_preserves_unrelated_chats() {
    let mut runs: crate::runtime::Runs = vec![run("origin", "chat", "completed", RunKind::Task)].into();
    let mut notice = "unchanged".to_owned();
    let session = |id, revision| {
        serde_json::from_value::<Session>(
            serde_json::json!({"id":id,"revision":revision,"actor":{"type":"local_operator"},"title":id,"messages":[]}),
        )
        .unwrap()
    };
    let mut chats = vec![session("chat", u64::MAX).into(), session("other", 0).into()];
    let other = serde_json::to_vec(&chats[1]).unwrap();
    assert_eq!(
        record(
            Edit {
                runs: &mut runs,
                notice: &mut notice,
                chats: &mut chats
            },
            "chat",
            None,
            "denied".into()
        ),
        Outcome::Noted
    );
    assert_eq!(runs.len(), 1);
    assert_eq!(notice, "unchanged");
    assert_eq!(chats[0].messages[0].run_id, None);
    assert_eq!(chats[0].revision, u64::MAX);
    let continuation = run("resumed", "chat", "queued", RunKind::PortDecision);
    assert_eq!(
        record(
            Edit {
                runs: &mut runs,
                notice: &mut notice,
                chats: &mut chats
            },
            "chat",
            Some(continuation),
            "approved".into()
        ),
        Outcome::Resumed("resumed".into())
    );
    assert_eq!(runs.last().unwrap().id(), "resumed");
    assert_eq!(chats[0].messages[1].run_id.as_deref(), Some("resumed"));
    assert_eq!(notice, "Run queued.");
    assert_eq!(serde_json::to_vec(&chats[1]).unwrap(), other);
}
