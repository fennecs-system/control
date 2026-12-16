use super::*;
use crate::runtime::RunStatus;
use crate::test_support::threads;

// A start as the dispatcher runs it: the reply, then its proxy on threads.
fn start(shared: &Store, run_id: &str, input: Input) -> io::Result<Value> {
    super::start(shared, run_id, input).map(|(reply, proxy)| {
        threads().run_all(proxy);
        reply
    })
}
#[test]
fn launch_fences_never_leave_a_running_record_or_link_for_later_saves() {
    for (active, stopping, save_ok, launched) in [
        (true, false, true, true),
        (false, false, true, true),
        (true, true, true, true),
        (true, false, false, true),
        (true, false, true, false),
    ] {
        let mut state = State::default();
        let chat = crate::chat::create(&mut state);
        crate::chat::send(&mut state, &chat, "Preview", "test").unwrap();
        let run = &mut state.runtime.runs[0];
        run.status = if active {
            RunStatus::Running
        } else {
            RunStatus::Cancelling
        };
        let attempt = Attempt {
            workspace_id: Some("generation".into()),
            ..Default::default()
        };
        run.attempts.push(attempt.clone());
        let run_id = run.id().as_str().to_owned();
        let preview = Preview {
            id: "preview".into(),
            chat: chat.clone(),
            attempt,
            port: 8080,
            command_hash: "hash".into(),
            container_id: Some("a".repeat(64)),
            url: Some("http://preview.localhost:1234/".into()),
            status: PreviewStatus::Preparing,
            stopped: Arc::default(),
        };
        state.previews.push(preview.clone());
        let result = checkpoint_launch(&mut state, &run_id, &preview, launched, stopping, |_| {
            if save_ok { Ok(()) } else { Err(fail("disk full")) }
        });
        let running = active && !stopping && save_ok && launched;
        assert_eq!(result.is_ok(), running);
        assert_eq!(state.previews[0].status == PreviewStatus::Running, running);
        assert_eq!(links(&state.previews, &chat).contains("Open preview"), running);
        assert_eq!(preview.stopped.load(Ordering::Relaxed), !running);
        // An unrelated later save cannot revive a fenced service.
        let saved: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
        assert_eq!(saved.previews[0].status == PreviewStatus::Running, running);
        assert_eq!(saved.previews[0].container_id, preview.container_id);
    }
}
#[test]
fn preview_origin_gate_rejects_control_hosts_cookies_and_ambiguous_headers() {
    let url = "http://fixture.localhost:43210/";
    assert!(allowed_header(
        b"GET / HTTP/1.1\r\nHost: fixture.localhost:43210\r\nCookie: app_session=fixture\r\n\r\n",
        url
    ));
    for header in [
        "GET / HTTP/1.1\r\nHost: localhost:43210\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: fixture.localhost:43210\r\nCookie: control_operator=synthetic\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: fixture.localhost:43210\r\nHost: localhost\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: fixture.localhost:43210\r\n Cookie: synthetic\r\n\r\n",
    ] {
        assert!(!allowed_header(header.as_bytes(), url));
    }
}
#[test]
fn previews_require_an_active_captured_project_and_reject_forged_mounts() {
    assert!(serde_json::from_value::<Input>(json!({"command":"true","port":8080,"mount":"/"})).is_err());
    let state = crate::store::Store::new(State::default());
    assert!(
        start(
            &state,
            "unknown",
            Input {
                command: "true".into(),
                port: 8080
            }
        )
        .is_err()
    );
    let mut locked = state.guard().unwrap();
    let chat = crate::chat::create(&mut locked);
    crate::chat::send(&mut locked, &chat, "test", "fixture").unwrap();
    let run = &mut locked.runtime.runs[0];
    run.status = RunStatus::Running;
    run.attempts.push(Attempt::default());
    let id = run.id().as_str().to_owned();
    drop(locked);
    assert!(
        start(
            &state,
            &id,
            Input {
                command: "true".into(),
                port: 8080
            }
        )
        .unwrap_err()
        .to_string()
        .contains("trust a project")
    );
    assert!(state.guard().unwrap().previews.is_empty());
}
#[test]
#[ignore = "requires isolated CONTROL_STATE_DIR/CONTROL_CONFIG_DIR under /private/tmp/control-preview-qa and CONTROL_QA_IMAGE; no credentials or model calls"]
fn live_preview_is_local_readonly_credential_free_and_survives_run_completion() {
    use std::{
        fs,
        time::{Duration, Instant},
    };
    let state_dir = crate::config::state_directory().unwrap();
    assert!(
        state_dir
            .parent()
            .is_some_and(|p| p.parent() == Some(Path::new("/private/tmp"))
                && p.file_name()
                    .is_some_and(|s| s.to_string_lossy().starts_with("control-preview-qa."))),
        "Use a fresh isolated QA state directory"
    );
    crate::storage::initialize().unwrap();
    let image = std::env::var("CONTROL_QA_IMAGE").expect("Pinned local image digest");
    assert!(image.starts_with("sha256:"));
    let generation = crate::test_support::unique("preview-qa");
    let workspace = crate::runtime::workspace(&generation).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    fs::write(workspace.join("server.rs"),r#"use std::{io::{Read,Write},net::TcpListener};fn main(){for stream in TcpListener::bind("0.0.0.0:8080").unwrap().incoming(){let mut stream=stream.unwrap();let mut buf=[0;4096];let _=stream.read(&mut buf);stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 18\r\nConnection: close\r\n\r\ncontrol-preview-ok").unwrap();}}"#).unwrap();
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &chat, "preview fixture", "qa").unwrap();
    let run = &mut state.runtime.runs[0];
    run.status = RunStatus::Running;
    run.attempts.push(Attempt {
        image: Some(image),
        node_id: Some(crate::config::node_id().unwrap()),
        workspace_id: Some(generation),
        project: Some("fixture-approved".into()),
        ..Default::default()
    });
    let run_id = run.id().as_str().to_owned();
    let state = crate::store::Store::new(state);
    struct Cleanup(Store);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            for preview in self.0.guard().unwrap().previews.clone() {
                let _ = stop_resource(crate::engine::isolation(), &preview);
            }
        }
    }
    let _cleanup = Cleanup(state.clone());
    let command = "set -eu; test ! -e /home/agent/.codex/auth.json; test ! -e /home/agent/.claude/.credentials.json; test ! -S /var/run/docker.sock; test ! -S /nix/var/nix/daemon-socket/socket; for path in /workspace/forbidden-write /bin/forbidden-write /nix/store/forbidden-write; do if touch \"$path\" 2>/dev/null; then exit 42; fi; done; if timeout 1 bash -c 'exec 3<>/dev/tcp/1.1.1.1/443' 2>/dev/null; then exit 43; fi; rustc --edition=2024 /workspace/server.rs -o /tmp/server; exec /tmp/server";
    let result = start(
        &state,
        &run_id,
        Input {
            command: command.into(),
            port: 8080,
        },
    )
    .unwrap();
    let url = reqwest::Url::parse(result["url"].as_str().unwrap()).unwrap();
    assert!(url.host_str().unwrap().ends_with(".localhost"));
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .resolve(url.host_str().unwrap(), ([127, 0, 0, 1], url.port().unwrap()).into())
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    let begin = Instant::now();
    loop {
        if client
            .get(url.clone())
            .send()
            .and_then(|r| r.text())
            .is_ok_and(|text| text == "control-preview-ok")
        {
            break;
        }
        if begin.elapsed() >= Duration::from_secs(20) {
            let name = result["id"].as_str().unwrap();
            let logs = crate::engine::query(&["logs", "--tail", "40", name]).unwrap_or_default();
            let guest = crate::engine::query(&[
                "exec",
                name,
                "bash",
                "-c",
                "printf 'GET / HTTP/1.1\\r\\nHost: fixture\\r\\nConnection: close\\r\\n\\r\\n' | /tmp/control-port-forward 8080",
            ]);
            let response = client.get(url.clone()).send().map(|r| (r.status(), r.text()));
            panic!("Synthetic preview never became ready: logs={logs}; guest={guest:?}; response={response:?}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(!workspace.join("forbidden-write").exists());
    {
        // A proxy must serve independently of a busy application state lock.
        let _locked = state.guard().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(
            client.get(url.clone()).send().unwrap().text().unwrap(),
            "control-preview-ok"
        );
    }
    assert_eq!(
        client
            .get(url.clone())
            .header("Cookie", "control_operator=synthetic")
            .send()
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        client
            .get(format!("http://127.0.0.1:{}/", url.port().unwrap()))
            .send()
            .unwrap()
            .status(),
        403
    );
    {
        let mut locked = state.guard().unwrap();
        locked.runtime.runs[0].status = RunStatus::Completed;
    }
    // The turn ends as a worker's does: its own containers stop, its preview stays.
    let attempt = state.guard().unwrap().runtime.runs[0].attempts[0].clone();
    crate::lifecycle::stop_attempt(crate::engine::isolation(), &attempt).unwrap();
    crate::lifecycle::reconcile(
        crate::engine::isolation(),
        || Ok(crate::lifecycle::owners(&state.guard().unwrap().runtime.runs)),
        &[],
    )
    .unwrap();
    assert_eq!(
        client.get(url.clone()).send().unwrap().text().unwrap(),
        "control-preview-ok"
    );
    let saved = serde_json::to_vec(&*state.guard().unwrap()).unwrap();
    let restarted: State = serde_json::from_slice(&saved).unwrap();
    assert_eq!(restarted.previews[0].url.as_deref(), Some(url.as_str()));
    // Simulate the old process releasing its listener, then restore only
    // durable intent and the verified existing container into a fresh node.
    state.guard().unwrap().previews[0].status = PreviewStatus::Unrecognised("restoring".into());
    state.guard().unwrap().previews[0]
        .stopped
        .store(true, Ordering::Relaxed);
    let start = Instant::now();
    loop {
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", url.port().unwrap())) {
            drop(listener);
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(3));
        std::thread::sleep(Duration::from_millis(25));
    }
    let state = crate::store::Store::new(restarted);
    let _restored_cleanup = Cleanup(state.clone());
    restore(state.clone(), &threads(), crate::engine::isolation());
    assert_eq!(
        client.get(url.clone()).send().unwrap().text().unwrap(),
        "control-preview-ok"
    );
    let id = result["id"].as_str().unwrap();
    assert!(stop(&state, "another-chat", id).is_err());
    let mut wrong_identity = state.guard().unwrap().previews[0].clone();
    wrong_identity.container_id = Some("0".repeat(64));
    assert!(
        stop_resource(crate::engine::isolation(), &wrong_identity).is_err(),
        "A replacement identity must never be stopped"
    );
    stop(&state, &chat, id).unwrap();
    stop(&state, &chat, id).unwrap();
    assert_eq!(state.guard().unwrap().previews[0].status, PreviewStatus::Stopped);
    state.guard().unwrap().runtime.runs[0].status = RunStatus::Running;
    let replacement = self::start(
        &state,
        &run_id,
        Input {
            command: command.into(),
            port: 8080,
        },
    )
    .unwrap();
    assert_eq!(replacement["id"], result["id"]);
    assert_ne!(
        state.guard().unwrap().previews[0].container_id,
        wrong_identity.container_id
    );
    stop(&state, &chat, id).unwrap();
}

#[test]
fn preview_launch_vector_is_pinned() {
    use crate::engine::golden::{fill, pin_equivalent};
    let mut arguments = control_isolation::Docker::detached_arguments(&container(
        "control-ws-1-preview",
        "node-1",
        "sha256:img",
        control_isolation::User { uid: 501, gid: 20 },
        "/golden/workspace",
        "cargo run",
    ))
    .unwrap();
    // The wrapper embeds the port forwarder's source; pin its frame, not the source.
    let wrapper = arguments
        .iter_mut()
        .find(|word| word.starts_with("set -eu\nexec 2>&1\n"))
        .unwrap();
    assert!(wrapper.contains(include_str!("../../tools/port-forward/main.rs")));
    *wrapper = wrapper.replace(include_str!("../../tools/port-forward/main.rs"), "{forwarder}");
    pin_equivalent(&arguments, &fill(GOLDEN, &[]));
}
const GOLDEN: &[&str] = &[
    "run",
    "--detach",
    "--pull=never",
    "--init",
    "--name",
    "control-ws-1-preview",
    "--label",
    "dev.control.node=node-1",
    "--label",
    "dev.control.attempt=control-ws-1-preview",
    "--label",
    "dev.control.purpose=preview",
    "--network",
    "none",
    "--user",
    "501:20",
    "--read-only",
    "--cap-drop=ALL",
    "--security-opt=no-new-privileges",
    "--pids-limit=128",
    "--memory=1g",
    "--cpus=2",
    "--log-driver=local",
    "--log-opt=max-size=1m",
    "--log-opt=max-file=2",
    "--tmpfs",
    "/tmp:rw,exec,nosuid,nodev,size=512m",
    "--tmpfs",
    "/home/agent:rw,nosuid,uid=501,gid=20,size=64m",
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
    "CARGO_TARGET_DIR=/tmp/target",
    "--mount",
    "type=bind,src=/golden/workspace,dst=/workspace,readonly",
    "--workdir",
    "/workspace",
    "sha256:img",
    "bash",
    "-c",
    "set -eu\nexec 2>&1\ncat > /tmp/control-port-forward.rs <<'CONTROL_FORWARD_SOURCE'\n{forwarder}\nCONTROL_FORWARD_SOURCE\nrustc --edition=2024 /tmp/control-port-forward.rs -o /tmp/control-port-forward\nexec bash -c \"$1\"",
    "control-preview",
    "cargo run",
];

/// A running attempt with a trusted project, as a preview start needs.
fn previewable() -> (crate::store::Store, String) {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &chat, "Preview", "test").unwrap();
    let run = &mut state.runtime.runs[0];
    run.status = RunStatus::Running;
    run.attempts.push(Attempt {
        workspace_id: Some("generation".into()),
        project: Some("grant".into()),
        ..Default::default()
    });
    let id = run.id().as_str().to_owned();
    (crate::store::Store::new(state), id)
}
fn input() -> Input {
    Input {
        command: "true".into(),
        port: 8080,
    }
}

