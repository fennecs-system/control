use super::*;
use crate::runtime::RunKind;
use crate::runtime::RunStatus;
use crate::storage;
use control_agent::{
    SANDBOX_PROBE_WAIT,
    cli::{HANDOFF_GRACE, handoff_grace_over},
};
use control_codex::{
    Credentials, PERMISSIONS, SANDBOX_PROBE_TIMED_OUT, UNKNOWN_FAILURE, capture_codex, container_spec,
    container_spec_scoped, mount_path, offline_probe, permissions, probe_detail, probe_nonce, read_report,
    sandbox_verdict, tail_reader,
};

/// The Codex exit check as the host applies it to the attempt.
fn finish_codex_tools(
    attempt: &mut crate::usage::Attempt,
    bridge: Option<(&Store, &str)>,
    generation: &str,
    host_finished: bool,
    unfinished: bool,
) -> Result<(), (control_agent::Status, String)> {
    let result = control_codex::finish_codex_tools(host_finished, unfinished).map(|()| String::new());
    crate::agent_host::finish(
        control_agent::Outcome::Launched { result, usage: None },
        attempt,
        bridge,
        generation,
        &control_agent::SignIn::from("codex login (on the host)".to_owned()),
    )
    .map(drop)
}
use control_effect::sync::Recv;
use std::{
    path::PathBuf,
    process::{Command, Stdio},
};

/// The scripted runtime: a turn's probe runs right after its workspace is prepared.
fn inline_spawner() -> Spawner {
    Spawner::new(Arc::new(control_effect::spawn::Inline::default()))
}
/// Test builds enable the `test-isolation` feature (`Cargo.toml`), so
/// with no `CONTROL_*_DIR` set every node directory is under the test root, and
/// no helper ever resolves the operator's real configuration or state.
#[test]
fn test_builds_never_resolve_operator_node_directories() {
    let root = crate::config::test_root();
    assert!(root.starts_with(std::env::temp_dir()));
    if std::env::var_os("CONTROL_STATE_DIR").is_none() {
        assert_eq!(crate::config::state_directory(), Ok(root.join("state")));
    }
    if std::env::var_os("CONTROL_CONFIG_DIR").is_none() {
        assert_eq!(crate::config::directory(), Ok(root.join("config")));
    }
    if std::env::var_os("CONTROL_CODEX_AUTH_FILE").is_none() {
        assert_eq!(crate::logins::codex_path(), Ok(root.join(".codex/auth.json")));
    }
    let operator = crate::config::operator_directories();
    let helpers = [
        (
            "config::directory",
            crate::config::directory().map_err(std::io::Error::other),
        ),
        (
            "config::state_directory",
            crate::config::state_directory().map_err(std::io::Error::other),
        ),
        (
            "config::state",
            crate::config::state("state.json").map_err(std::io::Error::other),
        ),
        ("outbox::path", control_delivery::path().map_err(std::io::Error::other)),
        ("history::path", crate::history::path(None)),
        ("packages::store", crate::packages::store()),
        (
            "runtime::workspace",
            crate::runtime::workspace("run").map_err(std::io::Error::other),
        ),
        (
            "codex credentials",
            crate::logins::codex_path().map_err(std::io::Error::other),
        ),
    ];
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        let credentials = crate::logins::codex_path().unwrap();
        assert!(
            !credentials.starts_with(home.join(".codex")),
            "Codex credentials resolved {}",
            credentials.display()
        );
    }
    for (name, path) in helpers {
        let path = path.unwrap();
        assert!(
            !operator.iter().any(|real| path.starts_with(real)),
            "{name} resolved {}",
            path.display()
        );
    }
}

#[test]
fn a_slow_sandbox_probe_is_reported_apart_from_an_isolation_failure() {
    use std::os::unix::process::ExitStatusExt;
    let exited = |code: i32| Recv::Item(Ok(std::process::ExitStatus::from_raw(code << 8)));
    assert_eq!(sandbox_verdict(Recv::Elapsed, || true), Err(SANDBOX_PROBE_TIMED_OUT));
    assert!(SANDBOX_PROBE_TIMED_OUT.contains(&format!("after {} s", SANDBOX_PROBE_WAIT.as_secs())));
    assert!(control_claude::PROBE_TIMED_OUT.contains(&format!("after {} s", SANDBOX_PROBE_WAIT.as_secs())));
    assert_eq!(sandbox_verdict(exited(0), || true), Ok(()));
    let failed = sandbox_verdict(exited(0), || false).unwrap_err();
    assert!(
        failed.starts_with("Credential isolation verification failed"),
        "{failed}"
    );
    assert!(
        sandbox_verdict(exited(41), || true)
            .unwrap_err()
            .contains("canary was readable")
    );
    assert!(
        sandbox_verdict(exited(42), || true)
            .unwrap_err()
            .contains("PID namespace")
    );
    for interrupted in [
        Recv::Cancelled,
        Recv::Closed,
        Recv::Item(Err(std::io::Error::other("lost"))),
    ] {
        assert_eq!(
            sandbox_verdict(interrupted, || true).unwrap_err(),
            failed,
            "an interrupted probe is not called a timeout"
        );
    }
}

#[test]
fn a_failed_sandbox_probe_reports_its_exit_result_file_and_stderr_tail() {
    use std::os::unix::process::ExitStatusExt;
    let status = |raw| Some(std::process::ExitStatus::from_raw(raw));
    let stale = b"bash: line 1: /workspace/probe-result: No such file or directory\n";
    assert_eq!(
        probe_detail(status(1 << 8), None, stale),
        "(exit code 1; result file missing; stderr tail: bash: line 1: /workspace/probe-result: No such file or directory)"
    );
    assert_eq!(
        probe_detail(status(9), Some(b"other"), b""),
        "(killed by signal 9; unexpected result file; stderr tail: (empty))"
    );
    assert!(probe_detail(None, None, b"").starts_with("(exit not observed;"));
    // Control characters cannot forge report lines, and only the end of a long stream is kept.
    let noisy = [b"\x1b[31mstart\r\n".as_slice(), &[b'x'; 2000], b"\nfinal error"].concat();
    let detail = probe_detail(status(0), Some(b"verified"), &noisy);
    assert!(
        !detail.contains(['\n', '\r', '\x1b']) && !detail.contains("start"),
        "{detail}"
    );
    assert!(
        detail.ends_with("x final error)") && detail.contains("stderr tail: …x"),
        "{detail}"
    );
    let long = vec![b'y'; 10_000];
    let kept = tail_reader(
        &crate::test_support::threads(),
        Some(std::io::Cursor::new([b"head".as_slice(), &long].concat())),
    )
    .recv()
    .unwrap();
    assert_eq!(kept, vec![b'y'; 4096]);
    assert_ne!(
        probe_nonce().unwrap(),
        probe_nonce().unwrap(),
        "each probe writes a fresh result name"
    );
}

#[test]
fn codex_tool_outcome_survives_activity_truncation_and_drains_final_results() {
    for completion in [None, Some("completed"), Some("failed")] {
        let mut lines = String::new();
        let mut append = |id: &str, kind: &str, status: &str| {
            lines.push_str(
                &serde_json::json!({"type":"item.updated", "item":{
                    "id":id, "type":kind, "tool":"control_room_post", "command":"test",
                    "status":status
                }})
                .to_string(),
            );
            lines.push('\n');
        };
        append("mcp1", "mcp_tool_call", "in_progress");
        for i in 0..100 {
            append(&format!("cmd{i}"), "command_execution", "completed");
        }
        if let Some(status) = completion {
            append("mcp1", "mcp_tool_call", status);
        }
        let mut tail = std::collections::VecDeque::new();
        let (_, unfinished, _) = capture_codex(lines.as_bytes(), |event| {
            tail.push_back(event);
            if tail.len() > 64 {
                tail.pop_front();
            }
        });
        assert_eq!(tail.len(), 64);
        assert_eq!(unfinished, completion.is_none());
        if completion.is_none() {
            assert!(tail.iter().all(|event| event.kind != "mcp_tool_call"));
        }
    }
}

#[test]
fn admission_captures_the_local_turn_limit_only_for_local_attempts() {
    for (backend, expected) in [
        (crate::backend::Backend::Local, Some(3600)),
        (crate::backend::Backend::Codex, None),
    ] {
        let mut state = State::default();
        let chat = crate::chat::create(&mut state);
        crate::chat::send(&mut state, &chat, "Set up", "test").unwrap();
        state.runtime.runs[0].target.backend = backend;
        checkpoint_next(&mut state, |_| Ok(())).unwrap();
        let attempt = &state.runtime.runs[0].attempts[0];
        assert_eq!(attempt.local_timeout_seconds, expected, "{backend:?}");
        assert_eq!(attempt.bot_timeout_seconds, Some(1200));
    }
}

#[test]
fn unfinished_codex_tool_prevents_success_without_publishing_or_retrying() {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    state.chats[0].workspace = Some("previous-output".into());
    crate::chat::send(&mut state, &chat, "Build", "test").unwrap();
    checkpoint_next(&mut state, |_| Ok(())).unwrap();
    let id = state.runtime.runs[0].id().as_str().to_owned();
    let attempt = state.runtime.runs[0].attempts[0].clone();
    let generation = attempt.workspace_id.clone().unwrap();
    record_activity_for(
        &mut state,
        &id,
        &generation,
        crate::usage::Activity {
            id: "item_1".into(),
            kind: "mcp_tool_call".into(),
            text: "control_room_post".into(),
            status: "in_progress".into(),
            output: String::new(),
        },
    );
    let shared = crate::store::Store::new(state);
    let mut attempt = attempt;
    let result = finish_codex_tools(&mut attempt, Some((&shared, &id)), &generation, false, true);
    assert!(matches!(&result, Err((control_agent::Status::Interrupted, _))));
    assert_eq!(
        attempt.termination,
        Some(crate::attempt_control::Termination::ProviderError)
    );
    let mut state = shared.guard().unwrap();
    commit(
        &mut state,
        &id,
        Action::Task,
        attempt,
        result.map(|()| "done".into()),
        false,
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(state.runtime.runs.len(), 1);
    assert_eq!(state.runtime.runs[0].status, RunStatus::Interrupted);
    assert_eq!(state.chats[0].workspace.as_deref(), Some("previous-output"));
    let events = crate::history::activity(Some(&chat), &state.runtime.runs[0].attempts[0]).unwrap();
    assert_eq!(events[0].status, "interrupted");
    assert!(events[0].output.contains("effect may already have happened"));
}

#[test]
fn codex_completion_distinguishes_finished_tools_and_host_handoffs() {
    for (kind, status, host_finished) in [
        ("mcp_tool_call", "completed", false),
        ("mcp_tool_call", "failed", false),
        ("command_execution", "in_progress", false),
        ("mcp_tool_call", "in_progress", true),
    ] {
        let mut state = State::default();
        let chat = crate::chat::create(&mut state);
        crate::chat::send(&mut state, &chat, "Build", "test").unwrap();
        checkpoint_next(&mut state, |_| Ok(())).unwrap();
        let id = state.runtime.runs[0].id().as_str().to_owned();
        let mut attempt = state.runtime.runs[0].attempts[0].clone();
        let generation = attempt.workspace_id.clone().unwrap();
        let event = crate::usage::Activity {
            id: "item_1".into(),
            kind: kind.into(),
            text: "tool".into(),
            status: "in_progress".into(),
            output: String::new(),
        };
        record_activity_for(&mut state, &id, &generation, event.clone());
        // The reader has drained its final completion before the exit guard runs.
        record_activity_for(
            &mut state,
            &id,
            &generation,
            crate::usage::Activity {
                status: status.into(),
                ..event
            },
        );
        let shared = crate::store::Store::new(state);
        assert!(
            finish_codex_tools(
                &mut attempt,
                Some((&shared, &id)),
                &generation,
                host_finished,
                kind == "mcp_tool_call" && status == "in_progress"
            )
            .is_ok()
        );
        assert!(attempt.termination.is_none());
        assert_eq!(
            shared.guard().unwrap().runtime.runs[0].attempts[0].activity[0].status,
            status
        );
    }
}

/// Live usage reaches the running attempt in state, fenced like activity, and
/// the monitor, run history and transcript show it before the attempt ends.
#[test]
fn running_usage_is_live_in_state_and_rendered_until_the_attempt_finishes() {
    use crate::usage::{Accounting, Tokens};
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &chat, "Build", "test").unwrap();
    checkpoint_next(&mut state, |_| Ok(())).unwrap();
    let id = state.runtime.runs[0].id().as_str().to_owned();
    let generation = state.runtime.runs[0].attempts[0].workspace_id.clone().unwrap();
    {
        let attempt = &mut state.runtime.runs[0].attempts[0];
        attempt.provider = "Local".into();
        attempt.model = "local:qwen-local".into();
    }
    let revision = state.chats.iter().find(|c| c.id == chat).unwrap().revision;
    let so_far = Tokens {
        input_tokens: 12000,
        cached_input_tokens: 11000,
        output_tokens: 300,
    };
    let usage = |tokens| control_ai::Usage {
        tokens: Some(tokens),
        complete: false,
        model: Some("qwen3-coder-30b".into()),
    };
    assert!(!record_usage_for(&mut state, &id, "stale-generation", usage(so_far)));
    assert_eq!(state.runtime.runs[0].attempts[0].tokens, None);
    assert!(record_usage_for(&mut state, &id, &generation, usage(so_far)));
    let attempt = &state.runtime.runs[0].attempts[0];
    assert_eq!(
        (attempt.tokens, attempt.accounting, attempt.reported_model.as_deref()),
        (Some(so_far), Accounting::Partial, Some("qwen3-coder-30b"))
    );
    assert!(
        state.chats.iter().find(|c| c.id == chat).unwrap().revision > revision,
        "open views refresh"
    );

    let monitor = crate::usage::render(&state);
    assert!(monitor.contains("Running now"), "{monitor}");
    assert!(
        monitor.contains(
            "local:qwen-local (served: qwen3-coder-30b)</td><td>12000</td><td>11000</td><td>300</td><td>so far"
        ),
        "{monitor}"
    );
    assert!(
        monitor
            .contains("running (totals so far): 1 · unknown attempts: 0 · partial (stopped mid-turn, lower bound): 0"),
        "{monitor}"
    );
    assert!(
        crate::history_view::page(
            &state,
            &crate::history_view::Filter {
                expand: true,
                ..Default::default()
            }
        )
        .contains("1 attempt(s) · 12000 input (11000 cached) · 300 output tokens so far")
    );
    let transcript = crate::chat::transcript(&state, &chat).unwrap().render();
    assert!(transcript.contains(">↑ 12,000 in (11,000 cached)</span> · <span title='300 output tokens so far; the attempt is still running'>↓ 300 out…</span>"), "{transcript}");

    // Finished: the attempt's own record replaces the live one.
    let attempt = &mut state.runtime.runs[0].attempts[0];
    attempt.status = crate::usage::AttemptStatus::Completed;
    attempt.record_usage(control_ai::Usage {
        tokens: Some(so_far),
        complete: true,
        model: None,
    });
    state.runtime.runs[0].status = RunStatus::Completed;
    assert!(
        !record_usage_for(&mut state, &id, &generation, usage(Tokens::default())),
        "a finished run takes no live usage"
    );
    let monitor = crate::usage::render(&state);
    assert!(!monitor.contains("Running now"));
    assert!(monitor.contains("running (totals so far): 0"));
    let transcript = crate::chat::transcript(&state, &chat).unwrap().render();
    assert!(
        transcript.contains("<span title='300 output tokens'>↓ 300 out</span>"),
        "{transcript}"
    );
}

