use super::*;
use crate::{State, runtime::RunStatus};

const BUSY: Turn = Turn {
    tool_calls: ToolCalls(3),
};
const IDLE: Turn = Turn {
    tool_calls: ToolCalls(0),
};
const OPEN: Budget = Budget {
    elapsed_seconds: 10,
    limit_seconds: Some(600),
};
const SPENT: Budget = Budget {
    elapsed_seconds: 600,
    limit_seconds: Some(600),
};
fn goal() -> Goal {
    Goal::parse("stone_placed >= 300 a stone castle").unwrap()
}
fn value(value: f64) -> Reading {
    Reading::Value { value }
}
/// Decides and settles one turn end, as `turn_ended` does.
fn step(goal: &mut Goal, turn: Turn, reading: Reading, budget: Budget) -> Option<Decision> {
    let decision = decide(goal, turn, reading, budget)?;
    goal.settle(&decision, turn, reading);
    Some(decision)
}

#[test]
fn decisions_cover_every_stop_rule() {
    let fresh = goal();
    let stalled = |turns| Decision::Park {
        reason: Park::Stalled { turns },
    };
    let stop = |reason| Some(Decision::Stop { reason });
    // Met wins over everything, even a budget used up on the same turn.
    assert_eq!(decide(&fresh, IDLE, value(300.0), SPENT), Some(Decision::Done));
    assert_eq!(decide(&fresh, BUSY, value(299.0), SPENT), stop(Stop::TimeBudget));
    assert_eq!(decide(&fresh, BUSY, Reading::Missing, SPENT), stop(Stop::TimeBudget));
    assert_eq!(
        decide(&fresh, BUSY, Reading::Unavailable, OPEN),
        stop(Stop::CheckUnavailable)
    );
    let unlimited = Budget {
        elapsed_seconds: 86_400,
        limit_seconds: None,
    };
    assert!(matches!(
        decide(&fresh, BUSY, value(1.0), unlimited),
        Some(Decision::Continue { .. })
    ));

    // Stall: tool calls, but the checked value does not change.
    let mut busy = goal();
    assert!(matches!(
        step(&mut busy, BUSY, value(10.0), OPEN),
        Some(Decision::Continue { .. })
    ));
    assert!(matches!(
        step(&mut busy, BUSY, value(10.0), OPEN),
        Some(Decision::Continue { .. })
    ));
    assert!(matches!(
        step(&mut busy, BUSY, value(10.0), OPEN),
        Some(Decision::Continue { .. })
    ));
    assert_eq!(step(&mut busy, BUSY, value(10.0), OPEN), Some(stalled(STALL_TURNS)));
    assert_eq!(
        busy.status,
        Status::Parked {
            reason: Park::Stalled { turns: STALL_TURNS }
        }
    );
    assert_eq!(
        decide(&busy, BUSY, value(300.0), OPEN),
        None,
        "a parked goal decides nothing"
    );

    // Stall: the value changes, but no tool was called.
    let mut idle = goal();
    for turn in [1.0, 2.0] {
        let decision = step(&mut idle, IDLE, value(turn), OPEN).unwrap();
        assert!(matches!(decision, Decision::Continue { .. }), "turn {turn}");
    }
    assert_eq!(step(&mut idle, IDLE, value(3.0), OPEN), Some(stalled(STALL_TURNS)));

    // A missing value is no change either.
    let mut missing = goal();
    for _ in 0..=STALL_TURNS {
        step(&mut missing, BUSY, Reading::Missing, OPEN);
    }
    assert_eq!(
        missing.status,
        Status::Parked {
            reason: Park::Stalled { turns: STALL_TURNS }
        }
    );

    // Progress (a tool call and a change) resets the streak.
    let mut progress = goal();
    step(&mut progress, IDLE, value(1.0), OPEN);
    step(&mut progress, IDLE, value(2.0), OPEN);
    step(&mut progress, BUSY, value(3.0), OPEN);
    assert_eq!(progress.stale, 0);
    assert!(matches!(
        step(&mut progress, IDLE, value(3.0), OPEN),
        Some(Decision::Continue { .. })
    ));

    // The wake cap: every continuation counts, progress or not.
    let mut capped = goal();
    let continued = (0..100)
        .map_while(|n| step(&mut capped, BUSY, value(f64::from(n)), OPEN))
        .filter(|decision| matches!(decision, Decision::Continue { .. }))
        .count();
    assert_eq!(continued, usize::from(WAKE_CAP));
    assert_eq!(capped.status, Status::Stopped { reason: Stop::WakeCap });

    // Cancel stops an open goal and leaves a met one met.
    let mut cancelled = goal();
    cancelled.cancel();
    assert_eq!(
        cancelled.status,
        Status::Stopped {
            reason: Stop::Cancelled
        }
    );
    assert_eq!(decide(&cancelled, BUSY, value(1.0), OPEN), None);
    let mut met = goal();
    step(&mut met, BUSY, value(301.0), OPEN);
    met.cancel();
    assert_eq!(met.status, Status::Met);
}