/// The container launches only once the preview's intent is durable: not
/// when storage refuses it under the lock (no intent is left), and not when
/// storage fails after the release (the intent stays, saved on recovery).
#[test]
fn a_preview_launches_only_once_its_intent_is_durable() {
    use crate::store::scripted::{Disk, quick, refused};
    use control_journal::writer::Writer;
    let (store, run) = previewable();
    let refusal = start_with(&store, &run, input(), refused, |_, _| {
        panic!("no launch without a saved intent")
    });
    assert!(
        refusal
            .err()
            .unwrap()
            .to_string()
            .contains("Could not save preview intent")
    );
    assert!(store.read(|state| state.previews.is_empty()).unwrap());

    let writer = Writer::new(&crate::test_support::threads(), Disk::failing(3), quick);
    let kept = start_with(&store, &run, input(), crate::store::scripted::stage(&writer), |_, _| {
        panic!("no launch before the intent is durable")
    });
    assert!(kept.err().unwrap().to_string().contains("not saved yet"));
    store
        .read(|state| {
            assert_eq!(state.previews.len(), 1, "others may have seen the intent, so it stays");
            assert_eq!(state.previews[0].status, PreviewStatus::Preparing);
        })
        .unwrap();
}

/// A launched preview answers with its address and returns its proxy as a
/// service to start; nothing serves until that service runs.
#[test]
fn a_launched_preview_returns_its_proxy_to_start() {
    use control_effect::spawn::{Inline, Kind, Spawner};
    let (store, run) = previewable();
    let (reply, proxy) = start_with(&store, &run, input(), crate::store::scripted::durable, |_, _| {
        Ok("container".into())
    })
    .unwrap();
    let preview = store.read(|state| state.previews[0].clone()).unwrap();
    assert_eq!(reply, json!({"id":preview.id,"url":preview.url}));
    assert_eq!(preview.status, PreviewStatus::Running);
    let proxy = proxy.expect("a new preview returns its proxy");
    assert_eq!(
        (proxy.kind(), proxy.name()),
        (Kind::Service, Some("control-preview-proxy"))
    );
    let inline = std::sync::Arc::new(Inline::default());
    Spawner::new(inline.clone()).run(proxy).unwrap();
    assert_eq!(
        inline.started(),
        [(Kind::Service, Some("control-preview-proxy".into()))]
    );
    let (again, nothing) = start_with(&store, &run, input(), crate::store::scripted::durable, |_, _| {
        panic!("a running preview is not launched again")
    })
    .unwrap();
    assert_eq!(again, reply);
    assert!(nothing.is_none());
}