#[test]
fn stale_codex_exit_cannot_interrupt_another_attempt() {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &chat, "Build", "test").unwrap();
    checkpoint_next(&mut state, |_| Ok(())).unwrap();
    let id = state.runtime.runs[0].id().as_str().to_owned();
    let attempt = state.runtime.runs[0].attempts[0].clone();
    let generation = attempt.workspace_id.clone().unwrap();
    record_activity_for(
        &mut state,
        &id,
        &generation,
        crate::usage::Activity {
            id: "item_1".into(),
            kind: "mcp_tool_call".into(),
            text: "tool".into(),
            status: "in_progress".into(),
            output: String::new(),
        },
    );
    let shared = crate::store::Store::new(state);
    interrupt_unfinished_tools(Some((&shared, &id)), "stale-generation");
    assert_eq!(
        shared.guard().unwrap().runtime.runs[0].attempts[0].activity[0].status,
        "in_progress"
    );
}

#[test]
fn both_adapters_can_commit_host_finished_handoff_without_a_final_model_reply() {
    use control_context::{
        turn_mailbox::{Disposition, Handoff, Mailbox},
        working_state::Payload,
    };
    for backend in [crate::backend::Backend::Codex, crate::backend::Backend::Claude] {
        for cancelled in [false, true] {
            let mut state = State::default();
            let chat = crate::chat::create(&mut state);
            crate::chat::send(&mut state, &chat, "Build", "test").unwrap();
            state.runtime.runs[0].target.backend = backend;
            checkpoint_next(&mut state, |_| Ok(())).unwrap();
            let id = state.runtime.runs[0].id().as_str().to_owned();
            let mut mailbox = Mailbox::default();
            mailbox
                .stage(
                    "yield".into(),
                    Handoff {
                        base_revision: 0,
                        payload: Payload {
                            subgoal: "Wait for dependency".into(),
                            ..Default::default()
                        },
                        processed: vec![],
                        resynchronised: vec![],
                        disposition: Disposition::Done,
                        progress: Some("Checkpoint ready".into()),
                    },
                    0,
                )
                .unwrap();
            state.runtime.runs[0].attempts[0].turn_mailbox = Some(Box::new(mailbox)).into();
            let mut attempt = state.runtime.runs[0].attempts[0].clone();
            attempt.explicit_timeout_seconds = Some(600);
            let shared = crate::store::Store::new(state);
            let decision = crate::attempt_control::poll(Some((&shared, &id)), &attempt, Duration::from_secs(600));
            let crate::attempt_control::Decision::Finish(summary) = decision else {
                panic!("host must finish accepted handoff");
            };
            let mut state = shared.guard().unwrap();
            if cancelled {
                state.runtime.runs[0].status = RunStatus::Cancelling;
            }
            attempt.artifact = Some("stopped-writer-checkpoint".into());
            commit(&mut state, &id, Action::Task, attempt, Ok(summary), false, |_| Ok(())).unwrap();
            assert_eq!(state.chats[0].workspace.is_some(), !cancelled);
            assert_eq!(
                state.chats[0].continuity.as_ref().unwrap().working.is_some(),
                !cancelled
            );
            assert_eq!(
                state.runtime.runs[0].status,
                if cancelled {
                    RunStatus::Cancelled
                } else {
                    RunStatus::Completed
                }
            );
        }
    }
}
#[test]
fn consumed_steering_does_not_drop_requested_continuation() {
    use control_context::{
        turn_mailbox::{Delivery, Disposition, Handoff, Range},
        working_state::Payload,
    };
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    state.chats[0].room = Some("general".into());
    crate::chat::send(&mut state, &chat, "Build the tool", "test").unwrap();
    crate::bots::command(&mut state, &chat, "on").unwrap();
    let trace = crate::turn_context::PlannedContext::prepare(&state, 0)
        .unwrap()
        .persist()
        .unwrap();
    checkpoint_prepared(&mut state, 0, Some(trace), None, None, |_| Ok(())).unwrap();
    crate::chat::send(&mut state, &chat, "/steer Keep the public API stable", "test").unwrap();
    let mailbox = state.runtime.runs[0].attempts[0].turn_mailbox.as_mut().unwrap();
    mailbox
        .deliver(
            "steering".into(),
            Delivery {
                ranges: vec![Range::Conversation {
                    chat: chat.clone(),
                    after: 1,
                    through: 2,
                }],
                gap: false,
                request: String::new(),
            },
        )
        .unwrap();
    mailbox
        .stage(
            "handoff".into(),
            Handoff {
                base_revision: 0,
                payload: Payload {
                    subgoal: "Finish the implementation".into(),
                    ..Default::default()
                },
                processed: vec!["steering".into()],
                resynchronised: vec![],
                disposition: Disposition::Continue,
                progress: None,
            },
            0,
        )
        .unwrap();
    let id = state.runtime.runs[0].id().as_str().to_owned();
    let mut attempt = state.runtime.runs[0].attempts[0].clone();
    attempt.artifact = Some("checkpoint".into());
    commit(
        &mut state,
        &id,
        Action::Task,
        attempt,
        Ok("Made progress; more work remains".into()),
        false,
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(state.runtime.runs[1].status, RunStatus::Completed);
    crate::bots::reconcile(&mut state, |_| Ok(())).unwrap();
    assert!(
        state
            .runtime
            .runs
            .iter()
            .any(|r| r.kind == RunKind::BotWake && r.status == RunStatus::Queued),
        "A committed continue was lost after consuming steering"
    );
}
#[test]
fn bot_activation_keeps_the_live_protocol_and_captures_only_the_next_admission() {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    state.chats[0].room = Some("general".into());
    crate::chat::send(&mut state, &chat, "Build a small tool and keep improving it", "test").unwrap();
    checkpoint_next(&mut state, |_| Ok(())).unwrap();
    let first = state.runtime.runs[0].id().as_str().to_owned();
    // Simulate an already running pre-continuity provider process.
    state.runtime.runs[0].attempts[0].context_trace = None;
    state.runtime.runs[0].attempts[0].turn_mailbox = None.into();
    state.collective.posts.push(
        crate::rooms::Post {
            room: "general".into(),
            text: "Old room history".into(),
            chat: Some("peer".into()),
            run: None,
            key: "old".into(),
            delivery: Default::default(),
        }
        .into(),
    );
    crate::bots::command(&mut state, &chat, "on").unwrap();
    assert!(state.runtime.runs[0].attempts[0].context_trace.is_none());
    assert!(state.runtime.runs[0].attempts[0].turn_mailbox.is_none());
    crate::bots::reconcile(&mut state, |_| Ok(())).unwrap();
    assert!(
        crate::scheduler::next(&state.runtime).is_none(),
        "one writer while the original session is active"
    );
    let mut attempt = state.runtime.runs[0].attempts[0].clone();
    attempt.artifact = Some("first-checkpoint".into());
    commit(
        &mut state,
        &first,
        Action::Task,
        attempt,
        Ok("Created /workspace/tool.rs".into()),
        false,
        |_| Ok(()),
    )
    .unwrap();
    let queued = crate::scheduler::next(&state.runtime).unwrap();
    let plan = crate::turn_context::PlannedContext::prepare(&state, queued).unwrap();
    let trace = plan.persist().unwrap();
    assert_eq!(
        checkpoint_prepared(&mut state, queued, Some(trace), None, None, |_| Ok(())),
        Some(queued)
    );
    let attempt = state.runtime.runs[queued].attempts.last().unwrap();
    assert!(
        attempt.turn_mailbox.as_ref().unwrap().baseline.iter().any(
            |range| matches!(range,control_context::turn_mailbox::Range::Room{room,through:1,..} if room=="general")
        )
    );
    let input = crate::turn_context::input(attempt).unwrap().unwrap();
    assert!(!input.contains("Old room history"));
    assert!(input.contains("Created /workspace/tool.rs"));
    assert!(input.contains(control_context::agent_policy::ACTIVE_SESSION_GUIDANCE));
}
#[test]
fn project_io_activity_is_live_without_holding_state_lock_and_retains_failures() {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &chat, "Read history", "test").unwrap();
    checkpoint_next(&mut state, |_| Ok(())).unwrap();
    let run = state.runtime.runs[0].id().as_str().to_owned();
    let generation = state.runtime.runs[0].attempts[0].workspace_id.clone().unwrap();
    let shared = crate::store::Store::new(state);
    let result = project_operation(
        Some((&shared, &run)),
        &generation,
        "project-prepare",
        "Preparing workspace",
        || {
            let state = shared.try_guard().expect("Project I/O must not hold the state lock");
            assert_eq!(state.runtime.runs[0].attempts[0].activity[0].status, "in_progress");
            Ok("ready")
        },
    )
    .unwrap();
    assert_eq!(result, "ready");
    assert_eq!(
        shared.guard().unwrap().runtime.runs[0].attempts[0].activity[0].status,
        "completed"
    );
    let error = project_operation(
        Some((&shared, &run)),
        &generation,
        "project-checkpoint",
        "Saving checkpoint",
        || Err::<(), _>(std::io::Error::other("disk full")),
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "disk full");
    let state = shared.guard().unwrap();
    let activity = &state.runtime.runs[0].attempts[0].activity;
    assert_eq!(activity.len(), 2);
    assert_eq!(activity[1].status, "failed");
    assert!(activity[1].output.lines().next().unwrap().ends_with('s'));
    assert!(activity[1].output.contains("disk full"));
    drop(state);
    project_operation(
        Some((&shared, &run)),
        &generation,
        "project-prepare",
        "Preparing workspace",
        || {
            shared.guard().unwrap().runtime.runs[0].status = RunStatus::Cancelling;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        shared.guard().unwrap().runtime.runs[0].attempts[0].activity[0].status,
        "cancelled"
    );
    shared.guard().unwrap().runtime.runs[0].status = RunStatus::Running;
    let error = project_operation(
        Some((&shared, &run)),
        &generation,
        "project-checkpoint",
        "Saving checkpoint",
        || {
            shared.guard().unwrap().runtime.runs[0].status = RunStatus::Cancelling;
            Err::<(), _>(std::io::Error::other("disk full"))
        },
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "disk full");
    assert_eq!(
        shared.guard().unwrap().runtime.runs[0].attempts[0].activity[1].status,
        "failed"
    );
}
#[test]
fn result_rollback_preserves_attempt_history_and_live_diagnostics() {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &chat, "Work", "test").unwrap();
    let historical = crate::usage::Attempt {
        status: crate::usage::AttemptStatus::Failed,
        workspace_id: Some("historical".into()),
        ..Default::default()
    };
    state.runtime.runs[0].attempts.push(historical.clone());
    checkpoint_next(&mut state, |_| Ok(())).unwrap();
    let id = state.runtime.runs[0].id().as_str().to_owned();
    record_activity(
        &mut state,
        &id,
        crate::usage::Activity {
            id: "command".into(),
            kind: "command_execution".into(),
            text: "cargo test".into(),
            output: "retained diagnostics".into(),
            status: "completed".into(),
        },
    );
    let mut attempt = state.runtime.runs[0].attempts.last().unwrap().clone();
    attempt.artifact = Some("published".into());
    let before = serde_json::to_vec(&state).unwrap();
    assert!(
        commit(
            &mut state,
            &id,
            Action::Task,
            attempt.clone(),
            Ok("done".into()),
            false,
            |_| Err(std::io::Error::other("disk full"))
        )
        .is_err()
    );
    assert_eq!(serde_json::to_vec(&state).unwrap(), before);
    commit(&mut state, &id, Action::Task, attempt, Ok("done".into()), false, |_| {
        Ok(())
    })
    .unwrap();
    assert_eq!(
        serde_json::to_value(&state.runtime.runs[0].attempts[0]).unwrap(),
        serde_json::to_value(historical).unwrap()
    );
    assert_eq!(
        crate::history::activity(
            state.runtime.runs[0].chat_id.as_deref(),
            &state.runtime.runs[0].attempts[1]
        )
        .unwrap()[0]
            .output,
        "retained diagnostics"
    );
    assert_eq!(state.chats[0].workspace.as_deref(), Some("published"));
}
#[test]
fn working_state_and_processed_receipts_publish_with_the_matching_workspace_only() {
    use control_context::{
        turn_mailbox::{Delivery, Disposition, Handoff, Mailbox, Range},
        working_state::Payload,
    };
    for failure in [
        None,
        Some(control_agent::Status::Failed),
        Some(control_agent::Status::Cancelled),
        Some(control_agent::Status::Interrupted),
    ] {
        let mut state = State::default();
        let chat = crate::chat::create(&mut state);
        crate::chat::send(&mut state, &chat, "Keep working toward the goal", "test").unwrap();
        state.chats[0].room = Some("general".into());
        crate::rooms::ensure_inbox(&mut state, &chat).unwrap();
        checkpoint_next(&mut state, |_| Ok(())).unwrap();
        for i in 0..8 {
            state.collective.posts.push(
                crate::rooms::Post {
                    room: "general".into(),
                    text: format!("event {i}"),
                    chat: None,
                    run: None,
                    key: String::new(),
                    delivery: Default::default(),
                }
                .into(),
            );
        }
        state.chats[0].continuity = Some(Box::new(crate::turn_context::Managed::default()));
        let run = &mut state.runtime.runs[0];
        let id = run.id().as_str().to_owned();
        let mut attempt = run.attempts[0].clone();
        attempt.artifact = Some("matching-workspace".into());
        let mut mailbox = Mailbox::default();
        mailbox
            .deliver(
                "receipt".into(),
                Delivery {
                    ranges: vec![Range::Room {
                        room: "general".into(),
                        after: 0,
                        through: 8,
                    }],
                    gap: false,
                    request: String::new(),
                },
            )
            .unwrap();
        mailbox
            .stage(
                "handoff".into(),
                Handoff {
                    base_revision: 0,
                    payload: Payload {
                        subgoal: "Continue building".into(),
                        ..Default::default()
                    },
                    processed: vec!["receipt".into()],
                    resynchronised: vec![],
                    disposition: Disposition::Continue,
                    progress: Some("Verified a useful milestone".into()),
                },
                0,
            )
            .unwrap();
        run.attempts[0].turn_mailbox = Some(Box::new(mailbox)).into();
        let before = serde_json::to_value(&state).unwrap();
        let outcome = || failure.map_or_else(|| Ok("Progress".into()), |status| Err((status, "diagnostics".into())));
        assert!(
            commit(&mut state, &id, Action::Task, attempt.clone(), outcome(), false, |_| {
                Err(std::io::Error::other("disk full"))
            })
            .is_err()
        );
        assert_eq!(
            serde_json::to_value(&state).unwrap(),
            before,
            "failed save restores draft, receipts and workspace together"
        );
        commit(&mut state, &id, Action::Task, attempt, outcome(), false, |_| Ok(())).unwrap();
        let working = state.chats[0].continuity.as_ref().unwrap().working.as_ref();
        if failure.is_none() {
            assert_eq!(working.unwrap().checkpoint, "matching-workspace");
            assert_eq!(working.unwrap().processed[0].through(), 8);
            assert_eq!(
                state.runtime.runs[0].attempts[0].task_progress(),
                Some("Verified a useful milestone")
            );
            assert_eq!(crate::rooms::inbox_cursor(&state, &chat), Some(8));
        } else {
            assert!(
                working.is_none(),
                "unsuccessful attempts retain a draft without processing receipts"
            );
            assert!(state.chats[0].workspace.is_none());
            assert!(
                state.runtime.runs[0].attempts[0]
                    .turn_mailbox
                    .as_ref()
                    .unwrap()
                    .accepted()
                    .is_some()
            );
            assert_eq!(crate::rooms::inbox_cursor(&state, &chat), Some(0));
        }
        crate::bots::reconcile(&mut state, |_| Ok(())).unwrap();
        assert!(!crate::bots::defined(&state, &chat));
        assert_eq!(
            state.runtime.runs.len(),
            1,
            "agent notes cannot enable unattended scheduling"
        );
    }
}
#[test]
fn consumed_steering_does_not_launch_twice_and_racing_input_stays_queued() {
    use control_context::{
        turn_mailbox::{Delivery, Disposition, Handoff, Mailbox, Range},
        working_state::Payload,
    };
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &chat, "Build the tool", "test").unwrap();
    checkpoint_next(&mut state, |_| Ok(())).unwrap();
    state.chats[0].continuity = Some(Box::new(crate::turn_context::Managed::default()));
    crate::chat::send(&mut state, &chat, "/steer Keep the API stable", "test").unwrap();
    let mut mailbox = Mailbox::default();
    mailbox.baseline.push(Range::Conversation {
        chat: chat.clone(),
        after: 0,
        through: 1,
    });
    mailbox
        .deliver(
            "steering".into(),
            Delivery {
                ranges: vec![Range::Conversation {
                    chat: chat.clone(),
                    after: 1,
                    through: 2,
                }],
                gap: false,
                request: String::new(),
            },
        )
        .unwrap();
    mailbox
        .stage(
            "handoff".into(),
            Handoff {
                base_revision: 0,
                payload: Payload {
                    subgoal: "Continue the goal".into(),
                    ..Default::default()
                },
                processed: vec!["steering".into()],
                resynchronised: vec![],
                disposition: Disposition::Continue,
                progress: None,
            },
            0,
        )
        .unwrap();
    state.runtime.runs[0].attempts[0].turn_mailbox = Some(Box::new(mailbox)).into();
    crate::chat::send(&mut state, &chat, "/steer Add a useful test too", "test").unwrap();
    let id = state.runtime.runs[0].id().as_str().to_owned();
    let mut attempt = state.runtime.runs[0].attempts[0].clone();
    attempt.artifact = Some("checkpoint".into());
    let before = serde_json::to_value(&state).unwrap();
    assert!(
        commit(
            &mut state,
            &id,
            Action::Task,
            attempt.clone(),
            Ok("Progress".into()),
            false,
            |_| Err(std::io::Error::other("disk full"))
        )
        .is_err()
    );
    assert_eq!(serde_json::to_value(&state).unwrap(), before);
    commit(
        &mut state,
        &id,
        Action::Task,
        attempt,
        Ok("Progress".into()),
        false,
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(state.runtime.runs[1].status, RunStatus::Completed);
    assert!(state.runtime.runs[1].result.contains(&id));
    assert_eq!(
        state.runtime.runs[2].status,
        RunStatus::Queued,
        "unseen steering must still run"
    );
}
#[test]
fn queue_mode_deferred_user_turn_is_never_retired_when_later_peer_callback_is_consumed() {
    use control_context::{
        turn_mailbox::{Disposition, Handoff, Mailbox, Range},
        working_state::Payload,
    };
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &chat, "/queue on", "test").unwrap();
    crate::chat::send(&mut state, &chat, "Build the tool", "test").unwrap();
    checkpoint_next(&mut state, |_| Ok(())).unwrap();
    state.chats[0].continuity = Some(Box::new(crate::turn_context::Managed::default()));
    // User queues a follow-up while Run 0 is active (deferred by queue_mode).
    crate::chat::send(&mut state, &chat, "Polish the CLI next", "test").unwrap();
    assert_eq!(state.runtime.runs[1].kind, crate::runtime::RunKind::Steering);
    // Later peer callback arrives after the deferred user message.
    let peer = crate::chat::continuation(
        &state,
        &chat,
        0,
        "Peer finished verification".into(),
        crate::runtime::RunKind::AgentCompletion,
        "agent-completion",
    )
    .unwrap();
    let peer_id = peer.id().as_str().to_owned();
    state.runtime.runs.push(peer);
    state.chats[0].messages.push(crate::chat::Message {
        speaker: control_context::agent_policy::MessageSpeaker::Control,
        text: "Peer finished verification".into(),
        run_id: Some(peer_id),
        reply: String::new(),
    });
    let mut mailbox = Mailbox::default();
    mailbox.baseline.push(Range::Conversation {
        chat: chat.clone(),
        after: 0,
        through: 2,
    });
    state.runtime.runs[0].attempts[0].turn_mailbox = Some(Box::new(mailbox)).into();
    let id = state.runtime.runs[0].id().as_str().to_owned();
    // Inbox delivers only the peer callback, advancing the delivery watermark past index 3.
    let delivered = crate::turn_context::inbox(&mut state, &id, |_| Ok(())).unwrap();
    assert!(delivered.contains("Peer finished verification"));
    assert!(!delivered.contains("Polish the CLI next"));
    let receipt = state.runtime.runs[0].attempts[0]
        .turn_mailbox
        .as_ref()
        .unwrap()
        .deliveries
        .keys()
        .next()
        .unwrap()
        .clone();
    state.runtime.runs[0].attempts[0]
        .turn_mailbox
        .as_mut()
        .unwrap()
        .stage(
            "handoff".into(),
            Handoff {
                base_revision: 0,
                payload: Payload {
                    subgoal: "Complete active turn".into(),
                    ..Default::default()
                },
                processed: vec![receipt],
                resynchronised: vec![],
                disposition: Disposition::Done,
                progress: None,
            },
            0,
        )
        .unwrap();
    let mut attempt = state.runtime.runs[0].attempts[0].clone();
    attempt.artifact = Some("checkpoint".into());
    commit(
        &mut state,
        &id,
        Action::Task,
        attempt,
        Ok("Active turn complete".into()),
        false,
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(
        state.runtime.runs[1].status,
        RunStatus::Queued,
        "deferred queue_mode user turn must stay queued and never be retired"
    );
    assert_eq!(
        state.runtime.runs[2].status,
        RunStatus::Completed,
        "consumed peer callback is retired cleanly"
    );
    assert_eq!(crate::scheduler::next(&state.runtime), Some(1));
}
#[test]
fn reports_keep_valid_utf8_prefixes_but_reject_malformed_files_and_links() {
    let root = crate::test_support::scratch("control-report");
    fs::create_dir(&root).unwrap();
    let path = root.join("report");
    for character in ["é", "猫", "🐶"] {
        for cut in 1..character.len() {
            let prefix = "a".repeat(64000 - cut);
            fs::write(&path, format!("{prefix}{character}tail")).unwrap();
            assert_eq!(read_report(&path).unwrap(), prefix);
        }
    }
    fs::write(&path, "é".repeat(32001)).unwrap();
    assert_eq!(read_report(&path).unwrap(), "é".repeat(32000));
    for bytes in [vec![0xff], vec![0xc3], {
        let mut bytes = vec![b'a'; 63999];
        bytes.push(0xc3);
        bytes
    }] {
        fs::write(&path, bytes).unwrap();
        assert!(read_report(&path).is_err());
    }
    std::os::unix::fs::symlink(&path, root.join("link")).unwrap();
    assert!(read_report(&root.join("link")).is_err());
    fs::remove_dir_all(root).unwrap();
}
#[test]
#[ignore = "run alone with isolated CONTROL_STATE_DIR and CONTROL_CONFIG_DIR; requests process-wide shutdown"]
fn isolated_supervisor_retains_intent_after_worker_panic() {
    fn panic_worker(_: &dyn control_isolation::Isolation, _: &Spawner, _: Store, _: Task) {
        panic!("Injected worker failure");
    }
    assert!(
        std::env::var("CONTROL_STATE_DIR")
            .unwrap()
            .contains("control-execution-qa")
    );
    assert!(crate::backend::Backend::Codex.image().is_none());
    assert!(crate::backend::Backend::Claude.image().is_none());
    storage::initialize().unwrap();
    let mut initial = State::default();
    let chat = crate::chat::create(&mut initial);
    crate::chat::send(&mut initial, &chat, "Work", "test").unwrap();
    storage::save(&mut initial).unwrap();
    let state = crate::store::Store::new(initial);
    let threads = start_with(
        state,
        crate::engine::isolation(),
        panic_worker,
        &crate::test_support::threads(),
    );
    let start = Instant::now();
    while !crate::shutdown::requested() {
        assert!(start.elapsed() < Duration::from_secs(10), "Panic was not supervised");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(threads.join().is_err());
    let saved: State = crate::config::read_state::<crate::State>(isize::MAX as usize)
        .unwrap()
        .unwrap();
    assert_eq!(saved.runtime.runs[0].status, RunStatus::Running);
    assert_eq!(saved.runtime.runs[0].attempts.len(), 1);
}
#[test]
fn overlapping_commits_rollback_only_their_own_conversation() {
    let mut state = State::default();
    for _ in 0..2 {
        let chat = crate::chat::create(&mut state);
        crate::chat::send(&mut state, &chat, "Work", "test").unwrap();
    }
    assert_eq!(checkpoint_next(&mut state, |_| Ok(())), Some(0));
    assert_eq!(checkpoint_next(&mut state, |_| Ok(())), Some(1));
    let mut attempts: Vec<_> = state.runtime.runs.iter().map(|r| r.attempts[0].clone()).collect();
    attempts[0].artifact = Some("output-a".into());
    attempts[1].artifact = Some("output-b".into());
    let ids: Vec<_> = state.runtime.runs.iter().map(|r| r.id().as_str().to_owned()).collect();
    commit(
        &mut state,
        &ids[1],
        Action::Task,
        attempts[1].clone(),
        Ok("B".into()),
        false,
        |_| Ok(()),
    )
    .unwrap();
    assert!(
        commit(
            &mut state,
            &ids[0],
            Action::Task,
            attempts[0].clone(),
            Ok("A".into()),
            false,
            |_| Err(std::io::Error::other("disk full"))
        )
        .is_err()
    );
    assert_eq!(state.chats[1].workspace.as_deref(), Some("output-b"));
    assert_eq!(state.runtime.runs[1].status, RunStatus::Completed);
    assert!(state.chats[0].workspace.is_none());
    assert_eq!(state.runtime.runs[0].status, RunStatus::Running);
    commit(
        &mut state,
        &ids[0],
        Action::Task,
        attempts[0].clone(),
        Ok("A".into()),
        false,
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(state.chats[0].workspace.as_deref(), Some("output-a"));
    assert_eq!(state.chats[1].workspace.as_deref(), Some("output-b"));
}

#[test]
#[ignore = "run alone with isolated CONTROL_STATE_DIR and CONTROL_CONFIG_DIR; requests process-wide shutdown"]
fn isolated_supervisor_overlaps_cancels_orders_and_joins() {
    // The real dispatcher, durable checkpoints and commit path, without model calls.
    fn execute(_: &dyn control_isolation::Isolation, _: &Spawner, state: Store, task: Task) {
        {
            let mut s = state.guard().unwrap();
            s.runtime.runs.get_mut(&task.0).unwrap().result = "entered".into();
            storage::save(&mut s).unwrap();
        }
        let marker = crate::config::state(&format!("release-{}", task.0)).unwrap();
        let started = Instant::now();
        while !marker.exists() && !crate::lifecycle::cancelled(Some((&state, &task.0))) {
            assert!(started.elapsed() < Duration::from_secs(20), "Test worker timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
        commit(
            &mut state.guard().unwrap(),
            &task.0,
            task.3,
            task.4,
            Ok("done".into()),
            crate::shutdown::requested(),
            storage::save,
        )
        .unwrap();
    }
    struct Stop;
    impl Drop for Stop {
        fn drop(&mut self) {
            crate::shutdown::request();
        }
    }
    let _stop = Stop;
    assert!(
        std::env::var("CONTROL_STATE_DIR")
            .unwrap()
            .contains("control-execution-qa")
    );
    assert!(crate::backend::Backend::Codex.image().is_none());
    assert!(crate::backend::Backend::Claude.image().is_none());
    storage::initialize().unwrap();
    let mut initial = State::default();
    let a = crate::chat::create(&mut initial);
    let b = crate::chat::create(&mut initial);
    let c = crate::chat::create(&mut initial);
    for chat in [&a, &a, &b, &c] {
        crate::chat::send(&mut initial, chat, "Work", "test").unwrap();
    }
    storage::save(&mut initial).unwrap();
    let ids: Vec<_> = initial
        .runtime
        .runs
        .iter()
        .map(|r| r.id().as_str().to_owned())
        .collect();
    let state = crate::store::Store::new(initial);
    let threads = start_with(
        state.clone(),
        crate::engine::isolation(),
        execute,
        &crate::test_support::threads(),
    );
    let wait = |expected: &[(usize, &str, Option<&str>)]| {
        let start = Instant::now();
        loop {
            let s = state.guard().unwrap();
            assert!(s.runtime.runs.iter().filter(|r| r.status.occupies_slot()).count() <= 2);
            if expected.iter().all(|(i, status, result)| {
                s.runtime.runs[*i].status == RunStatus::named(status)
                    && result.is_none_or(|r| s.runtime.runs[*i].result == r)
            }) {
                break;
            }
            drop(s);
            assert!(start.elapsed() < Duration::from_secs(10), "Dispatcher did not progress");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    wait(&[
        (0, "running", Some("entered")),
        (1, "queued", None),
        (2, "running", Some("entered")),
        (3, "queued", None),
    ]);
    {
        let mut s = state.guard().unwrap();
        crate::lifecycle::request_cancel(&mut s.runtime, &ids[2], &Actor::LocalOperator).unwrap();
        storage::save(&mut s).unwrap();
    }
    wake();
    wait(&[
        (0, "running", Some("entered")),
        (1, "queued", None),
        (2, "cancelled", None),
        (3, "running", Some("entered")),
    ]);
    fs::write(crate::config::state(&format!("release-{}", ids[0])).unwrap(), "release").unwrap();
    wait(&[
        (0, "completed", None),
        (1, "running", Some("entered")),
        (3, "running", Some("entered")),
    ]);
    {
        let mut s = state.guard().unwrap();
        crate::chat::send(&mut s, &a, "Keep queued", "test").unwrap();
        storage::save(&mut s).unwrap();
    }
    crate::shutdown::request();
    threads.join().unwrap();
    let s = state.guard().unwrap();
    assert_eq!(s.runtime.runs[1].status, RunStatus::Interrupted);
    assert_eq!(s.runtime.runs[3].status, RunStatus::Interrupted);
    assert_eq!(s.runtime.runs[4].status, RunStatus::Queued);
    let attempts: std::collections::HashSet<_> = s
        .runtime
        .runs
        .iter()
        .flat_map(|r| &r.attempts)
        .map(|a| &a.workspace_id)
        .collect();
    assert_eq!(attempts.len(), 4);
    let saved: State = crate::config::read_state::<crate::State>(isize::MAX as usize)
        .unwrap()
        .unwrap();
    assert_eq!(saved.runtime.runs[4].status, RunStatus::Queued);
    assert!(saved.runtime.runs.iter().all(|r| !r.status.occupies_slot()));
}
#[test]
#[ignore = "starts an isolated server and one authenticated model task; requires pinned images and CONTROL_QA_URL/CONTROL_QA_SERVER_BIN"]
fn live_signal_stops_active_worker_and_preserves_queued_turn() {
    live_shutdown(false);
}
#[test]
#[ignore = "starts an isolated server and two authenticated model tasks; requires pinned images and CONTROL_QA_URL/CONTROL_QA_SERVER_BIN"]
fn live_parallel_workers_cancel_independently_and_shutdown_cleanly() {
    live_shutdown(true);
}
fn live_shutdown(parallel: bool) {
    use serde_json::json;
    struct Server(std::process::Child);
    impl Drop for Server {
        fn drop(&mut self) {
            if self.0.try_wait().ok().flatten().is_some() {
                return;
            }
            unsafe {
                libc::kill(self.0.id() as libc::pid_t, libc::SIGTERM);
            }
            let start = Instant::now();
            while self.0.try_wait().ok().flatten().is_none() && start.elapsed() < Duration::from_secs(30) {
                std::thread::sleep(Duration::from_millis(50));
            }
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let url = std::env::var("CONTROL_QA_URL").expect("isolated server URL");
    let parsed = reqwest::Url::parse(&url).unwrap();
    assert_eq!(parsed.host_str(), Some("127.0.0.1"));
    let addr = format!("127.0.0.1:{}", parsed.port().unwrap());
    assert!(
        std::net::TcpStream::connect(&addr).is_err(),
        "QA port is already in use"
    );
    let binary = std::env::var("CONTROL_QA_SERVER_BIN").expect("built server binary");
    if let Some(previous) = crate::config::read_state::<crate::State>(isize::MAX as usize).unwrap() {
        assert!(
            previous.runtime.runs.is_empty(),
            "Use fresh QA state; an old queued turn must not dispatch during a repeated check"
        );
    }
    let mut server = Server(
        Command::new(binary)
            .arg("serve")
            .env("CONTROL_ADDR", addr)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(1))
        .build()
        .unwrap();
    let started = Instant::now();
    while !client
        .get(format!("{url}/health"))
        .send()
        .is_ok_and(|r| r.status().is_success())
    {
        assert!(started.elapsed() < Duration::from_secs(15), "QA server did not start");
        assert!(server.0.try_wait().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(50));
    }
    // Use the application's normal client; this test never reads or prints a credential.
    let mut hive = control_client::Hive::connect(&url.parse().unwrap()).unwrap();
    let mut tool = |name: &str, arguments: serde_json::Value| {
        let value = hive
            .rpc("tools/call", json!({"name":name,"arguments":arguments}))
            .unwrap();
        assert_ne!(value["isError"], true, "QA request refused");
        value["structuredContent"]["data"].clone()
    };
    let chat = tool("control_chat_create", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    tool(
        "control_chat_send",
        json!({"id":chat,"message":"Use one workspace shell command to run exactly: printf shutdown-proof > shutdown-proof.txt; sleep 90. Do not change other files or inspect credentials. Wait for the command."}),
    );
    let started = Instant::now();
    loop {
        let detail = tool("control_chat_read", json!({"id":chat}));
        let message = &detail["messages"][0];
        let executing = message["attempts"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|a| a["activity"].as_array().into_iter().flatten())
            .any(|event| {
                event["kind"] == "command_execution"
                    && ["running", "in_progress"].contains(&event["status"].as_str().unwrap_or(""))
                    && event["text"].as_str().is_some_and(|s| s.contains("sleep 90"))
            });
        let marker = message["attempts"]
            .as_array()
            .and_then(|a| a.last())
            .and_then(|a| a["workspace_id"].as_str())
            .and_then(|id| runtime::workspace(id).ok())
            .is_some_and(|workspace| workspace.join("shutdown-proof.txt").is_file());
        if executing && marker {
            break;
        }
        assert!(
            ["queued", "running"].contains(&message["status"].as_str().unwrap_or("")),
            "QA worker did not remain active"
        );
        assert!(
            started.elapsed() < Duration::from_secs(120),
            "model did not start the requested command"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    if parallel {
        let sibling = tool("control_chat_create", json!({}))["id"]
            .as_str()
            .unwrap()
            .to_owned();
        tool(
            "control_chat_send",
            json!({"id":sibling,"message":"Use one workspace shell command to run exactly: printf overlap-proof > overlap-proof.txt; sleep 90. Do not change other files or inspect credentials. Wait for the command."}),
        );
        let started = Instant::now();
        loop {
            let detail = tool("control_chat_read", json!({"id":sibling}));
            let message = &detail["messages"][0];
            let marker = message["attempts"]
                .as_array()
                .and_then(|a| a.last())
                .and_then(|a| a["workspace_id"].as_str())
                .and_then(|id| runtime::workspace(id).ok())
                .is_some_and(|workspace| workspace.join("overlap-proof.txt").is_file());
            assert_eq!(
                tool("control_chat_read", json!({"id":chat}))["messages"][0]["status"],
                "running",
                "First worker finished before overlap was established"
            );
            if marker && message["status"] == "running" {
                break;
            }
            assert!(
                ["queued", "running"].contains(&message["status"].as_str().unwrap_or("")),
                "Sibling worker failed"
            );
            assert!(started.elapsed() < Duration::from_secs(60), "Workers did not overlap");
            std::thread::sleep(Duration::from_millis(100));
        }
        tool("control_chat_send", json!({"id":sibling,"message":"/cancel"}));
        let started = Instant::now();
        loop {
            let detail = tool("control_chat_read", json!({"id":sibling}));
            if detail["messages"][0]["status"] == "cancelled" {
                let id = detail["messages"][0]["attempts"].as_array().unwrap().last().unwrap()["workspace_id"]
                    .as_str()
                    .unwrap();
                let names = crate::engine::query(&[
                    "ps",
                    "--all",
                    "--format",
                    "{{.Names}}",
                    "--filter",
                    &format!("name=control-{id}"),
                ])
                .unwrap();
                assert!(names.trim().is_empty(), "Cancelled sibling still has a container");
                break;
            }
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "Sibling cancellation timed out"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(
            tool("control_chat_read", json!({"id":chat}))["messages"][0]["status"],
            "running"
        );
    }
    tool(
        "control_chat_send",
        json!({"id":chat,"message":"Follow up after this task."}),
    );
    assert_eq!(unsafe { libc::kill(server.0.id() as libc::pid_t, libc::SIGTERM) }, 0);
    let started = Instant::now();
    loop {
        if let Some(status) = server.0.try_wait().unwrap() {
            assert!(status.success(), "server shutdown failed");
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "active worker shutdown timed out"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let state: State = crate::config::read_state::<crate::State>(isize::MAX as usize)
        .unwrap()
        .unwrap();
    let chat = state.chats.iter().find(|c| c.id == chat).unwrap();
    assert!(chat.workspace.is_none());
    assert_eq!(chat.messages.len(), 2);
    let run = state
        .runtime
        .runs
        .iter()
        .find(|r| chat.messages[0].run_id.as_deref() == Some(r.id().as_str()))
        .unwrap();
    assert_eq!(run.status, RunStatus::Interrupted);
    let attempt = run.attempts.last().unwrap();
    assert!(!attempt.activity.is_empty());
    let id = attempt.workspace_id.as_ref().unwrap();
    assert!(runtime::workspace(id).unwrap().join("shutdown-proof.txt").is_file());
    let next = state
        .runtime
        .runs
        .iter()
        .find(|r| chat.messages[1].run_id.as_deref() == Some(r.id().as_str()))
        .unwrap();
    assert_eq!(next.status, RunStatus::Queued);
    assert!(next.attempts.is_empty());
    let names = crate::engine::query(&[
        "ps",
        "--all",
        "--format",
        "{{.Names}}",
        "--filter",
        &format!("name=control-{id}"),
    ])
    .unwrap();
    assert!(names.trim().is_empty(), "attempt still has a container");
}
#[test]
fn failed_discord_design_answer_restores_question_and_delivery_checkpoint() {
    let (mut state, id) = crate::design::tests::paused();
    let before = serde_json::to_vec(&state).unwrap();
    assert!(
        receive_with_save(
            &mut state,
            &id,
            "fixture-answer".into(),
            |state, tx| crate::chat::send_queued(state, &id, "2", "test", tx).map_err(crate::chat::fixed),
            |_: &mut State| Err(std::io::Error::other("disk full"))
        )
        .is_err()
    );
    assert_eq!(serde_json::to_vec(&state).unwrap(), before);
    assert!(
        receive_with_save(
            &mut state,
            &id,
            "fixture-answer".into(),
            |state, tx| crate::chat::send_queued(state, &id, "2", "test", tx).map_err(crate::chat::fixed),
            |_: &mut State| Ok(())
        )
        .is_ok()
    );
    assert_eq!(state.runtime.runs[0].status, RunStatus::Continued);
    assert_eq!(*state.discord_seen, vec!["fixture-answer"]);
}
#[test]
fn failed_discord_bot_commands_leave_no_bot_or_inbox() {
    let mut state = State::default();
    let id = crate::chat::create(&mut state);
    state.chats[0].room = Some("general".into());
    crate::chat::send(&mut state, &id, "Watch the farm", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Completed;
    let before = serde_json::to_vec(&state).unwrap();
    assert!(
        receive_with_save(
            &mut state,
            &id,
            "fixture-bot".into(),
            |state, tx| crate::chat::send_queued(state, &id, "/bot on", "test", tx).map_err(crate::chat::fixed),
            |_: &mut State| Err(std::io::Error::other("disk full"))
        )
        .is_err()
    );
    assert_eq!(serde_json::to_vec(&state).unwrap(), before);
    assert!(!crate::bots::defined(&state, &id));
    assert!(
        receive_with_save(
            &mut state,
            &id,
            "fixture-bot".into(),
            |state, tx| crate::chat::send_queued(state, &id, "/bot on", "test", tx).map_err(crate::chat::fixed),
            |_: &mut State| Ok(())
        )
        .is_ok()
    );
    assert!(crate::bots::defined(&state, &id));
}
#[test]
fn shutdown_fences_success_preserves_diagnostics_queue_and_checkpoint() {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    state.chats[0].workspace = Some("previous-output".into());
    crate::chat::send(&mut state, &chat, "Build", "test").unwrap();
    checkpoint_next(&mut state, |_| Ok(())).unwrap();
    let id = state.runtime.runs[0].id().as_str().to_owned();
    let mut attempt = state.runtime.runs[0].attempts[0].clone();
    attempt.artifact = Some("uncommitted-output".into());
    let event = crate::usage::Activity {
        id: "command".into(),
        kind: "command_execution".into(),
        text: "build".into(),
        output: "retained diagnostics".into(),
        status: "completed".into(),
    };
    record_activity_for(&mut state, &id, attempt.workspace_id.as_deref().unwrap(), event);
    crate::chat::send(&mut state, &chat, "Next turn", "test").unwrap();
    let before = serde_json::to_vec(&state).unwrap();
    assert!(
        commit(
            &mut state,
            &id,
            Action::Task,
            attempt.clone(),
            Ok("done".into()),
            true,
            |_: &mut State| Err(std::io::Error::other("disk full"))
        )
        .is_err()
    );
    assert_eq!(serde_json::to_vec(&state).unwrap(), before);
    commit(&mut state, &id, Action::Task, attempt, Ok("done".into()), true, |_| {
        Ok(())
    })
    .unwrap();
    assert_eq!(state.runtime.runs[0].status, RunStatus::Interrupted);
    assert_eq!(
        crate::history::activity(
            state.runtime.runs[0].chat_id.as_deref(),
            &state.runtime.runs[0].attempts[0]
        )
        .unwrap()[0]
            .output,
        "retained diagnostics"
    );
    assert_eq!(state.runtime.runs[1].status, RunStatus::Queued);
    assert!(state.runtime.runs[1].attempts.is_empty());
    assert_eq!(state.chats[0].workspace.as_deref(), Some("previous-output"));
    assert_eq!(state.chats[0].messages.len(), 2);
}
#[test]
fn failed_result_checkpoint_restores_state_and_can_be_retried_or_cancelled() {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &chat, "Build", "test").unwrap();
    checkpoint_next(&mut state, |_| Ok(())).unwrap();
    let id = state.runtime.runs[0].id().as_str().to_owned();
    let mut attempt = state.runtime.runs[0].attempts[0].clone();
    attempt.artifact = Some("new-output".into());
    let before = serde_json::to_vec(&state).unwrap();
    assert!(
        commit(
            &mut state,
            &id,
            Action::Task,
            attempt.clone(),
            Ok("done".into()),
            false,
            |_: &mut State| Err(std::io::Error::other("disk full"))
        )
        .is_err()
    );
    assert_eq!(serde_json::to_vec(&state).unwrap(), before);
    state.runtime.runs[0].status = RunStatus::Cancelling;
    assert!(
        commit(
            &mut state,
            &id,
            Action::Task,
            attempt,
            Ok("done".into()),
            false,
            |_: &mut State| Ok(())
        )
        .is_ok()
    );
    assert_eq!(state.runtime.runs[0].status, RunStatus::Cancelled);
    assert!(state.chats[0].workspace.is_none());
}
#[test]
fn design_continuation_restores_pause_before_queued_followups_and_keeps_baseline() {
    let (mut state, chat) = crate::design::tests::paused();
    crate::chat::send(&mut state, &chat, "/steer Add tests", "test").unwrap();
    assert!(checkpoint_next(&mut state, |_| Ok(())).is_none());
    crate::chat::send(&mut state, &chat, "2", "test").unwrap();
    let index = checkpoint_next(&mut state, |_| Ok(())).unwrap();
    assert_eq!(index, 2);
    assert_eq!(
        state.runtime.runs[index].attempts[0].parent_artifact.as_deref(),
        Some("paused-workspace")
    );
    assert_eq!(
        state.runtime.runs[index]
            .continuation
            .as_ref()
            .unwrap()
            .published_parent
            .as_deref(),
        Some("last-good")
    );
    assert_eq!(state.chats[0].workspace.as_deref(), Some("last-good"));
}
#[test]
fn failed_discord_cancel_checkpoint_preserves_run_and_retryable_delivery() {
    for status in ["queued", "running"] {
        let mut state = State::default();
        let id = crate::chat::create(&mut state);
        crate::chat::send(&mut state, &id, "Keep my work", "test").unwrap();
        state.runtime.runs[0].status = RunStatus::named(status);
        state.runtime.runs[0].result = "Existing progress".into();
        let before = serde_json::to_vec(&state).unwrap();
        assert!(
            receive_with_save(
                &mut state,
                &id,
                "fixture-message".into(),
                |state, tx| crate::chat::send_queued(state, &id, "/cancel", "test", tx).map_err(crate::chat::fixed),
                |_: &mut State| Err(std::io::Error::other("disk full"))
            )
            .is_err()
        );
        assert_eq!(serde_json::to_vec(&state).unwrap(), before);
        assert!(
            receive_with_save(
                &mut state,
                &id,
                "fixture-message".into(),
                |state, tx| crate::chat::send_queued(state, &id, "/cancel", "test", tx).map_err(crate::chat::fixed),
                |_: &mut State| Ok(())
            )
            .is_ok()
        );
        assert_eq!(*state.discord_seen, ["fixture-message"]);
        assert_eq!(
            state.runtime.runs[0].status,
            if status == "queued" {
                RunStatus::Cancelled
            } else {
                RunStatus::Cancelling
            }
        );
    }
}
#[test]
fn improvement_followups_and_ordinary_tasks_use_separate_workspace_lineages() {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    state.chats[0].workspace = Some("ordinary-files".into());
    state.chats[0].improve_workspace = Some("source-files".into());
    crate::chat::send(&mut state, &chat, "/improve discuss this design", "test").unwrap();
    checkpoint_next(&mut state, |_| Ok(())).unwrap();
    assert_eq!(
        state.runtime.runs[0].attempts[0].parent_artifact.as_deref(),
        Some("source-files")
    );
    state.runtime.runs[0].status = RunStatus::Completed;
    crate::chat::send(&mut state, &chat, "/improve off", "test").unwrap();
    crate::chat::send(&mut state, &chat, "Continue my project", "test").unwrap();
    checkpoint_next(&mut state, |_| Ok(())).unwrap();
    assert_eq!(
        state.runtime.runs[1].attempts[0].parent_artifact.as_deref(),
        Some("ordinary-files")
    );
}
#[test]
fn child_uses_frozen_task_checkpoint_and_unique_writable_attempt() {
    let mut state = State::default();
    let parent = crate::chat::create(&mut state);
    state.chats[0].workspace = Some("published-task".into());
    state.chats[0].improve_workspace = Some("private-source".into());
    let child = crate::chat::fork(&mut state, &parent, "Inspect files", "test").unwrap();
    state.chats[0].workspace = Some("later-parent-output".into());
    checkpoint_next(&mut state, |_| Ok(())).unwrap();
    let attempt = &state.runtime.runs[0].attempts[0];
    assert_eq!(attempt.parent_artifact.as_deref(), Some("published-task"));
    assert!(
        attempt
            .workspace_id
            .as_deref()
            .unwrap()
            .starts_with(state.runtime.runs[0].id().as_str())
    );
    assert_eq!(state.runtime.runs[0].chat_id.as_deref(), Some(child.as_str()));
    assert_eq!(state.runtime.runs[0].action, Action::Task);
    assert_eq!(state.chats[0].workspace.as_deref(), Some("later-parent-output"));
    assert!(state.chats[1].improve_workspace.is_none());
}
#[test]
fn retry_cannot_rebind_to_an_added_folder_when_both_checkpoint_heads_are_empty() {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    state.chats[0].project = Some(crate::projects::Project {
        grant: Some("old-grant".into()),
        ..Default::default()
    });
    crate::chat::send(&mut state, &chat, "List files", "test").unwrap();
    checkpoint_next(&mut state, |_| Ok(())).unwrap();
    state.runtime.runs[0].status = RunStatus::Queued;
    state.chats[0].project.as_mut().unwrap().grant = Some("new-grant".into());
    assert!(checkpoint_next(&mut state, |_| Ok(())).is_none());
    assert_eq!(state.runtime.runs[0].status, RunStatus::Blocked);
    assert_eq!(state.runtime.runs[0].attempts[0].project.as_deref(), Some("old-grant"));
}
#[test]
fn followups_capture_workspace_at_dispatch_and_retries_keep_their_parent() {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &chat, "First", "test").unwrap();
    crate::chat::send(&mut state, &chat, "Second", "test").unwrap();
    assert_eq!(checkpoint_next(&mut state, |_| Ok(())), Some(0));
    assert!(state.runtime.runs[0].attempts[0].parent_artifact.is_none());
    state.runtime.runs[0].status = RunStatus::Completed;
    state.chats[0].workspace = Some("first-artifact".into());
    assert_eq!(checkpoint_next(&mut state, |_| Ok(())), Some(1));
    assert_eq!(
        state.runtime.runs[1].attempts[0].parent_artifact.as_deref(),
        Some("first-artifact")
    );
    state.runtime.runs[1].status = RunStatus::Failed;
    crate::chat::send(&mut state, &chat, "Third", "test").unwrap();
    let retry = state.runtime.runs[1].id().as_str().to_owned();
    state.runtime.retry(&retry);
    assert_eq!(checkpoint_next(&mut state, |_| Ok(())), Some(2));
    state.runtime.runs[2].status = RunStatus::Completed;
    state.chats[0].workspace = Some("third-artifact".into());
    let bytes = serde_json::to_vec(&state).unwrap();
    let mut restored: State = serde_json::from_slice(&bytes).unwrap();
    // A later turn published: the retry is refused before any model run.
    assert_eq!(checkpoint_next(&mut restored, |_| Ok(())), None);
    assert_eq!(restored.runtime.runs[1].status, RunStatus::Blocked);
    assert!(restored.runtime.runs[1].result.contains("Send a new message"));
    assert_eq!(restored.runtime.runs[1].attempts.len(), 1);
    restored.chats[0].workspace = Some("first-artifact".into());
    restored.runtime.runs[1].status = RunStatus::Queued;
    assert_eq!(checkpoint_next(&mut restored, |_| Ok(())), Some(1));
    assert_eq!(
        restored.runtime.runs[1].attempts[1].parent_artifact.as_deref(),
        Some("first-artifact")
    );
}
#[test]
fn activity_updates_keep_attempt_identity_and_bounded_history() {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &chat, "Check build", "test").unwrap();
    checkpoint_next(&mut state, |_| Ok(())).unwrap();
    let old_generation = state.runtime.runs[0].attempts[0].workspace_id.clone().unwrap();
    let run = state.runtime.runs[0].id().as_str().to_owned();
    let event = |id: usize, status: &str| crate::usage::Activity {
        id: id.to_string(),
        kind: "command_execution".into(),
        text: "cargo check".into(),
        output: String::new(),
        status: status.into(),
    };
    let revision = state.chats[0].revision;
    record_activity(&mut state, &run, event(0, "running"));
    record_activity(&mut state, &run, event(0, "completed"));
    assert_eq!(state.runtime.runs[0].attempts[0].activity.len(), 1);
    assert_eq!(state.runtime.runs[0].attempts[0].activity[0].status, "completed");
    assert_eq!(state.chats[0].revision, revision + 2);
    for id in 1..70 {
        record_activity(&mut state, &run, event(id, "completed"));
    }
    assert_eq!(state.runtime.runs[0].attempts[0].activity.len(), 64);
    state.runtime.runs[0].status = RunStatus::Failed;
    state.runtime.retry(&run);
    assert!(!record_activity_for(
        &mut state,
        &run,
        &old_generation,
        event(99, "completed")
    ));
    checkpoint_next(&mut state, |_| Ok(())).unwrap();
    let revision = state.chats[0].revision;
    assert!(!record_activity_for(
        &mut state,
        &run,
        &old_generation,
        event(99, "completed")
    ));
    assert_eq!(state.chats[0].revision, revision);
    assert!(state.runtime.runs[0].attempts[1].activity.is_empty());
    record_activity(&mut state, &run, event(0, "running"));
    assert_eq!(state.runtime.runs[0].attempts[0].activity.len(), 64);
    assert_eq!(state.runtime.runs[0].attempts[1].activity.len(), 1);
}
#[test]
fn failed_checkpoint_preserves_queue_and_dispatches_after_recovery() {
    let mut state = State::default();
    state.runtime.model = Some("queued-model".into());
    state
        .runtime
        .enqueue_for(
            "Check a file".into(),
            RunKind::Task,
            "website",
            Actor::LocalOperator,
            Action::Task,
        )
        .unwrap();
    state.runtime.model = Some("later-model".into());
    assert!(checkpoint_next(&mut state, |_| Err(std::io::Error::other("simulated full disk"))).is_none());
    assert_eq!(state.runtime.runs[0].status, RunStatus::Queued);
    assert!(state.runtime.runs[0].attempts.is_empty());
    assert_eq!(checkpoint_next(&mut state, |_| Ok(())), Some(0));
    assert_eq!(state.runtime.runs[0].status, RunStatus::Running);
    assert_eq!(state.runtime.runs[0].attempts.len(), 1);
    assert_eq!(state.runtime.runs[0].attempts[0].model, "queued-model");
}
#[test]
fn user_workspace_has_no_control_source_or_configuration() {
    let root = crate::test_support::scratch("control-user-scope");
    let baseline = root.join("baseline");
    let workspace = root.join("workspace");
    prepare_workspace(Workspace::User, &baseline, &workspace).unwrap();
    assert_eq!(fs::read_dir(&baseline).unwrap().count(), 0);
    assert_eq!(fs::read_dir(&workspace).unwrap().count(), 0);
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn source_workspace_snapshots_required_build_inputs_and_explains_failures() {
    let root = crate::test_support::scratch("control-source-workspace");
    let source = root.join("source");
    fs::create_dir_all(source.join("src")).unwrap();
    fs::create_dir_all(source.join("hosting")).unwrap();
    fs::write(source.join("src/main.rs"), "fn main() {}").unwrap();
    fs::write(source.join("build.rs"), "fn main() {}").unwrap();
    fs::write(source.join("hosting/worker-seccomp.json"), "{}").unwrap();
    fs::write(source.join("hosting/.env"), "fake-secret").unwrap();
    fs::write(source.join(".env"), "fake-secret").unwrap();
    let baseline = root.join("baseline");
    let workspace = root.join("workspace");
    prepare_source_workspace(&source, &baseline, &workspace).unwrap();
    for directory in [&baseline, &workspace] {
        assert!(directory.join("src/main.rs").is_file());
        assert!(directory.join("build.rs").is_file());
        assert!(directory.join("hosting/worker-seccomp.json").is_file());
        assert!(!directory.join(".env").exists());
        assert!(!directory.join("hosting/.env").exists());
    }
    let blocked = root.join("blocked");
    fs::write(&blocked, "preserve me").unwrap();
    assert!(
        prepare_source_workspace(&source, &blocked, &root.join("never-created"))
            .unwrap_err()
            .to_string()
            .contains("snapshot the configured Control checkout")
    );
    assert!(!root.join("never-created").exists());
    assert_eq!(fs::read(&blocked).unwrap(), b"preserve me");
    assert!(
        prepare_source_workspace(&source, &root.join("second-baseline"), &blocked)
            .unwrap_err()
            .to_string()
            .contains("copy the source snapshot")
    );
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn untrusted_jobs_are_rejected_before_container_or_credential_access() {
    let engine = control_isolation::scripted::Scripted::new(|_: &_| {
        control_isolation::scripted::Answer::Refuse("no engine".into())
    });
    let result = execute(
        &engine,
        &inline_spawner(),
        "test",
        "modify Control",
        &Actor::Unknown,
        Action::Improve,
        &mut crate::usage::Attempt::new(),
        None,
        Engine::Unchecked,
    );
    assert!(matches!(result, Err((control_agent::Status::Blocked, _))));
    assert!(engine.calls().is_empty(), "no container request was made");
}

#[test]
fn judge_dispatch_captures_readonly_policy_and_cannot_publish_a_development_head() {
    let mut state = State::default();
    let id = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &id, "Review this source", "test").unwrap();
    let root = state.runtime.runs[0].id().as_str().to_owned();
    state.runtime.runs[0].persona = Some(crate::delegation::Persona {
        role: crate::delegation::Role::Judge,
        root: root.clone(),
        depth: 1,
        parent: Some("parent".into()),
        bundle: None,
    });
    state.chats[0].workspace = Some("immutable-source".into());
    let index = checkpoint_next(&mut state, |_| Ok(())).unwrap();
    let mut attempt = state.runtime.runs[index].attempts[0].clone();
    assert!(attempt.review_only);
    assert_eq!(attempt.parent_artifact.as_deref(), Some("immutable-source"));
    // A successful review has no published source output.
    attempt.artifact = Some("must-not-publish".into());
    commit(
        &mut state,
        &root,
        Action::Task,
        attempt,
        Ok("Review evidence".into()),
        false,
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(state.chats[0].workspace.as_deref(), Some("immutable-source"));
    assert!(state.chats[0].improve_workspace.is_none());
}

#[test]
#[ignore = "requires a locally pinned worker image and Linux container engine; empty canary, no model calls"]
fn live_offline_probe_passes_on_consecutive_runs() {
    // Consecutive doctor probes reuse one directory; Docker Desktop failed every
    // other one while each probe recreated the same result name.
    let image = std::env::var("CONTROL_QA_IMAGE").expect("Set CONTROL_QA_IMAGE to a pinned image ID");
    for run in 0..6 {
        offline_probe(
            &crate::agent_host::ThisNode(&crate::test_support::threads()),
            crate::engine::isolation(),
            &image,
        )
        .unwrap_or_else(|reason| panic!("probe {run}: {reason}"));
    }
}

#[test]
#[ignore = "requires a locally pinned worker image and Linux container engine; no model calls"]
fn live_judge_source_is_readonly_in_both_execution_adapters() {
    use std::os::unix::fs::MetadataExt;
    let image = std::env::var("CONTROL_QA_IMAGE").expect("Set CONTROL_QA_IMAGE to a pinned image ID");
    assert!(runtime::pinned_image(&image));
    let root = crate::test_support::scratch("control-judge-qa");
    let source = root.join("source");
    let scratch = root.join("scratch");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir(&scratch).unwrap();
    fs::write(source.join("code.txt"), "immutable-source").unwrap();
    let meta = fs::metadata(&root).unwrap();
    let auth = Credentials {
        path: root.join("synthetic-auth.json"),
        uid: meta.uid(),
        gid: meta.gid(),
        write: control_agent::Write::ReadOnly,
        relay: None,
    };
    fs::write(&auth.path, b"{}").unwrap();
    let policy = root.join("seccomp.json");
    fs::write(&policy, include_bytes!("../../hosting/worker-seccomp.json")).unwrap();
    let name = crate::test_support::unique("control-judge-codex-qa");
    let spec = permissions(container_spec_scoped(
        &image,
        &name,
        &scratch,
        &auth,
        &policy,
        "synthetic-qa-node",
        Some(&source),
    )
    .unwrap()
    .args(["codex", "sandbox", "-P", "control"]))
    .args(["--","bash","-c","set -eu; test \"$(cat /review/code.txt)\" = immutable-source; if printf poisoned > /review/code.txt 2>/dev/null; then exit 42; fi; printf scratch-ok > /workspace/result; printf tmp-ok > /tmp/result"]);
    let output = crate::engine::isolation()
        .spawn(
            &spec,
            control_isolation::Streams::new(
                control_isolation::Stream::Null,
                control_isolation::Stream::Piped,
                control_isolation::Stream::Piped,
            ),
        )
        .unwrap()
        .wait_with_output()
        .unwrap();
    assert!(
        output.status.success(),
        "Synthetic judge mount probe failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read_to_string(source.join("code.txt")).unwrap(), "immutable-source");
    assert_eq!(fs::read_to_string(scratch.join("result")).unwrap(), "scratch-ok");
    let result=crate::host_shell::shell_scoped(&crate::test_support::threads(), crate::engine::isolation(), &image,&crate::test_support::unique("control-judge-claude-qa"),"synthetic-qa-node",&source,"set -eu; if printf poisoned > /workspace/code.txt 2>/dev/null; then exit 42; fi; printf tmp-ok > /tmp/result; cat /workspace/code.txt",true).unwrap();
    assert_eq!(result["exit_code"], 0);
    assert_eq!(result["stdout"], "immutable-source");
    assert_eq!(fs::read_to_string(source.join("code.txt")).unwrap(), "immutable-source");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn credentials_are_readonly_mounts_and_never_environment_values() {
    let auth = Credentials {
        path: PathBuf::from("/private/auth.json"),
        uid: 502,
        gid: 20,
        write: control_agent::Write::ReadOnly,
        relay: None,
    };
    let spec = container_spec(
        "sha256:test",
        "control-test",
        Path::new("/private/workspace"),
        &auth,
        Path::new("hosting/worker-seccomp.json"),
        "test-node",
    )
    .unwrap();
    let args = crate::engine::golden::run(&spec);
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    assert!(args.contains(&"type=bind,src=/private/auth.json,dst=/home/agent/.codex/auth.json,readonly"));
    assert!(!args.iter().any(|s| s.contains("API_KEY") || s.contains("ACCESS_TOKEN")));
    assert!(
        !control_isolation::Docker::scrubbed()
            .get_envs()
            .any(|(name, _)| name == "CODEX_API_KEY" || name == "OPENAI_API_KEY" || name == "CODEX_ACCESS_TOKEN")
    );
    assert!(!args.contains(&"--privileged"));
    assert!(args.contains(&"--interactive"));
    assert!(!args.contains(&"--security-opt=seccomp=unconfined"));
    assert!(PERMISSIONS.contains(&"approval_policy=\"never\""));
}

#[test]
fn diagnostics_return_fixed_messages_without_echoing_secret_text() {
    let worker_failure = |bytes: &[u8]| {
        control_codex::diagnose(bytes).message(&control_agent::SignIn::from("codex login (on the host)".to_owned()))
    };
    let failure = worker_failure(b"401 Unauthorized bearer fake-secret-for-test");
    assert!(failure.contains("authentication was rejected"));
    assert!(!failure.contains("fake-secret-for-test"));
    assert!(worker_failure(b"Invalid API key fake-secret-for-test").contains("authentication was rejected"));
    assert_eq!(
        worker_failure(b"unexpected raw text fake-secret-for-test"),
        UNKNOWN_FAILURE
    );
}

#[test]
fn a_usage_limit_reported_only_in_the_event_stream_is_named() {
    // 2026-11-22: every run failed with the unknown-failure text while Codex
    // was saying, on stdout only, that the account had hit its usage limit.
    let stream = concat!(
        "{\"type\":\"turn.started\"}\n",
        "{\"type\":\"error\",\"message\":\"You\u{2019}ve hit your usage limit. Visit https://example.invalid/usage or try again at Nov 26th.\"}\n",
        "{\"type\":\"turn.failed\",\"error\":{\"message\":\"You\u{2019}ve hit your usage limit.\"}}\n",
    );
    let (_, _, reported) = capture_codex(stream.as_bytes(), |_| {});
    assert_eq!(
        reported
            .map(|cause| cause.message("Codex", &control_agent::SignIn::from(String::new())))
            .as_deref(),
        Some("The signed-in Codex account reached a usage or rate limit.")
    );
    // Only the provider's error events count, and unknown ones stay unknown.
    let reply = "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"we hit the usage limit of the quarry\"}}\n";
    assert_eq!(capture_codex(reply.as_bytes(), |_| {}).2, None);
    assert_eq!(
        capture_codex(
            "{\"type\":\"error\",\"message\":\"something odd\"}\n".as_bytes(),
            |_| {}
        )
        .2,
        None
    );
}

#[test]
fn mounts_reject_csv_injection_and_reports_reject_symlinks() {
    assert!(mount_path(Path::new("/tmp/auth,readonly=false")).is_err());
    assert!(mount_path(Path::new("relative/auth.json")).is_err());
    let root = crate::test_support::scratch("control-credentials-test");
    fs::create_dir_all(&root).unwrap();
    let file = root.join("auth.json");
    fs::write(&file, b"harmless-canary").unwrap();
    use std::os::unix::fs::{PermissionsExt, symlink};
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(crate::logins::codex_validate(&file, control_agent::Form::Session).is_err());
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(crate::logins::codex_validate(&file, control_agent::Form::Session).is_ok());
    let link = root.join("report-link");
    symlink(&file, &link).unwrap();
    assert!(crate::logins::codex_validate(&link, control_agent::Form::Session).is_err());
    assert!(read_report(&link).is_err());
    fs::remove_dir_all(root).unwrap();
}
/// After an accepted handoff the provider keeps running only long enough to
/// end its turn and report usage; the bound is short against a turn deadline.
#[test]
fn handoff_grace_is_bounded() {
    let accepted = Instant::now();
    assert!(!handoff_grace_over(accepted, accepted));
    assert!(!handoff_grace_over(accepted, accepted + HANDOFF_GRACE / 2));
    assert!(handoff_grace_over(accepted, accepted + HANDOFF_GRACE));
    assert!(
        !handoff_grace_over(accepted + HANDOFF_GRACE, accepted),
        "a clock that runs backwards is not over"
    );
}
#[path = "tests/cancel_profile.rs"]
mod cancel_profile;

#[test]
fn a_cut_off_turn_leaves_a_host_checkpoint_the_next_turn_resumes_from() {
    use crate::attempt_control::Termination;
    use control_context::turn_mailbox::{Disposition, Handoff};
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &chat, "Build the tool", "test").unwrap();
    checkpoint_next(&mut state, |_| Ok(())).unwrap();
    let id = state.runtime.runs[0].id().as_str().to_owned();
    let generation = state.runtime.runs[0].attempts[0].workspace_id.clone().unwrap();
    // Tool activity lives on the running attempt, not the worker's copy.
    state.runtime.runs[0].attempts[0].activity = (0..10)
        .map(|i| crate::usage::Activity {
            id: format!("call-{i}"),
            kind: "command_execution".into(),
            text: format!("cargo build step {i}"),
            output: "o".repeat(500),
            status: if i == 9 { "failed" } else { "completed" }.into(),
        })
        .collect();
    let mut attempt = state.runtime.runs[0].attempts[0].clone();
    attempt.activity.clear();
    attempt.termination = Some(Termination::TimedOut);
    attempt.elapsed_ms = 1_200_000;
    attempt.recovery = Some(Box::new(crate::recovery::Candidate {
        generation: generation.clone(),
        base: None,
        project: None,
        project_base: None,
        cause: Termination::TimedOut,
        captured: true,
        error: None,
        draft: None,
    }));
    let timed_out = Err((control_agent::Status::Failed, "Timed out after 1200 s".into()));
    // A failed save leaves no note behind: it is part of the finish transaction.
    assert!(
        commit(
            &mut state,
            &id,
            Action::Task,
            attempt.clone(),
            timed_out.clone(),
            false,
            |_| Err(std::io::Error::other("disk full"))
        )
        .is_err()
    );
    assert!(state.chats[0].continuity.as_ref().unwrap().interrupted.is_none());
    commit(&mut state, &id, Action::Task, attempt, timed_out, false, |_| Ok(())).unwrap();
    let note = state.chats[0].continuity.as_ref().unwrap().interrupted.clone().unwrap();
    assert_eq!(
        (
            note.generation.as_str(),
            note.cause,
            note.captured,
            note.elapsed_seconds
        ),
        (generation.as_str(), Termination::TimedOut, true, 1200)
    );
    assert_eq!(note.calls.len(), 8);
    assert_eq!(
        (note.calls[0].text.as_str(), note.calls[7].status.as_str()),
        ("cargo build step 2", "failed")
    );
    assert_eq!(note.calls[0].output.chars().count(), 201, "outputs are bounded");
    // No head or cursor moved; the next turn's input carries the note and the exact restore call.
    assert!(state.chats[0].workspace.is_none());
    assert!(state.chats[0].continuity.as_ref().unwrap().working.is_none());
    crate::chat::send(&mut state, &chat, "Continue", "test").unwrap();
    let next = checkpoint_next(&mut state, |_| Ok(())).unwrap();
    let input = crate::turn_context::input(state.runtime.runs[next].attempts.last().unwrap())
        .unwrap()
        .unwrap();
    assert!(input.contains("Host checkpoint (written by Control"), "{input}");
    assert!(
        input.contains(&format!(
            "control_recovery {{\"generation\":\"{generation}\",\"restore\":true}}"
        )),
        "{input}"
    );
    assert!(input.contains("cargo build step 9"), "{input}");
    // A published handoff clears it.
    let next_id = state.runtime.runs[next].id().as_str().to_owned();
    let mut attempt = state.runtime.runs[next].attempts[0].clone();
    attempt.artifact = Some("checkpoint".into());
    state.runtime.runs[next].attempts[0]
        .turn_mailbox
        .as_mut()
        .unwrap()
        .stage(
            "resumed".into(),
            Handoff {
                base_revision: 0,
                payload: control_context::working_state::Payload {
                    subgoal: "Finish".into(),
                    ..Default::default()
                },
                processed: vec![],
                resynchronised: vec![],
                disposition: Disposition::Done,
                progress: None,
            },
            0,
        )
        .unwrap();
    commit(
        &mut state,
        &next_id,
        Action::Task,
        attempt,
        Ok("Resumed".into()),
        false,
        |_| Ok(()),
    )
    .unwrap();
    let continuity = state.chats[0].continuity.as_ref().unwrap();
    assert!(continuity.working.is_some() && continuity.interrupted.is_none());
}
#[test]
fn a_local_turn_stopped_at_its_step_cap_leaves_a_host_checkpoint() {
    use crate::attempt_control::Termination;
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &chat, "Download the server", "test").unwrap();
    checkpoint_next(&mut state, |_| Ok(())).unwrap();
    let id = state.runtime.runs[0].id().as_str().to_owned();
    state.runtime.runs[0].attempts[0].activity = vec![crate::usage::Activity {
        id: "local-1-0".into(),
        kind: "mcp_tool_call".into(),
        text: "control_service_exec".into(),
        output: "curl: (6) Could not resolve host: files.example".into(),
        status: "completed".into(),
    }];
    let mut attempt = state.runtime.runs[0].attempts[0].clone();
    attempt.activity.clear();
    // Set by the local loop at its cap; the worker's finish keeps it.
    attempt.termination = Some(Termination::StepLimit);
    // The latest reasoning, carried verbatim (its tail) into the checkpoint.
    attempt.interrupted_reasoning = Some(format!(
        "{}\nNext: request egress for files.example, then   retry the download.",
        "Earlier planning. ".repeat(200)
    ));
    let capped = Err((
        control_agent::Status::Failed,
        "Local agent reached its 64-step limit".into(),
    ));
    commit(&mut state, &id, Action::Task, attempt, capped, false, |_| Ok(())).unwrap();
    assert!(crate::attempt_control::cut_off(&state.runtime.runs[0]));
    assert!(
        state.runtime.runs[0].attempts[0].interrupted_reasoning.is_none(),
        "only the checkpoint keeps it"
    );
    let note = state.chats[0].continuity.as_ref().unwrap().interrupted.clone().unwrap();
    assert_eq!(note.cause, Termination::StepLimit);
    let reasoning = note.reasoning.clone().unwrap();
    assert_eq!(reasoning.chars().count(), crate::turn_context::REASONING_CHARS);
    assert!(
        reasoning.starts_with('…')
            && reasoning.ends_with("Next: request egress for files.example, then retry the download."),
        "{reasoning}"
    );
    crate::chat::send(&mut state, &chat, "Continue", "test").unwrap();
    let next = checkpoint_next(&mut state, |_| Ok(())).unwrap();
    let input = crate::turn_context::input(state.runtime.runs[next].attempts.last().unwrap())
        .unwrap()
        .unwrap();
    assert!(input.contains("your previous turn used all its model steps"), "{input}");
    assert!(input.contains("Could not resolve host: files.example"), "{input}");
    assert!(
        input.contains("Your reasoning when it stopped, verbatim: <<…") && input.contains("continue that plan"),
        "{input}"
    );
}
#[path = "tests/attempts.rs"]
pub(crate) mod attempts;

#[test]
fn an_expiring_hold_cannot_redirect_a_validated_trace() {
    let mut state = State::default();
    let a = crate::chat::create(&mut state);
    let b = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &a, "Held", "test").unwrap();
    crate::chat::send(&mut state, &b, "Ready", "test").unwrap();
    state.runtime.runs[0].hold_until = Some(100);
    let selected = crate::scheduler::next_at(&state, 99);
    assert_eq!(selected, Some(1));
    let plan = crate::turn_context::PlannedContext::prepare(&state, 1).unwrap();
    let trace = plan.persist().unwrap();
    assert!(plan.current(&state, selected));
    let later = crate::scheduler::next_at(&state, 100);
    assert_eq!(later, Some(0));
    assert!(!plan.current(&state, later));

    let profile = plan.tool_profile;
    let save = |_: &mut State| Ok(());
    let index = checkpoint_prepared(&mut state, 1, Some(trace), plan.wake, Some(profile), save);
    assert_eq!(index, selected);
    assert!(state.runtime.runs[0].attempts.is_empty());
    let attempt = &state.runtime.runs[1].attempts[0];
    assert_eq!(attempt.tool_profile, Some(profile));
    assert!(crate::turn_context::input(attempt).unwrap().unwrap().contains("Ready"));
}

/// The dispatcher stages a run's Running checkpoint under the lock and
/// launches only once it is durable. One storage refuses under the lock is
/// undone there (the run stays queued); one that fails after the release
/// never starts and the run is queued again without its unstarted attempt.
#[test]
fn a_launch_whose_running_checkpoint_is_not_durable_never_starts() {
    use crate::store::scripted::{Disk, quick, refused, stage};
    use control_journal::writer::Writer;
    let mut state = State::default();
    state.runtime.enqueue("Never starts".into(), RunKind::Task, "test");
    let store = Store::new(state);
    let admit = |s: &mut State, stage: &mut crate::store::Stage<'_>| {
        checkpoint_prepared(s, 0, None, None, None, |s| stage.save(s))
    };
    let status = |store: &Store| {
        store
            .read(|s| (s.runtime.runs[0].status.clone(), s.runtime.runs[0].attempts.len()))
            .unwrap()
    };
    let refusal = store.staged_with(admit, refused).unwrap().wait().unwrap();
    assert_eq!(refusal, None, "nothing to launch");
    assert_eq!(status(&store), (RunStatus::Queued, 0));

    let writer = Writer::new(&crate::test_support::threads(), Disk::failing(3), quick);
    let (admitted, saved) = store.staged_with(admit, stage(&writer)).unwrap().kept();
    assert_eq!(admitted, Some(0), "admitted under the lock");
    assert!(saved.is_err(), "its checkpoint is not durable");
    assert_eq!(status(&store), (RunStatus::Running, 1));
    let id = store.read(|s| s.runtime.runs[0].id().as_str().to_owned()).unwrap();
    store.write(|s| unlaunched(s, &id)).unwrap();
    assert_eq!(status(&store), (RunStatus::Queued, 0), "queued again for the next pass");

    let writer = Writer::new(&crate::test_support::threads(), Disk::default(), quick);
    let launched = store.staged_with(admit, stage(&writer)).unwrap().wait().unwrap();
    assert_eq!(launched, Some(0));
    assert_eq!(status(&store), (RunStatus::Running, 1));
}
#[test]
fn dispatch_wait_sleeps_until_next_reconcile_deadline() {
    let base = Instant::now();
    assert_eq!(dispatch_wait(None, base), Duration::ZERO);
    assert_eq!(dispatch_wait(Some(base), base), RECONCILE_INTERVAL);
    assert_eq!(
        dispatch_wait(Some(base), base + Duration::from_millis(750)),
        Duration::from_millis(1250)
    );
    assert_eq!(
        dispatch_wait(Some(base), base + RECONCILE_INTERVAL + Duration::from_millis(10)),
        Duration::ZERO
    );
}

#[test]
fn full_capacity_still_runs_all_reconcilers_in_order() {
    let store = Store::new(State::default());
    let pass = store
        .staged_with(
            |state, stage| {
                state.runtime.execution.max_parallel_runs = 1;
                state.runtime.notice.clear();
                let busy = reconcile_at_capacity(
                    state,
                    stage,
                    1,
                    [
                        |s, _| {
                            s.runtime.notice.push('1');
                            Ok(())
                        },
                        |s, _| {
                            assert_eq!(s.runtime.notice, "1");
                            Err("12")
                        },
                        |s, _| {
                            assert_eq!(s.runtime.notice, "12");
                            s.runtime.notice.push('3');
                            Ok(())
                        },
                        |s, _| {
                            assert_eq!(s.runtime.notice, "123");
                            s.runtime.notice.push('4');
                            Ok(())
                        },
                    ],
                );
                assert!(busy);
                assert_eq!(state.runtime.notice, "1234");
            },
            |_, _| panic!("The injected reconcilers do not save"),
        )
        .unwrap();
    pass.wait().unwrap();
}

#[test]
fn hook_routing_rechecks_capacity_and_cooldown_without_replaying_the_hook() {
    let mut state = State::default();
    state.runtime.execution.max_parallel_runs = 2;
    state.runtime.accounts = crate::accounts::Store::parse(
        br#"{"accounts":[{"backend":"codex","name":"second","kind":"subscription","cap":1}]}"#,
    )
    .unwrap();
    for objective in ["occupy", "redirect"] {
        let chat = crate::chat::create(&mut state);
        crate::chat::send(&mut state, &chat, objective, "test").unwrap();
    }
    let router = serde_json::json!({"name":"router","runtime":"sh","code":"echo '{}'"});
    let _ = crate::hooks::lambda_set(&mut state, &router).unwrap();
    let _ = crate::hooks::defaults_set(&mut state, &serde_json::json!({"pre_turn":"router"})).unwrap();
    let requested = state.runtime.runs[1].target.clone();
    let target = crate::providers::Target {
        backend: crate::backend::Backend::Codex,
        account: crate::accounts::AccountName::try_from("second").unwrap(),
        model: Some("routed".into()),
    };
    state.runtime.runs[0].target = target.clone();
    state.runtime.runs[0].status = RunStatus::Running;
    assert_eq!(checkpoint_next(&mut state, |_| Ok(())), Some(1));
    let id = state.runtime.runs[1].id().as_str().to_owned();
    let mut attempt = state.runtime.runs[1].attempts[0].clone();
    assert!(crate::hooks::plan_pre_turn(&state, &id, &attempt, 1).is_some());
    attempt.pre_turn_note = Some("carry once".into());
    let route = || Requeue::Route(target.clone());
    let refused = requeue_pre_turn(&mut state, &id, &attempt, route(), |_| {
        Err(std::io::Error::other("full"))
    });
    assert_eq!(refused, Requeued::Refused);
    assert_eq!(state.runtime.runs[1].target, requested);
    assert_eq!(state.runtime.runs[1].status, RunStatus::Running);
    let saved = requeue_pre_turn(&mut state, &id, &attempt, route(), |_| Ok(()));
    assert_eq!(saved, Requeued::Saved);
    let run = &state.runtime.runs[1];
    assert_eq!(run.reroute.as_ref().unwrap().requested, requested);
    assert_eq!(run.target, target);
    assert!(run.attempts.is_empty());
    assert_eq!(crate::scheduler::next_in(&state), None);
    state.runtime.runs[0].status = RunStatus::Completed;
    let now = crate::providers::accounts::now();
    state.runtime.account_status = state.runtime.account_status.ended(
        target.backend,
        &target.account,
        now,
        crate::accounts::Ended::Limited(None),
        now,
    );
    assert_eq!(crate::scheduler::next_in(&state), None);
    state.runtime.account_status = Default::default();
    assert_eq!(checkpoint_next(&mut state, |_| Ok(())), Some(1));
    let live = &state.runtime.runs[1].attempts[0];
    assert_eq!(live.account, target.account);
    assert_eq!(live.model, "routed");
    assert_eq!(live.pre_turn_note.as_deref(), Some("carry once"));
    assert!(crate::hooks::plan_pre_turn(&state, &id, live, 1).is_none());
    state.runtime.runs[1].status = RunStatus::Failed;
    state.runtime.retry(&id);
    assert_eq!(state.runtime.runs[1].target, requested);
    assert!(state.runtime.runs[1].reroute.is_none());
    assert_eq!(checkpoint_next(&mut state, |_| Ok(())), Some(1));
    let retry = &state.runtime.runs[1].attempts[1];
    assert!(crate::hooks::plan_pre_turn(&state, &id, retry, 2).is_some());
}

#[test]
fn a_visible_discord_receipt_cannot_consume_the_inbox_after_writer_failure() {
    use crate::store::scripted::{Disk, quick, stage};
    let store = Store::new(State::default());
    let writer =
        control_journal::writer::Writer::new(&crate::test_support::threads(), Disk::failing(usize::MAX), quick);
    let pending = store
        .staged_with(
            |state, stage| {
                state.discord_seen.push("fixture".into());
                stage.save(state).unwrap();
            },
            stage(&writer),
        )
        .unwrap();
    assert!(pending.wait().is_err());
    assert_eq!(*store.guard().unwrap().discord_seen, ["fixture"]);
    assert!(durable_discord_receipts(&store).unwrap().is_none());
}