#[test]
fn a_continuation_states_the_goal_and_the_last_check() {
    let mut goal = goal();
    let Some(Decision::Continue { message }) = step(&mut goal, IDLE, value(120.0), OPEN) else {
        panic!("not met yet");
    };
    assert!(message.contains("stone_placed >= 300"), "{message}");
    assert!(message.contains("stone_placed = 120"), "{message}");
    assert!(message.contains("«stone_placed >= 300 a stone castle»"), "{message}");
    assert!(message.contains("Continuation 1 of 24"), "{message}");
    assert_eq!(goal.prompt(), Some(message.as_str()));
    step(&mut goal, BUSY, value(300.0), OPEN);
    assert_eq!(goal.prompt(), None, "no continuation is due once it is met");
}

#[test]
fn conditions_need_a_mechanical_check() {
    for text in [
        "build a stone castle",
        "stone_placed => 300",
        "stone_placed >= lots",
        "stone placed >= 300",
        "stone_placed >= inf",
        "",
    ] {
        assert_eq!(Goal::parse(text), Err(NO_CHECK), "{text}");
    }
    assert!(Goal::parse(&format!("x > 1 {}", "a".repeat(600))).is_err());
    assert!(Goal::parse("x > 1\n/open /etc").is_err());
    let parsed = Goal::parse("  beds == 2  ").unwrap();
    assert_eq!(parsed.condition(), "beds == 2");
    let stored: Goal = serde_json::from_value(serde_json::to_value(&parsed).unwrap()).unwrap();
    assert_eq!(stored, parsed);
}

#[test]
fn tool_calls_skip_messages_and_turn_bookkeeping() {
    let activity = |id: &str, kind: &str, text: &str| Activity {
        id: id.into(),
        kind: kind.into(),
        text: text.into(),
        output: String::new(),
        status: "completed".into(),
    };
    let calls = ToolCalls::of(&[
        activity("1", "message", "I am done"),
        activity("2", "mcp_tool_call", "control_turn_handoff"),
        activity("3", "mcp_tool_call", "control_turn_context"),
        activity("4", "command_execution", "cargo build"),
        activity("4", "command_execution", "cargo build"),
        activity("5", "mcp_tool_call", "control_room_read"),
        activity("6", "file_change", "File changes"),
    ]);
    assert_eq!(calls, ToolCalls(3));
    assert!(ToolCalls::of(&[activity("1", "message", "Done")]).is_zero());
    // Synthetic empty workspace-diff recorded on zero-edit turns must not count as a tool call.
    assert!(
        ToolCalls::of(&[
            activity("1", "message", "wuff hi :33"),
            activity("workspace-diff", "file_change", ""),
        ])
        .is_zero()
    );
    // A non-empty workspace-diff with real file changes still counts.
    assert_eq!(
        ToolCalls::of(&[
            activity("1", "message", "Updated file"),
            Activity {
                id: "workspace-diff".into(),
                kind: "file_change".into(),
                text: "1 file changed".into(),
                output: "diff --git a/foo b/foo".into(),
                status: "completed".into(),
            },
        ]),
        ToolCalls(1)
    );
}

/// A bot DM whose first turn finished with an attempt.
fn bot_chat(observation: Option<&str>) -> (State, String) {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    state.chats[0].room = Some("general".into());
    crate::chat::send(&mut state, &chat, "Build a castle", "test").unwrap();
    let run = &mut state.runtime.runs[0];
    run.status = RunStatus::Completed;
    run.attempts.push(crate::usage::Attempt::default());
    crate::bots::command(&mut state, &chat, "on").unwrap();
    if let Some(text) = observation {
        crate::observe::seed(&mut state.observations, &chat, Some(text));
    }
    (state, chat)
}
fn reply(state: &State) -> &str {
    &state.chats[0].messages.last().unwrap().reply
}
fn goal_of<'a>(state: &'a State, chat: &str) -> Option<&'a Goal> {
    state.chats.iter().find(|s| s.id == chat)?.goal.as_deref()
}

#[test]
fn set_show_and_clear_round_trip() {
    let (mut state, chat) = bot_chat(Some("{\"stone_placed\":120}"));
    crate::chat::send(&mut state, &chat, "/goal", "test").unwrap();
    assert!(reply(&state).starts_with("No goal."));
    crate::chat::send(&mut state, &chat, "/goal stone_placed >= 300 a stone castle", "test").unwrap();
    assert!(
        reply(&state).starts_with("Goal · active · stone_placed >= 300"),
        "{}",
        reply(&state)
    );
    assert_eq!(goal_of(&state, &chat), Some(&goal()));
    let page = crate::chat::render(&state, &chat).unwrap();
    assert!(
        page.contains("chat-goal' title='stone_placed &gt;= 300 a stone castle'>Goal · active"),
        "{page}"
    );
    crate::chat::send(&mut state, &chat, "/goal", "test").unwrap();
    assert!(reply(&state).contains("«stone_placed >= 300 a stone castle»"));
    crate::chat::send(&mut state, &chat, "/goal clear", "test").unwrap();
    assert_eq!(reply(&state), "Goal cleared.");
    assert_eq!(goal_of(&state, &chat), None);
    let stored: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    assert!(goal_of(&stored, &chat).is_none());
}