fn running_preview(chat: &str, port: u16) -> Preview {
    let id = "control-gen-1-preview";
    Preview {
        id: id.into(),
        chat: chat.into(),
        attempt: Attempt::default(),
        port: 8000,
        command_hash: "hash".into(),
        container_id: Some("a".repeat(64)),
        url: Some(origin(id, port)),
        status: PreviewStatus::Running,
        stopped: Arc::default(),
    }
}
/// An engine on which the preview's container no longer exists.
fn container_gone() -> &'static dyn Isolation {
    use crate::engine::fake::{Call, Fake, Reply};
    Box::leak(Box::new(Fake(|call: Call| match call {
        Call::Inspect(_) => Err(io::Error::other("No such container")),
        Call::List(..) => Ok(Reply::Listed(Vec::new())),
        Call::Kill(_) | Call::Remove(_) => Ok(Reply::Done),
    })))
}
fn until(mut done: impl FnMut() -> bool) -> bool {
    (0..200).any(|_| {
        done() || {
            std::thread::sleep(Duration::from_millis(25));
            false
        }
    })
}
#[test]
fn unanswered_connections_get_a_reason_and_only_a_gone_container_retires() {
    let preview = running_preview("chat", 1);
    let observed = |running: bool, id: &str| Observed {
        id: id.into(),
        running,
        ..Observed::default()
    };
    let listed = vec![Listed {
        id: "b".repeat(64).as_str().into(),
        name: "control-gen-1-preview".into(),
        labels: Default::default(),
    }];
    let own = "a".repeat(64);
    for (inspected, listing, expected) in [
        (Ok(vec![observed(true, &own)]), Ok(Vec::new()), Backing::Serving),
        (Ok(vec![observed(false, &own)]), Ok(Vec::new()), Backing::Gone),
        (Ok(vec![observed(true, &"b".repeat(64))]), Ok(Vec::new()), Backing::Gone),
        (Err(fail("gone")), Ok(Vec::new()), Backing::Gone),
        (Err(fail("gone")), Ok(listed), Backing::Unknown),
        (Err(fail("gone")), Err(fail("engine down")), Backing::Unknown),
        (Ok(Vec::new()), Ok(Vec::new()), Backing::Unknown),
    ] {
        assert_eq!(backing(&preview, inspected, || listing), expected);
    }
    assert_eq!(settle(Backing::Serving), [Effect::Reply(Backing::Serving)]);
    assert_eq!(settle(Backing::Unknown), [Effect::Reply(Backing::Unknown)]);
    assert_eq!(settle(Backing::Gone), [Effect::Reply(Backing::Gone), Effect::Retire]);
    assert!(gateway(Backing::Gone).starts_with("HTTP/1.1 502 Bad Gateway\r\n"));
    // Only the record that still names the gone container is retired.
    let mut records = vec![preview.clone()];
    let mut replaced = preview.clone();
    replaced.container_id = Some("c".repeat(64));
    assert!(!retire(&mut records, &replaced));
    assert!(retire(&mut records, &preview));
    assert_eq!(records[0].status, PreviewStatus::Unavailable);
    assert!(preview.stopped.load(Ordering::Relaxed));
    assert!(!retire(&mut records, &preview));
}
#[test]
fn a_proxy_whose_container_is_gone_answers_502_and_stops_listening_and_being_framed() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let preview = running_preview("chat", port);
    let mut state = State::default();
    state.previews.push(preview.clone());
    let framed = dm_policy(&state.previews, "chat");
    assert_ne!(framed, control_http::Policy::Dm(control_http::Frames::default()));
    let shared = Store::new(state);
    threads()
        .run(proxy(preview, listener, container_gone(), retiring(shared.clone())).unwrap())
        .unwrap();
    let mut client = TcpStream::connect(("127.0.0.1", port)).unwrap();
    client
        .write_all(format!("GET / HTTP/1.1\r\nHost: control-gen-1-preview.localhost:{port}\r\n\r\n").as_bytes())
        .unwrap();
    let mut response = String::new();
    client.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 502 Bad Gateway\r\n"), "{response:?}");
    assert!(response.ends_with("Start the preview again from its chat."));
    // The record says so, the page stops framing it and the port is released.
    assert!(until(
        || shared.guard().unwrap().previews[0].status == PreviewStatus::Unavailable
    ));
    let previews = shared.guard().unwrap().previews.clone();
    assert!(matches!(endpoints(&previews, "chat")[0].state, View::Unavailable));
    assert_eq!(
        dm_policy(&previews, "chat"),
        control_http::Policy::Dm(control_http::Frames::default())
    );
    assert!(until(|| TcpListener::bind(("127.0.0.1", port)).is_ok()));
}
#[test]
fn restore_after_a_restart_lists_a_gone_preview_unavailable_without_listening() {
    let generation = crate::test_support::unique("preview-restore");
    std::fs::create_dir_all(crate::runtime::workspace(&generation).unwrap()).unwrap();
    let spare = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = spare.local_addr().unwrap().port();
    drop(spare);
    let mut preview = running_preview("chat", port);
    preview.id = format!("control-{generation}-preview");
    preview.url = Some(origin(&preview.id, port));
    preview.attempt = Attempt {
        workspace_id: Some(generation),
        project: Some("p-approved".into()),
        node_id: Some("node".into()),
        image: Some("sha256:image".into()),
        ..Default::default()
    };
    let mut state = State::default();
    state.previews.push(preview);
    let shared = Store::new(state);
    restore(shared.clone(), &threads(), container_gone());
    let previews = shared.guard().unwrap().previews.clone();
    assert_eq!(previews[0].status, PreviewStatus::Unavailable);
    assert_eq!(
        dm_policy(&previews, "chat"),
        control_http::Policy::Dm(control_http::Frames::default())
    );
    assert!(TcpListener::bind(("127.0.0.1", port)).is_ok());
}
