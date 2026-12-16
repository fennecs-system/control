#[test]
fn command_deadline_respects_owner_without_limiting_persistent_service_lifetime() {
    assert_eq!(super::effective_deadline(300, 600, Some(600)).unwrap(), 600);
    assert_eq!(super::effective_deadline(300, 600, None).unwrap(), 900);
    assert!(super::effective_deadline(600, 600, Some(600)).is_err());
}
use super::*;
use crate::runtime::RunStatus;
use crate::test_support::threads;
use crate::tool_registry::{AttemptCall, AttemptTools, LocalHost};
// The tools as the dispatcher runs them: the reply, then the supervisor a
// start returns, on threads.
fn call(shared: &Store, run: &str, generation: &str, nonce: &str, name: &str, args: &Value) -> io::Result<Value> {
    let answer = Tools.call(
        &AttemptCall {
            spawner: &threads(),
            attempt: AttemptRef { run, generation, nonce },
            host: &LocalHost(shared),
            now: crate::design::UnixSeconds::now(),
        },
        name,
        args,
    );
    threads().run_all(answer.starts);
    answer.result
}
fn start(shared: &Store, run: &str, generation: &str, nonce: &str, input: Input) -> io::Result<Value> {
    super::start(shared, run, generation, nonce, input).map(|(summary, supervisor)| {
        threads().run_all(supervisor);
        summary
    })
}
#[test]
fn output_is_bounded_utf8_and_strips_terminal_controls() {
    let output = bounded_output(&format!("\x1b{}\0", "é".repeat(20000)));
    assert!(output.len() <= OUTPUT_BYTES + 30);
    assert!(output.starts_with("[earlier output omitted]"));
    assert!(!output.contains(['\x1b', '\0']));
}
#[test]
fn unknown_command_options_cannot_set_mounts_or_images() {
    assert!(serde_json::from_value::<Input>(json!({"command":"true","image":"ubuntu"})).is_err());
    assert!(serde_json::from_value::<Input>(json!({"command":"true","mount":"/"})).is_err());
}
fn fixture() -> (State, String, String) {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &chat, "fixture", "test").unwrap();
    let run = &mut state.runtime.runs[0];
    run.status = RunStatus::Running;
    let generation = format!("{}-attempt-1", run.id());
    run.attempts.push(Attempt {
        workspace_id: Some(generation.clone()),
        ..Default::default()
    });
    let id = run.id().as_str().to_owned();
    (state, id, generation)
}
#[test]
fn status_cannot_cross_attempt_or_job_boundaries() {
    let (state, run, generation) = fixture();
    let state = crate::store::Store::new(state);
    assert!(
        call(
            &state,
            &run,
            "stale",
            "nonce",
            "control_workspace_status",
            &json!({"job_id":"anything"})
        )
        .unwrap_err()
        .to_string()
        .contains("inactive attempt")
    );
    assert!(
        call(
            &state,
            &run,
            &generation,
            "nonce",
            "control_workspace_status",
            &json!({"job_id":"anything"})
        )
        .unwrap_err()
        .to_string()
        .contains("Unknown job")
    );
    state.guard().unwrap().runtime.runs[0].status = RunStatus::Cancelled;
    assert!(
        call(
            &state,
            &run,
            &generation,
            "nonce",
            "control_workspace_status",
            &json!({"job_id":"anything"})
        )
        .unwrap_err()
        .to_string()
        .contains("not active")
    );
}
#[test]
fn checkpoint_barrier_fails_closed_for_unconfirmed_writer() {
    let (mut state, run, generation) = fixture();
    state.runtime.runs[0].attempts[0].command_jobs.push(Job {
        id: "fixture".into(),
        generation: generation.clone(),
        image: "fixture".into(),
        node: "fixture".into(),
        command: "sleep".into(),
        read_only: false,
        read_only_mounts: Vec::new(),
        build_environment: false,
        review_source: false,
        profile: crate::worker_profile::Profile::Lite,
        deadline_unix: now() + 100,
        container_id: None,
        status: super::JobStatus::Preparing,
        output: String::new(),
        exit_code: None,
    });
    let state = crate::store::Store::new(state);
    assert!(
        quiesce_until(&state, &run, &generation, Instant::now())
            .unwrap_err()
            .to_string()
            .contains("checkpoint remains unchanged")
    );
    assert_eq!(
        state.guard().unwrap().runtime.runs[0].attempts[0].command_jobs[0].status,
        super::JobStatus::Stopping
    );
}
#[test]
fn immutable_job_identity_and_isolation_are_checked_before_adoption() {
    let job = Job {
        id: "fixture".into(),
        generation: "generation".into(),
        image: "pinned-image".into(),
        node: "node".into(),
        command: "true".into(),
        read_only: true,
        read_only_mounts: Vec::new(),
        build_environment: false,
        review_source: false,
        profile: crate::worker_profile::Profile::Lite,
        deadline_unix: 0,
        container_id: Some("b".repeat(64)),
        status: super::JobStatus::Running,
        output: String::new(),
        exit_code: None,
    };
    let inspection = Inspection {
        id: "b".repeat(64),
        name: format!("/{}", job.name()),
        node: job.node.clone(),
        attempt: job.name(),
        image: job.image.clone(),
        source: "/fixture".into(),
        writable: false,
        network: "none".into(),
        readonly_root: true,
        running: true,
        exit_code: 0,
    };
    let expected = std::path::Path::new("/fixture");
    let mut retained = job.clone();
    retained.output = "diagnostic".repeat(2000);
    let identity = retained.identity();
    assert!(identity.command.is_empty() && identity.output.is_empty());
    assert_eq!(identity.command.capacity() + identity.output.capacity(), 0);
    assert!(verify_identity(&identity, &inspection, expected).is_ok());
    let mut changed = inspection.clone();
    changed.id = "a".repeat(64);
    assert!(verify_identity(&identity, &changed, expected).is_err());
    assert!(verify_identity(&job, &changed, expected).is_err());
    let mut changed = inspection.clone();
    changed.source = "/host".into();
    assert!(verify_identity(&job, &changed, expected).is_err());
    let mut changed = inspection.clone();
    changed.image = "other-image".into();
    assert!(verify_identity(&job, &changed, expected).is_err());
    let mut changed = inspection.clone();
    changed.writable = true;
    assert!(verify_identity(&job, &changed, expected).is_err());
    let mut changed = inspection.clone();
    changed.network = "bridge".into();
    assert!(verify_identity(&job, &changed, expected).is_err());
    let mut changed = inspection.clone();
    changed.readonly_root = false;
    assert!(verify_identity(&job, &changed, expected).is_err());
    assert!(serde_json::to_value(&job).unwrap().get("profile").is_none());
    let mut full = job.clone();
    full.profile = crate::worker_profile::Profile::Full;
    assert!(verify_identity(&full, &changed, expected).is_ok());
    assert!(verify_identity(&full, &inspection, expected).is_err());
    let restored: Job = serde_json::from_value(serde_json::to_value(&full).unwrap()).unwrap();
    assert_eq!(restored.identity().profile, crate::worker_profile::Profile::Full);
    assert!(verify_identity(&restored, &changed, expected).is_ok());
}
#[test]
#[ignore = "requires isolated CONTROL_STATE_DIR/CONTROL_CONFIG_DIR under /private/tmp/control-command-qa and CONTROL_QA_IMAGE; no credentials/model calls"]
fn live_commands_stream_past_short_deadline_cancel_and_reconcile_exact_restart_identity() {
    let state_dir = crate::config::state_directory().unwrap();
    assert!(state_dir.parent().is_some_and(|p| {
        p.parent() == Some(std::path::Path::new("/private/tmp"))
            && p.file_name()
                .is_some_and(|s| s.to_string_lossy().starts_with("control-command-qa."))
    }));
    crate::storage::initialize().unwrap();
    let image = std::env::var("CONTROL_QA_IMAGE").unwrap();
    assert!(crate::runtime::pinned_image(&image));
    let (mut state, run, generation) = fixture();
    let workspace = crate::runtime::workspace(&generation).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(workspace.parent().unwrap().join("baseline")).unwrap();
    let attempt = &mut state.runtime.runs[0].attempts[0];
    attempt.image = Some(image);
    attempt.node_id = Some(crate::config::node_id().unwrap());
    // Commands are bounded by the attempt's own deadline since e2eead3; start the attempt now.
    attempt.started_unix = now();
    let state = crate::store::Store::new(state);
    struct Cleanup(Store);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let jobs = self
                .0
                .read(|state| {
                    state.runtime.runs[0]
                        .attempts
                        .iter()
                        .flat_map(|a| a.command_jobs.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            for job in jobs {
                let _ = stop(crate::engine::isolation(), &job);
            }
        }
    }
    let _cleanup = Cleanup(state.clone());
    let command = "set -eu; test ! -e /home/agent/.codex/auth.json; test ! -e /home/agent/.claude/.credentials.json; test ! -S /var/run/docker.sock; test ! -S /nix/var/nix/daemon-socket/socket; test -z \"${OPENAI_API_KEY-}${ANTHROPIC_API_KEY-}\"; if touch /nix/store/forbidden-write 2>/dev/null; then exit 42; fi; if timeout 1 bash -c 'exec 3<>/dev/tcp/1.1.1.1/443' 2>/dev/null; then exit 43; fi; printf 'early-output\n'; sleep 27; printf late-output; printf verified > result";
    let input = Input {
        command: command.into(),
        timeout_seconds: 60,
        environment: "worker".into(),
    };
    let initial = start(&state, &run, &generation, "long-fixture", input).unwrap();
    let id = initial["job_id"].as_str().unwrap();
    let until = Instant::now() + Duration::from_secs(45);
    let mut saw_live = false;
    loop {
        let value = call(
            &state,
            &run,
            &generation,
            "status",
            "control_workspace_status",
            &json!({"job_id":id}),
        )
        .unwrap();
        if value["status"] == "running" && value["output"].as_str().unwrap().contains("early-output") {
            saw_live = true;
            let saw_activity = state.guard().unwrap().runtime.runs[0].attempts[0]
                .activity
                .iter()
                .any(|a| a.output.contains("early-output"));
            assert!(saw_activity);
        }
        if value["status"] == "completed" {
            assert_eq!(value["exit_code"], 0);
            assert!(value["output"].as_str().unwrap().contains("late-output"));
            break;
        }
        assert!(Instant::now() < until, "command did not finish: {value}");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(saw_live);
    assert_eq!(fs::read(workspace.join("result")).unwrap(), b"verified");
    let command = "printf cancelling; sleep 100; printf bad > after-cancel";
    let handle = start(
        &state,
        &run,
        &generation,
        "cancel-fixture",
        Input {
            command: command.into(),
            timeout_seconds: 180,
            environment: "worker".into(),
        },
    )
    .unwrap();
    assert!(
        start(
            &state,
            &run,
            &generation,
            "other-writer",
            Input {
                command: "true".into(),
                timeout_seconds: 10,
                environment: "worker".into()
            }
        )
        .is_err()
    );
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let value = call(
            &state,
            &run,
            &generation,
            "status",
            "control_workspace_status",
            &json!({"job_id":handle["job_id"]}),
        )
        .unwrap();
        if value["status"] == "running" {
            break;
        }
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(50));
    }
    call(
        &state,
        &run,
        &generation,
        "cancel",
        "control_workspace_cancel",
        &json!({"job_id":handle["job_id"]}),
    )
    .unwrap();
    quiesce(&state, &run, &generation).unwrap();
    assert!(!workspace.join("after-cancel").exists());
    let handle = start(
        &state,
        &run,
        &generation,
        "deadline-fixture",
        Input {
            command: "printf 'deadline-output\n'; sleep 100".into(),
            timeout_seconds: 1,
            environment: "worker".into(),
        },
    )
    .unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let value = call(
            &state,
            &run,
            &generation,
            "status",
            "control_workspace_status",
            &json!({"job_id":handle["job_id"]}),
        )
        .unwrap();
        if value["status"] == "timed_out" {
            break;
        }
        assert!(Instant::now() < until, "deadline was not enforced: {value}");
        std::thread::sleep(Duration::from_millis(50));
    }
    {
        let mut locked = state.guard().unwrap();
        let attempt = &mut locked.runtime.runs[0].attempts[0];
        attempt.review_only = true;
        attempt.backend = crate::backend::Backend::Claude;
    }
    let handle=start(&state,&run,&generation,"readonly-fixture",Input{command:"set -eu; if touch /workspace/forbidden-judge-write 2>/dev/null; then exit 42; fi; test \"$CARGO_TARGET_DIR\" = /build-target; printf scratch > /build-target/allowed-judge-write; printf 'readonly-verified\n'".into(),timeout_seconds:10,environment:"worker".into()}).unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let value = call(
            &state,
            &run,
            &generation,
            "status",
            "control_workspace_status",
            &json!({"job_id":handle["job_id"]}),
        )
        .unwrap();
        if value["status"] == "completed" {
            assert_eq!(value["exit_code"], 0);
            assert!(value["output"].as_str().unwrap().contains("readonly-verified"));
            break;
        }
        assert!(Instant::now() < until, "read-only verification failed: {value}");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!workspace.join("forbidden-judge-write").exists());
    state.guard().unwrap().runtime.runs[0].attempts[0].review_only = false;
    let handle = start(
        &state,
        &run,
        &generation,
        "restart-fixture",
        Input {
            command: "printf restart-output; sleep 100".into(),
            timeout_seconds: 180,
            environment: "worker".into(),
        },
    )
    .unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    let job = loop {
        let locked = state.guard().unwrap();
        let job = locked.runtime.runs[0].attempts[0]
            .command_jobs
            .iter()
            .find(|j| j.id == handle["job_id"])
            .unwrap()
            .clone();
        if job.container_id.is_some() {
            break job;
        }
        assert!(Instant::now() < until);
        drop(locked);
        std::thread::sleep(Duration::from_millis(50));
    };
    let mut replacement = job.clone();
    replacement.container_id = Some("a".repeat(64));
    assert!(
        stop(crate::engine::isolation(), &replacement)
            .unwrap_err()
            .to_string()
            .contains("identity changed")
    );
    assert!(inspect(crate::engine::isolation(), &job).unwrap().running);
    // Reconstruct owner records exactly as a restarted process would. Inactive attempts
    // retain their independent captured image and immutable container ID.
    let recovered: State = serde_json::from_slice(&serde_json::to_vec(&*state.guard().unwrap()).unwrap()).unwrap();
    let mut recovered = recovered;
    recovered.runtime.runs[0].status = RunStatus::Interrupted;
    crate::lifecycle::reconcile(
        crate::engine::isolation(),
        || Ok(crate::lifecycle::owners(&recovered.runtime.runs)),
        &recovered.services,
    )
    .unwrap();
    assert!(inspect(crate::engine::isolation(), &job).is_err());
    // Let the original supervisor observe loss and release its final state fence.
    quiesce(&state, &run, &generation).unwrap();
    let handle = start(
        &state,
        &run,
        &generation,
        "stale-fixture",
        Input {
            command: "printf 'stale-start\n'; sleep 100; touch after-stale".into(),
            timeout_seconds: 180,
            environment: "worker".into(),
        },
    )
    .unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let value = call(
            &state,
            &run,
            &generation,
            "status",
            "control_workspace_status",
            &json!({"job_id":handle["job_id"]}),
        )
        .unwrap();
        if value["status"] == "running" {
            break;
        }
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(50));
    }
    state.guard().unwrap().runtime.runs[0].attempts.push(Attempt {
        workspace_id: Some(format!("{generation}-retry")),
        ..Default::default()
    });
    assert!(
        call(
            &state,
            &run,
            &generation,
            "stale-status",
            "control_workspace_status",
            &json!({"job_id":handle["job_id"]})
        )
        .is_err()
    );
    quiesce(&state, &run, &generation).unwrap();
    let locked = state.guard().unwrap();
    assert!(locked.runtime.runs[0].attempts[1].activity.is_empty());
    assert_eq!(
        locked.runtime.runs[0].attempts[0].command_jobs.last().unwrap().status,
        super::JobStatus::Cancelled
    );
    drop(locked);
    assert!(!workspace.join("after-stale").exists());
}