#[test]
fn goals_without_a_checker_are_refused() {
    let (mut state, chat) = bot_chat(Some("{\"stone_placed\":120}"));
    assert_eq!(
        crate::chat::send(&mut state, &chat, "/goal build a stone castle", "test").unwrap_err(),
        NO_CHECK
    );
    let (mut state, chat) = bot_chat(None);
    assert_eq!(
        crate::chat::send(&mut state, &chat, "/goal stone_placed >= 300", "test").unwrap_err(),
        NEEDS_OBSERVATION
    );
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    crate::observe::seed(&mut state.observations, &chat, None);
    assert_eq!(
        crate::chat::send(&mut state, &chat, "/goal stone_placed >= 300", "test").unwrap_err(),
        NEEDS_BOT
    );
    assert!(goal_of(&state, &chat).is_none());
}

#[test]
fn turn_ends_hold_the_wake_cap_and_cancel_stops_the_goal() {
    let (mut state, chat) = bot_chat(Some("{\"stone_placed\":0}"));
    crate::chat::send(&mut state, &chat, "/goal stone_placed >= 300", "test").unwrap();
    let run = state.runtime.runs[0].id().as_str().to_owned();
    state.runtime.runs[0].attempts[0].tool_calls = ToolCalls(2);
    let steers = (0..40)
        .map(|n| {
            crate::observe::seed(
                &mut state.observations,
                &chat,
                Some(&format!("{{\"stone_placed\":{n}}}")),
            );
            turn_ended(&mut state, &chat, &run)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        steers.iter().filter(|steer| **steer == Steer::Continue).count(),
        usize::from(WAKE_CAP)
    );
    assert!(
        steers[usize::from(WAKE_CAP)..]
            .iter()
            .all(|steer| *steer == Steer::Keep)
    );
    assert_eq!(
        goal_of(&state, &chat).unwrap().status,
        Status::Stopped { reason: Stop::WakeCap }
    );
    assert!(
        state.chats[0]
            .messages
            .last()
            .unwrap()
            .text
            .contains("continuation cap reached")
    );

    crate::chat::send(&mut state, &chat, "/goal stone_placed >= 300", "test").unwrap();
    assert_eq!(turn_ended(&mut state, &chat, &run), Steer::Continue);
    // `/cancel` needs pending work to cancel.
    crate::chat::send(&mut state, &chat, "More stone", "test").unwrap();
    crate::chat::send(&mut state, &chat, "/cancel", "test").unwrap();
    assert_eq!(
        goal_of(&state, &chat).unwrap().status,
        Status::Stopped {
            reason: Stop::Cancelled
        }
    );
    assert_eq!(turn_ended(&mut state, &chat, &run), Steer::Keep);
}

#[test]
fn a_stall_parks_the_goal_and_asks_the_operator() {
    let (mut state, chat) = bot_chat(Some("{\"stone_placed\":7}"));
    crate::chat::send(&mut state, &chat, "/goal stone_placed >= 300", "test").unwrap();
    let run = state.runtime.runs[0].id().as_str().to_owned();
    let steers = (0..5).map(|_| turn_ended(&mut state, &chat, &run)).collect::<Vec<_>>();
    assert_eq!(
        steers,
        [Steer::Continue, Steer::Continue, Steer::Park, Steer::Keep, Steer::Keep]
    );
    let desk = crate::design::desk(&state).expect("the question goes to the Decisions DM");
    let questions = crate::design::pending(&state, desk);
    assert_eq!(questions.len(), 1, "asked once");
    let question = &questions[0].question.as_ref().unwrap().input;
    assert!(question.question.contains(&chat) && question.options.len() == 3);
    assert!(
        goal_of(&state, &chat)
            .unwrap()
            .summary()
            .contains("parked after 3 turns")
    );
}

#[test]
fn a_failed_save_leaves_no_half_set_goal() {
    let (state, chat) = bot_chat(Some("{\"stone_placed\":120}"));
    let store = crate::Store::new(state);
    let fields = std::collections::HashMap::from([("message".to_owned(), "/goal stone_placed >= 300".to_owned())]);
    let committed =
        crate::session_http::send_commit(&store, &chat, "", None, &fields, crate::store::scripted::refused, || {});
    assert!(matches!(committed, Ok(crate::store::Commit::NotSaved(_))));
    store
        .read(|state| {
            assert!(goal_of(state, &chat).is_none());
            assert!(!state.chats[0].messages.iter().any(|m| m.text.starts_with("/goal")));
        })
        .unwrap();
    let committed =
        crate::session_http::send_commit(&store, &chat, "", None, &fields, crate::store::scripted::durable, || {});
    assert!(matches!(committed, Ok(crate::store::Commit::Saved(_))));
    store.read(|state| assert!(goal_of(state, &chat).is_some())).unwrap();
}