#[test]
fn command_create_vectors_are_pinned() {
    use crate::engine::golden::{fill, pin_equivalent};
    let mut job = Job {
        id: "fixture".into(),
        generation: "generation".into(),
        image: "sha256:img".into(),
        node: "node-1".into(),
        command: "cargo build".into(),
        read_only: true,
        read_only_mounts: Vec::new(),
        build_environment: false,
        review_source: false,
        profile: crate::worker_profile::Profile::Lite,
        deadline_unix: 0,
        container_id: None,
        status: super::JobStatus::Running,
        output: String::new(),
        exit_code: None,
    };
    let name = job.name();
    let values = [("name", name.as_str())];
    pin_equivalent(
        &control_isolation::Docker::create_arguments(&container(
            &job,
            "/golden/workspace",
            control_isolation::User { uid: 501, gid: 20 },
            Some("/golden/scratch"),
        ))
        .unwrap(),
        &fill(READ_ONLY, &values),
    );
    job.read_only = false;
    job.build_environment = true;
    job.profile = crate::worker_profile::Profile::Full;
    pin_equivalent(
        &control_isolation::Docker::create_arguments(&container(
            &job,
            "/golden/workspace",
            control_isolation::User { uid: 501, gid: 20 },
            None,
        ))
        .unwrap(),
        &fill(WRITABLE_BUILD, &values),
    );
}
const READ_ONLY: &[&str] = &[
    "create",
    "--pull=never",
    "--name",
    "control-generation-job-fixture",
    "--label",
    "dev.control.node=node-1",
    "--label",
    "dev.control.attempt=control-generation-job-fixture",
    "--label",
    "dev.control.purpose=command",
    "--user",
    "501:20",
    "--cap-drop=ALL",
    "--security-opt=no-new-privileges",
    "--pids-limit=256",
    "--memory=2g",
    "--cpus=2",
    "--network=none",
    "--log-driver=local",
    "--log-opt",
    "max-size=1m",
    "--log-opt",
    "max-file=2",
    "--tmpfs",
    "/tmp:rw,exec,nosuid,nodev,size=1g",
    "--tmpfs",
    "/home/agent:rw,nosuid,nodev,uid=501,gid=20,size=128m",
    "--env",
    "HOME=/home/agent",
    "--env",
    "TMPDIR=/tmp",
    "--env",
    "XDG_CACHE_HOME=/tmp/cache",
    "--env",
    "XDG_STATE_HOME=/tmp/state",
    "--env",
    "XDG_DATA_HOME=/tmp/data",
    "--env",
    "CARGO_BUILD_JOBS=2",
    "--env",
    "CARGO_TARGET_DIR=/build-target",
    "--mount",
    "type=bind,src=/golden/workspace,dst=/workspace,readonly",
    "--workdir",
    "/workspace",
    "--read-only",
    "--mount",
    "type=bind,src=/golden/scratch,dst=/build-target",
    "sha256:img",
    "bash",
    "-c",
    "exec 2>&1; eval -- \"$1\"",
    "control-command",
    "cargo build",
];
const WRITABLE_BUILD: &[&str] = &[
    "create",
    "--pull=never",
    "--name",
    "control-generation-job-fixture",
    "--label",
    "dev.control.node=node-1",
    "--label",
    "dev.control.attempt=control-generation-job-fixture",
    "--label",
    "dev.control.purpose=command",
    "--user",
    "501:20",
    "--cap-drop=ALL",
    "--security-opt=no-new-privileges",
    "--pids-limit=512",
    "--memory=4g",
    "--cpus=2",
    "--network=none",
    "--log-driver=local",
    "--log-opt",
    "max-size=1m",
    "--log-opt",
    "max-file=2",
    "--tmpfs",
    "/tmp:rw,exec,nosuid,nodev,size=1g",
    "--tmpfs",
    "/home/agent:rw,nosuid,nodev,uid=501,gid=20,size=128m",
    "--env",
    "HOME=/home/agent",
    "--env",
    "TMPDIR=/tmp",
    "--env",
    "XDG_CACHE_HOME=/tmp/cache",
    "--env",
    "XDG_STATE_HOME=/tmp/state",
    "--env",
    "XDG_DATA_HOME=/tmp/data",
    "--env",
    "CARGO_BUILD_JOBS=2",
    "--env",
    "CONTROL_WORKSPACE_WRITABLE=1",
    "--mount",
    "type=bind,src=/golden/workspace,dst=/workspace",
    "--workdir",
    "/workspace",
    "sha256:img",
    "bash",
    "-c",
    "exec 2>&1; eval -- \"$1\"",
    "control-command",
    "cargo build",
];

/// A job's container starts only once its intent is durable, and a cancel
/// reaches the supervisor only once the stop request is: neither happens
/// when storage refuses the save under the lock (nothing changes) or fails
/// after the release (the change stays, saved on recovery).
#[test]
fn a_job_starts_and_cancels_only_once_durable() {
    use crate::store::scripted::{Disk, quick, refused, stage};
    use control_journal::writer::Writer;
    let (mut state, run, generation) = fixture();
    let attempt = state.runtime.runs[0].attempts.last_mut().unwrap();
    attempt.image = Some(format!("sha256:{}", "a".repeat(64)));
    attempt.node_id = Some("node".into());
    attempt.started_unix = now();
    let shared = crate::store::Store::new(state);
    let input = || Input {
        command: "true".into(),
        timeout_seconds: 60,
        environment: "worker".into(),
    };
    let request = |nonce| Request {
        run: &run,
        generation: &generation,
        nonce,
    };
    let lite = |_: &str| Ok(crate::worker_profile::Profile::Lite);
    let jobs = || {
        shared
            .read(|state| {
                state.runtime.runs[0].attempts[0]
                    .command_jobs
                    .iter()
                    .map(|j| j.status.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap()
    };
    // An error returns no supervisor, so no container starts.
    let refusal = start_with(&shared, request("refused"), input(), lite, refused);
    assert!(refusal.err().unwrap().to_string().contains("disk full"));
    assert!(jobs().is_empty(), "a refused job leaves nothing");

    let writer = Writer::new(&crate::test_support::threads(), Disk::failing(3), quick);
    let kept = start_with(&shared, request("kept"), input(), lite, stage(&writer));
    let error = kept.err().unwrap().to_string();
    assert!(error.contains("not saved yet"), "{error}");
    assert_eq!(jobs(), [JobStatus::Preparing], "others may have seen it, so it stays");

    let job = shared
        .read(|state| state.runtime.runs[0].attempts[0].command_jobs[0].id.clone())
        .unwrap();
    let refusal = status_with(&shared, &run, &generation, true, &job, refused);
    assert!(refusal.unwrap_err().to_string().contains("disk full"));
    assert_eq!(
        jobs(),
        [JobStatus::Preparing],
        "a refused cancel asks nothing of the supervisor"
    );
    let writer = Writer::new(&crate::test_support::threads(), Disk::failing(3), quick);
    let cancelled = status_with(&shared, &run, &generation, true, &job, stage(&writer));
    assert!(cancelled.unwrap_err().to_string().contains("not saved yet"));
    assert_eq!(jobs(), [JobStatus::Stopping], "kept, saved once storage recovers");
}

/// A start answers with the requested job and returns its supervisor; a
/// spawner that cannot start it records the job Failed, and a repeated
/// request returns the same job with nothing more to start.
#[test]
fn a_start_returns_its_supervisor_and_a_refused_one_fails_the_job() {
    use control_effect::spawn::{Inline, Kind, Spawner};
    let (mut state, run, generation) = fixture();
    let attempt = state.runtime.runs[0].attempts.last_mut().unwrap();
    attempt.image = Some(format!("sha256:{}", "a".repeat(64)));
    attempt.node_id = Some("node".into());
    attempt.started_unix = now();
    let shared = crate::store::Store::new(state);
    let request = Request {
        run: &run,
        generation: &generation,
        nonce: "requested",
    };
    let input = || Input {
        command: "true".into(),
        timeout_seconds: 60,
        environment: "worker".into(),
    };
    let lite = |_: &str| Ok(crate::worker_profile::Profile::Lite);
    let job = |shared: &Store| {
        shared
            .read(|state| state.runtime.runs[0].attempts[0].command_jobs[0].clone())
            .unwrap()
    };
    let (summary, supervisor) = start_with(&shared, request, input(), lite, crate::store::scripted::durable).unwrap();
    assert_eq!(summary["status"], "preparing", "{summary}");
    let supervisor = supervisor.expect("a new job returns its supervisor");
    assert_eq!(
        (supervisor.kind(), supervisor.name()),
        (Kind::Job, Some("workspace-command"))
    );
    let inline = std::sync::Arc::new(Inline::refusing());
    assert!(Spawner::new(inline.clone()).run(supervisor).is_err());
    assert_eq!(inline.started(), [(Kind::Job, Some("workspace-command".into()))]);
    let failed = job(&shared);
    assert_eq!(failed.status, JobStatus::Failed);
    assert_eq!(
        failed.output,
        "Could not start command supervisor; no command was launched."
    );

    let (again, nothing) = start_with(&shared, request, input(), lite, crate::store::scripted::durable).unwrap();
    assert_eq!(again["job_id"], summary["job_id"]);
    assert!(nothing.is_none(), "the same request starts nothing more");
}
