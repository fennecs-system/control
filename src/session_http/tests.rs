use crate::runtime::RunKind;
use crate::runtime::RunStatus;

#[test]
fn chat_listing_filters_preserve_default_bytes_and_apply_limit_last() {
    use serde_json::json;
    let mut state = crate::State::default();
    let root = crate::chat::create(&mut state);
    let child = crate::chat::create(&mut state);
    state.chats.iter_mut().find(|s| s.id == child).unwrap().parent_chat = Some(root);
    crate::chat::create(&mut state);
    let read = |args| reads::ReadTool::of("control_chats_list", &args).unwrap().view(&state);
    let original = crate::chat::Listing::of(&state);
    assert_eq!(
        read(json!({})).unwrap().raw().unwrap().get(),
        serde_json::value::to_raw_value(&original).unwrap().get()
    );
    let all = read(json!({})).unwrap().value().unwrap();
    let roots = read(json!({"roots_only":true,"status":"idle","limit":1}))
        .unwrap()
        .value()
        .unwrap();
    let expected: Vec<_> = all
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["parent_chat"].is_null() && row["status"] == "idle")
        .take(1)
        .cloned()
        .collect();
    assert_eq!(roots, json!(expected));
    assert_eq!(read(json!({"status":"queued"})).unwrap().value().unwrap(), json!([]));
    assert_eq!(
        read(json!({"roots_only":false,"limit":200})).unwrap().value().unwrap(),
        all
    );
    for args in [
        json!({"limit":0}),
        json!({"limit":201}),
        json!({"limit":1.5}),
        json!({"roots_only":"true"}),
        json!({"status":1}),
        json!({"status":"missing"}),
        json!({"extra":true}),
    ] {
        assert!(read(args).is_err());
    }
}
/// Control's own work around a conversation, without model calls: send,
/// record the run's reply, save durably, then load the transcript and page,
/// for many 15-turn conversations in one growing state. Profile with perf.
#[test]
#[ignore = "profiling workload; set CONTROL_STATE_DIR to a scratch directory and optionally CONTROL_PROFILE_CONVERSATIONS"]
fn fifteen_turn_conversations_workload() {
    #[derive(Default)]
    struct Stage {
        wall_ns: u128,
        cpu_ns: u128,
        calls: u64,
    }
    fn cpu_ns() -> u128 {
        let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        assert_eq!(
            unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) },
            0
        );
        time.tv_sec as u128 * 1_000_000_000 + time.tv_nsec as u128
    }
    fn measure<T>(stage: &mut Stage, action: impl FnOnce() -> T) -> T {
        let wall = std::time::Instant::now();
        let cpu = cpu_ns();
        let result = action();
        stage.cpu_ns += cpu_ns() - cpu;
        stage.wall_ns += wall.elapsed().as_nanos();
        stage.calls += 1;
        result
    }
    let mut stages: [Stage; 5] = std::array::from_fn(|_| Stage::default());
    println!(
        "{}",
        serde_json::json!({"layout":{"session_bytes":std::mem::size_of::<crate::chat::Session>(),"run_bytes":std::mem::size_of::<crate::runtime::Run>(),"attempt_bytes":std::mem::size_of::<crate::usage::Attempt>()}})
    );
    assert!(
        std::env::var_os("CONTROL_STATE_DIR").is_some(),
        "saves write to CONTROL_STATE_DIR"
    );
    let conversations = std::env::var("CONTROL_PROFILE_CONVERSATIONS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(20);
    let reply = "## Result\n\nThe server is **ready** and both bots joined.\n\n- `server.jar` verified\n- ViaProxy listening on 25566\n- Alice and Cass in the player list\n\n```sh\njava -jar server.jar nogui\n```\n\n".repeat(12);
    let mut state = crate::State::default();
    let start = std::time::Instant::now();
    for _ in 0..conversations {
        let id = crate::chat::create(&mut state);
        for turn in 0..15 {
            let body = format!("message=Turn+{turn}%3A+keep+building+the+house+and+report+progress");
            assert!(
                measure(&mut stages[0], || super::handle(
                    &mut state,
                    "POST",
                    &format!("/dm/{id}/messages"),
                    "engineering",
                    "Accept: application/json\r\n",
                    body.as_bytes()
                ))
                .is_some()
            );
            let run = state
                .runtime
                .runs
                .iter_mut()
                .rev()
                .find(|run| run.chat_id.as_deref() == Some(id.as_str()))
                .unwrap();
            run.status = RunStatus::Completed;
            *run.result = reply.clone();
            let mut attempt = crate::usage::Attempt::new();
            attempt.activity = (0..20)
                .map(|i| crate::usage::Activity {
                    id: format!("tool-{i}"),
                    kind: "command_execution".into(),
                    text: format!("cargo test --workspace -p crate-{i}"),
                    output: "test result: ok. 412 passed; 0 failed\n".repeat(8),
                    status: "completed".into(),
                })
                .collect();
            run.attempts.push(attempt);
            // As commit does when a run finishes.
            measure(&mut stages[1], || crate::history::archive_run(run)).unwrap();
            measure(&mut stages[2], || crate::storage::save(&mut state)).unwrap();
            for (stage, page) in ["transcript", ""].into_iter().enumerate() {
                let target = if page.is_empty() {
                    format!("/dm/{id}")
                } else {
                    format!("/dm/{id}/{page}")
                };
                assert!(
                    measure(&mut stages[stage + 3], || super::handle(
                        &mut state,
                        "GET",
                        &target,
                        "engineering",
                        "",
                        b""
                    ))
                    .is_some()
                );
            }
        }
    }
    let turns = conversations * 15;
    for (name, stage) in ["send_and_save", "archive", "save", "transcript", "page"]
        .into_iter()
        .zip(stages)
    {
        println!(
            "{}",
            serde_json::json!({"stage":name,"calls":stage.calls,"mean_wall_ns":stage.wall_ns/u128::from(stage.calls),"mean_cpu_ns":stage.cpu_ns/u128::from(stage.calls)})
        );
    }
    println!(
        "{turns} turns in {:?} = {:?}/turn; saved state {} KiB",
        start.elapsed(),
        start.elapsed() / turns as u32,
        crate::history::persisting(|| serde_json::to_vec(&state)).unwrap().len() / 1024
    );
}
#[test]
fn memory_tree_has_one_address_and_the_old_ones_are_renamed() {
    let mut state = crate::State::default();
    let id = crate::chat::create(&mut state);
    let get = |state: &mut crate::State, path: &str| {
        let response = handle(state, "GET", path, "none", "", &[]).unwrap().into_bytes();
        String::from_utf8(response).unwrap()
    };
    for old in [format!("/chat/{id}/compaction"), format!("/dm/{id}/compaction")] {
        assert_eq!(
            crate::url_names::renamed(&old),
            Some(crate::compaction::memory_url(&id))
        );
    }
    assert_eq!(crate::compaction::memory_url(&id), format!("/dm/{id}/memory"));
    let page = get(&mut state, &crate::compaction::memory_url(&id));
    assert!(page.starts_with("HTTP/1.1 200 OK"));
    assert!(page.contains("<h2>Memory Tree</h2>") && page.contains("name='memory-detail'"));
    assert!(!page.to_lowercase().contains("compaction tree"));
    assert!(get(&mut state, &crate::url_names::dm(&id)).contains("Memory Tree ↗"));
}
#[test]
fn returning_to_chat_remembers_only_an_existing_authorized_conversation() {
    let mut state = crate::State::default();
    let id = crate::chat::create(&mut state);
    let response = handle(&mut state, "GET", &format!("/dm/{id}"), "none", "", &[])
        .unwrap()
        .into_bytes();
    assert!(
        String::from_utf8(response)
            .unwrap()
            .to_ascii_lowercase()
            .contains(&format!(
                "set-cookie: control_recent_chat={id}; path=/; httponly; samesite=strict"
            ))
    );
    let cookie = format!("Cookie: control_recent_chat={id}\r\n");
    let response = handle(&mut state, "GET", "/dms", "none", &cookie, &[])
        .unwrap()
        .into_bytes();
    assert!(
        String::from_utf8(response)
            .unwrap()
            .to_ascii_lowercase()
            .contains(&format!("location: /dm/{id}"))
    );
    for path in ["/dms?new=1", "/dms?discuss=tools", "/dms?improve=1"] {
        let response = handle(&mut state, "GET", path, "none", &cookie, &[])
            .unwrap()
            .into_bytes();
        assert!(String::from_utf8(response).unwrap().starts_with("HTTP/1.1 200 OK"));
    }
    let response = handle(&mut state, "GET", "/dms?new=1", "none", &cookie, &[])
        .unwrap()
        .into_bytes();
    let page = String::from_utf8(response).unwrap();
    assert!(
        page.contains("name='room'")
            && crate::rooms::NAMES
                .iter()
                .all(|room| page.contains(&format!("value='{room}'"))),
        "new chats can choose a room"
    );
    state.chats[0].actor = crate::identity::Actor::Unknown;
    for header in [
        &cookie,
        "Cookie: control_recent_chat=c-missing\r\n",
        "Cookie: control_recent_chat=../../tools\r\n",
    ] {
        let response = handle(&mut state, "GET", "/dms", "none", header, &[])
            .unwrap()
            .into_bytes();
        assert!(
            !String::from_utf8(response)
                .unwrap()
                .to_ascii_lowercase()
                .contains("location:")
        );
    }
}
#[test]
fn dm_pages_render_escaped_topbar_breadcrumb_without_picker_button() {
    let mut state = State::default();
    let ebony = chat::create(&mut state);
    state.chats.last_mut().unwrap().name = Some("Ebony <script>&\"1\"".into());
    let bract = chat::create(&mut state);
    state.chats.last_mut().unwrap().name = Some("Bract".into());

    for (target, expected_crumb) in [
        (
            format!("/dm/{ebony}"),
            "<span class=\"header-context\"><a href='/dms'>DM</a><span class='slash' aria-hidden='true'>/</span><span>Ebony &lt;script&gt;&amp;&quot;1&quot;</span></span>",
        ),
        (
            format!("/dm/{bract}"),
            "<span class=\"header-context\"><a href='/dms'>DM</a><span class='slash' aria-hidden='true'>/</span><span>Bract</span></span>",
        ),
        (
            "/dms?new=1".to_owned(),
            "<span class=\"header-context\"><a href='/dms'>DM</a><span class='slash' aria-hidden='true'>/</span><span>New DM</span></span>",
        ),
    ] {
        for cookie in [
            "",
            "Cookie: control_conversations=closed\r\n",
            "Cookie: lens=x; control_conversations=open\r\n",
        ] {
            let response = handle(&mut state, "GET", &target, "none", cookie, &[])
                .unwrap()
                .into_bytes();
            let page = String::from_utf8(response).unwrap();
            assert!(
                !page.contains("<details class='conversation-toggle"),
                "DM and New DM pages must not render the redundant picker button: {target} {cookie}"
            );
            assert!(
                page.contains(expected_crumb),
                "Top bar must carry escaped DM breadcrumb {expected_crumb} on {target}"
            );
            assert!(!page.contains("<script>"), "Title must be HTML-escaped on {target}");
        }
    }
}
#[test]
fn web_folder_picker_is_opt_in_and_bare_open_only_navigates() {
    let mut state = State::default();
    let id = chat::create(&mut state);
    assert!(
        !chat::transcript(&state, &id)
            .unwrap()
            .render()
            .contains("project-picker")
    );
    chat::send(&mut state, &id, "Discuss the design", "test").unwrap();
    assert!(
        !chat::transcript(&state, &id)
            .unwrap()
            .render()
            .contains("project-picker")
    );
    let before = serde_json::to_vec(&state).unwrap();
    let response = handle(
        &mut state,
        "POST",
        &format!("/dm/{id}/messages"),
        "",
        "engineering",
        b"message=%2Fopen",
    )
    .unwrap()
    .into_bytes();
    let response = String::from_utf8(response).unwrap();
    assert!(response.starts_with("HTTP/1.1 303 See Other\r\n"));
    assert!(
        response
            .lines()
            .filter_map(|line| line.split_once(':'))
            .any(|(name, value)| name.eq_ignore_ascii_case("location") && value.trim() == format!("/dm/{id}/project"))
    );
    assert_eq!(serde_json::to_vec(&state).unwrap(), before);
    // An explicit path produces an approval in the separate request panel.
    // The operator's path is checked now; a missing folder fails at once.
    assert!(
        chat::send(&mut state, &id, "/open /fixture/missing-source", "test")
            .unwrap_err()
            .contains("No readable folder")
    );
    assert!(state.chats[0].project.is_none());
    let source = std::env::temp_dir();
    chat::send(&mut state, &id, &format!("/open {}", source.display()), "test").unwrap();
    let transcript = chat::requests(&state, &id).unwrap();
    assert_eq!(transcript.matches("project-picker").count(), 1);
    assert!(transcript.contains("Trust folder and open"));
    assert!(state.chats[0].project.as_ref().unwrap().grant.is_none());
}
#[test]
fn post_dm_queue_reorders_and_rolls_back_both_messages_and_queue_order_on_save_failure() {
    let mut state = State::default();
    let id = chat::create(&mut state);
    chat::send(&mut state, &id, "/queue on", "test").unwrap();
    chat::send(&mut state, &id, "Active turn", "test").unwrap();
    state.runtime.runs[0].status = RunStatus::Running;
    chat::send(&mut state, &id, "Alpha", "test").unwrap();
    chat::send(&mut state, &id, "Beta", "test").unwrap();
    let r1 = state.runtime.runs[1].id().as_str().to_owned();
    let r2 = state.runtime.runs[2].id().as_str().to_owned();
    let before_messages: Vec<(String, Option<String>)> = state.chats[0]
        .messages
        .iter()
        .map(|m| (m.text.clone(), m.run_id.clone()))
        .collect();
    let before_orders = (state.runtime.runs[1].queue_order, state.runtime.runs[2].queue_order);

    // A refused save rolls back BOTH session.messages and run.queue_order atomically.
    let failed = handle_with(
        &mut state,
        |_: &mut State| Err(std::io::Error::other("disk full")),
        "POST",
        &format!("/dm/{id}/queue"),
        "none",
        "Accept: application/json\r\n",
        format!("order={r2},{r1}").as_bytes(),
    )
    .unwrap()
    .into_bytes();
    let failed = String::from_utf8(failed).unwrap();
    assert!(failed.starts_with("HTTP/1.1 400 Bad Request\r\n"), "{failed}");
    let after_failed: Vec<(String, Option<String>)> = state.chats[0]
        .messages
        .iter()
        .map(|m| (m.text.clone(), m.run_id.clone()))
        .collect();
    assert_eq!(after_failed, before_messages);
    assert_eq!(
        (state.runtime.runs[1].queue_order, state.runtime.runs[2].queue_order),
        before_orders
    );

    // Succeeding save persists the new order and returns JSON ok + order.
    let ok = handle_with(
        &mut state,
        |_: &mut State| Ok(()),
        "POST",
        &format!("/dm/{id}/queue"),
        "none",
        "Accept: application/json\r\n",
        format!("order={r2},{r1}").as_bytes(),
    )
    .unwrap()
    .into_bytes();
    let ok = String::from_utf8(ok).unwrap();
    assert!(ok.starts_with("HTTP/1.1 200 OK\r\n"), "{ok}");
    assert!(ok.contains(&format!("\"{r2}\",\"{r1}\"")), "{ok}");
    assert_eq!(state.chats[0].messages[2].text, "Beta");
    assert_eq!(state.chats[0].messages[3].text, "Alpha");
    assert!(state.runtime.runs[2].queue_order < state.runtime.runs[1].queue_order);

    // Native form fallback (move_id + direction) redirects back to the transcript.
    let moved = handle_with(
        &mut state,
        |_: &mut State| Ok(()),
        "POST",
        &format!("/dm/{id}/queue"),
        "none",
        "",
        format!("move_id={r1}&direction=up").as_bytes(),
    )
    .unwrap()
    .into_bytes();
    let moved = String::from_utf8(moved).unwrap();
    assert!(moved.starts_with("HTTP/1.1 303 See Other\r\n"), "{moved}");
    assert!(
        moved
            .lines()
            .filter_map(|line| line.split_once(':'))
            .any(|(name, value)| {
                name.eq_ignore_ascii_case("location") && value.trim() == format!("/dm/{id}/transcript#latest")
            }),
        "{moved}"
    );
    assert_eq!(state.chats[0].messages[2].text, "Alpha");
    assert_eq!(state.chats[0].messages[3].text, "Beta");
}
use super::*;
use reqwest::blocking::Client;
use std::time::{Duration, Instant};
#[test]
#[ignore = "requires built WASM and a local Chrome or Firefox WebDriver; isolated in-memory fixture, no credentials or models"]
fn live_transcript_updates_without_navigation() {
    browser_fixture(BrowserCase::Transcript);
}
#[test]
#[ignore = "requires built WASM and a local Chrome or Firefox WebDriver; isolated in-memory fixture, no credentials or models"]
fn live_long_messages_validate_and_deliver_without_truncation() {
    browser_fixture(BrowserCase::LongMessages);
}
#[test]
#[ignore = "requires built WASM and a local WebDriver; isolated publications, no credentials or models"]
fn live_artifact_tabs_follow_publications_and_focus_preserves_the_composer() {
    browser_fixture(BrowserCase::Artifacts);
}
#[test]
#[ignore = "requires built WASM and a local WebDriver; synthetic documents, no credentials or models"]
fn live_document_previews_and_operator_layouts() {
    browser_fixture(BrowserCase::Documents);
}
#[test]
#[ignore = "requires built WASM and a local WebDriver; isolated composer, no models"]
fn live_command_menu_stays_in_view_and_follows_selection() {
    browser_fixture(BrowserCase::Commands);
}
enum BrowserCase {
    Commands,
    Transcript,
    LongMessages,
    Artifacts,
    Documents,
}
fn browser_fixture(case: BrowserCase) {
    use std::io::{BufRead, Read, Write};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let (mut initial, chat) = crate::design::tests::paused();
    let question = initial.runtime.runs[0].question.take().unwrap();
    initial.runtime.runs[0].status = RunStatus::Running;
    initial.runtime.runs[0].result.clear();
    if matches!(case, BrowserCase::Documents) {
        crate::ui_previews::knowledge(&mut initial);
        for index in 0..16 {
            let id = crate::chat::create(&mut initial);
            let session = initial.chats.last_mut().unwrap();
            session.name = Some(format!("Room task {index}"));
            session.room = Some("general".into());
            initial.collective.posts.push(
                crate::rooms::Post {
                    room: format!("general/{id}"),
                    text: "Task thread".into(),
                    chat: Some(id),
                    run: None,
                    key: String::new(),
                    delivery: Default::default(),
                }
                .into(),
            );
        }
    }
    if matches!(case, BrowserCase::Artifacts) {
        for attempt in &mut initial.runtime.runs[0].attempts {
            attempt.artifact = None;
        }
    }
    crate::projects::request(
        &mut initial,
        &chat,
        "/fixture/project",
        crate::projects::Requester::Agent { run: None },
    )
    .unwrap();
    let long_chat = crate::chat::create(&mut initial);
    let (ports, _, port_chat) = crate::ports::tests::pending_fixture();
    initial.services.extend(ports.services);
    initial.ports.extend(ports.ports);
    initial.runtime.runs.extend(ports.runtime.into_inner().runs.into_runs());
    initial.chats.extend(ports.chats);
    // Retained asynchronous service output uses a different path from
    // provider Activity events. Exercise both through the real WASM poller.
    let mut service = serde_json::to_value(&initial.services[0]).unwrap();
    service["executions"] = json!([{"id":"browser-command","digest":"fixture","run":initial.runtime.runs[0].id(),"attempt":"fixture","command":"printf service-output","display_command":"printf service-output","timeout_seconds":120,"status":"running","output":"Service streaming alpha","truncated":false,"exit_code":null,"diagnostic":""}]);
    initial.services[0] = serde_json::from_value(service).unwrap();
    // In-memory mutations have no storage checkpoint. Publish the same hint
    // when the fixture's write guard drops; HTTP reads use the inner mutex.
    struct FixtureState(crate::store::Store);
    struct FixtureWrite<'a>(crate::store::Guard<'a>, bool);
    impl std::ops::Deref for FixtureWrite<'_> {
        type Target = crate::State;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }
    impl std::ops::DerefMut for FixtureWrite<'_> {
        fn deref_mut(&mut self) -> &mut Self::Target {
            self.1 = true;
            &mut self.0
        }
    }
    impl Drop for FixtureWrite<'_> {
        fn drop(&mut self) {
            if self.1 {
                crate::live_updates::notify();
            }
        }
    }
    impl FixtureState {
        fn lock(&self) -> Result<FixtureWrite<'_>, ()> {
            self.0.guard().map(|guard| FixtureWrite(guard, false)).map_err(|_| ())
        }
    }
    let state = FixtureState(crate::store::Store::new(initial));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    let artifact_host = listener.local_addr().unwrap().to_string();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let failed = Arc::new(AtomicBool::new(false));
    let rejected = Arc::new(AtomicBool::new(false));
    let reject = rejected.clone();
    let port_posts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let posted_ports = port_posts.clone();
    let reject_port = Arc::new(AtomicBool::new(false));
    let rejected_port = reject_port.clone();
    let served = state.0.clone();
    let event_cancel = control_effect::sync::CancelToken::new();
    let events = event_cancel.clone();
    let stopped = stop.clone();
    let fail = failed.clone();
    let thread = std::thread::spawn(move || {
        let artifact_key = crate::artifacts::pane::render::Key::of("browser-fixture-only");
        while !stopped.load(Ordering::Relaxed) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            };
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            let method = line.split_whitespace().next().unwrap_or("GET").to_owned();
            let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
            let mut headers = String::new();
            let mut length = 0;
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
                    break;
                }
                if let Some((key, value)) = header.split_once(':')
                    && key.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse::<usize>().unwrap();
                }
                headers.push_str(&header);
            }
            assert!(length < 64 * 1024);
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            if path.starts_with("/tool-window/") {
                let _ = crate::server::socket::write(&mut stream, &crate::web_assets::serve(&path));
            } else if path == "/knowledge" {
                let reply = crate::server::routes::read_reply(
                    &served,
                    &crate::knowledge::PAGE,
                    (crate::knowledge::Request::default(), crate::Sidebar::Open),
                );
                let _ = stream.write_all(&reply);
            } else if path == "/google" {
                let page = crate::pages::google(&crate::pages::GoogleView {
                    client_id: Some("fixture.apps.googleusercontent.com".into()),
                    connected: Some(true),
                    client_secret: true,
                    callback: format!("http://{artifact_host}/google/callback"),
                    standing: crate::node_secrets::Standing::PerUse,
                    note: "",
                });
                let _ = crate::server::socket::write(
                    &mut stream,
                    &crate::server::routes::Response::built(
                        "200 OK",
                        "text/html; charset=utf-8",
                        page.as_bytes(),
                        "",
                        control_http::Policy::Restricted,
                    ),
                );
            } else if path.contains("/artifacts/") {
                let (route, query) = path.split_once('?').unwrap_or((&path, ""));
                let reply = if let Some(grant) = artifact_key.open(route) {
                    crate::server::routes::read_reply(
                        &served,
                        &crate::artifacts::pane::render::RENDER,
                        crate::artifacts::pane::render::Request::of(grant, &artifact_host),
                    )
                } else {
                    let request =
                        crate::artifacts::pane::Request::of(&method, route, &crate::fields(query), &artifact_key)
                            .expect("fixture artifact route");
                    crate::server::routes::read_reply(&served, &crate::artifacts::pane::PANE, request)
                };
                let _ = stream.write_all(&reply);
            } else if let Some(request) = crate::previews::pane::Request::of(&method, &path) {
                let reply = crate::server::routes::read_reply(&served, &crate::previews::pane::PANE, request);
                let _ = stream.write_all(&reply);
            } else if path == "/events" {
                let token = events.clone();
                std::thread::spawn(move || {
                    let _ = crate::live_updates::fixture_stream(&mut stream, &token);
                });
            } else if let Some(stylesheet) = crate::stylesheet(&path) {
                let _ = crate::server::socket::write(&mut stream, &stylesheet);
            } else if path == "/tools/ports" {
                posted_ports.fetch_add(1, Ordering::Relaxed);
                let fail_save = rejected_port.swap(false, Ordering::Relaxed);
                let served = served.clone();
                std::thread::spawn(move || {
                    // Leave transcript polling live while operator validation
                    // is slow, including one recoverable persistence error.
                    std::thread::sleep(Duration::from_millis(1800));
                    let writer = control_journal::writer::Writer::new(
                        &crate::test_support::threads(),
                        crate::store::scripted::Disk::default(),
                        crate::store::scripted::quick,
                    );
                    let stage = crate::store::scripted::stage(&writer);
                    if let Some(response) = crate::ports::http_with_save(
                        &served,
                        &crate::test_support::threads(),
                        &method,
                        &path,
                        &body,
                        crate::Sidebar::Open,
                        |state, staging| {
                            if fail_save {
                                Err(std::io::Error::other("fixture port save failed"))
                            } else {
                                stage(state, staging)
                            }
                        },
                    ) {
                        let _ = crate::server::socket::write(&mut stream, &response);
                    }
                });
            } else if path.contains("/transcript") && fail.load(Ordering::Relaxed) {
                let _ = stream
                    .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            } else if method == "POST" && path.ends_with("/messages") {
                let id = path.trim_start_matches("/dm/").trim_end_matches("/messages");
                let fields = crate::fields(&String::from_utf8_lossy(&body));
                let mut state = served.guard().unwrap();
                let response = send_message(
                    &mut state,
                    id,
                    "engineering",
                    &headers,
                    &fields,
                    |_: &mut crate::State| {
                        if reject.load(Ordering::Relaxed) {
                            Err(std::io::Error::other("fixture disk full"))
                        } else {
                            Ok(())
                        }
                    },
                );
                let _ = crate::server::socket::write(&mut stream, &response);
                for run in state.runtime.runs.iter_mut() {
                    if run.chat_id.as_deref() == Some(id) && run.status == RunStatus::Queued {
                        run.status = RunStatus::Completed;
                        *run.result=format!("{}\n\n{}",run.objective.replace("Prompt","Response"),"A retained paragraph exercises a longer conversation, including **formatted text**, `code`, and evidence without navigating the composer.\n\n".repeat(32));
                    }
                }
            } else if let Some(query) = path.strip_prefix("/?") {
                let html = crate::pages::public_render(&served.guard().unwrap(), &crate::fields(query), "none");
                let _ = control_http::respond(
                    &mut stream,
                    "200 OK",
                    "text/html; charset=utf-8",
                    html.as_bytes(),
                    "",
                    control_http::Policy::Embedded,
                );
            } else if let Some(response) = crate::session_http::handle(
                &mut served.guard().unwrap(),
                &method,
                &path,
                "engineering",
                &headers,
                &body,
            ) {
                let _ = crate::server::socket::write(&mut stream, &response);
            }
        }
    });
    struct Fixture {
        stop: Arc<AtomicBool>,
        events: control_effect::sync::CancelToken,
        thread: Option<std::thread::JoinHandle<()>>,
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            self.events.cancel();
            let _ = self.thread.take().unwrap().join();
        }
    }
    let _fixture = Fixture {
        stop,
        events: event_cancel,
        thread: Some(thread),
    };
    let driver = std::env::var("CONTROL_WEBDRIVER_URL").expect("local WebDriver URL");
    let chrome = std::env::var("CONTROL_QA_BROWSER").is_ok_and(|s| s == "chrome");
    let capabilities = if chrome {
        json!({"browserName":"chrome","goog:chromeOptions":{"binary":"/Applications/Google Chrome.app/Contents/MacOS/Google Chrome","args":["--headless=new","--no-first-run","--no-default-browser-check"]}})
    } else {
        json!({"browserName":"firefox","moz:firefoxOptions":{"binary":"/Applications/Firefox.app/Contents/MacOS/firefox","args":["-headless"]}})
    };
    let client = Client::builder().timeout(Duration::from_secs(20)).build().unwrap();
    let session: Value = client
        .post(format!("{driver}/session"))
        .json(&json!({"capabilities":{"alwaysMatch":capabilities}}))
        .send()
        .unwrap()
        .json()
        .unwrap();
    let id = session["value"]["sessionId"].as_str().expect("Browser session failed");
    struct Browser {
        client: Client,
        url: String,
    }
    impl Browser {
        #[track_caller]
        fn request(&self, method: reqwest::Method, path: &str, args: Value) -> Value {
            let mut r = self.client.request(method.clone(), format!("{}{path}", self.url));
            if method == reqwest::Method::POST {
                r = r.json(&args);
            }
            let response = r.send().unwrap();
            let status = response.status();
            let value: Value = response.json().unwrap();
            assert!(status.is_success(), "WebDriver {path}: {}", value["value"]["error"]);
            value["value"].clone()
        }
        #[track_caller]
        fn post(&self, path: &str, args: Value) -> Value {
            self.request(reqwest::Method::POST, path, args)
        }
        fn get(&self, path: &str) -> Value {
            self.request(reqwest::Method::GET, path, Value::Null)
        }
        #[track_caller]
        fn element(&self, selector: &str) -> String {
            self.post("/element",json!({"using":"css selector","value":selector}))["element-6066-11e4-a52e-4f735466cecf"].as_str().unwrap().to_owned()
        }
        fn text(&self, selector: &str) -> String {
            let start = Instant::now();
            loop {
                let id = self.element(selector);
                let response = self
                    .client
                    .get(format!("{}/element/{id}/text", self.url))
                    .send()
                    .unwrap();
                let status = response.status();
                let value: Value = response.json().unwrap();
                if status.is_success() {
                    return value["value"].as_str().unwrap().to_owned();
                }
                assert!(
                    value["value"]["error"] == "stale element reference" && start.elapsed() < Duration::from_secs(10),
                    "WebDriver text: {}",
                    value["value"]["error"]
                );
                std::thread::sleep(Duration::from_millis(25));
            }
        }
        fn wait(&self, text: &str) {
            let start = Instant::now();
            loop {
                if self.text("body").contains(text) {
                    break;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(12),
                    "Transcript never displayed {text}"
                );
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    impl Drop for Browser {
        fn drop(&mut self) {
            let _ = self.client.delete(&self.url).send();
        }
    }
    let b = Browser {
        client,
        url: format!("{driver}/session/{id}"),
    };
    b.post("/timeouts", json!({"implicit":5000,"pageLoad":15000}));
    // Browser defaults differ; narrow layouts deliberately overlay the
    // composer with the open request drawer. Use the same desktop size
    // for both composer tests, then exercise responsive sizes below.
    b.post("/window/rect", json!({"width":1280,"height":900}));
    if matches!(case, BrowserCase::Commands) {
        b.post("/url", json!({"url":format!("{server}/dm/{chat}")}));
        let input = b.element("textarea[data-enter-sends=true]");
        b.post(&format!("/element/{input}/value"), json!({"text":"/"}));
        let menu = b.element("#chat-commands:not([hidden])");
        for (width, height) in [(1280, 900), (500, 500)] {
            b.post("/window/rect", json!({"width":width,"height":height}));
            b.post(&format!("/element/{input}/clear"), json!({}));
            b.post(&format!("/element/{input}/value"), json!({"text":"/"}));
            std::thread::sleep(Duration::from_millis(150));
            let rect = b.get(&format!("/element/{menu}/rect"));
            assert!(rect["y"].as_f64().unwrap() >= 0.0);
            assert!(rect["height"].as_f64().unwrap() <= 410.0);
            b.post(
                &format!("/element/{input}/value"),
                json!({"text":"\u{e015}".repeat(15)}),
            );
            let selected = b.element("#chat-commands [aria-selected=true]");
            let option = b.get(&format!("/element/{selected}/rect"));
            let rect = b.get(&format!("/element/{menu}/rect"));
            assert!(option["y"].as_f64().unwrap() >= rect["y"].as_f64().unwrap());
            assert!(
                option["y"].as_f64().unwrap() + option["height"].as_f64().unwrap()
                    <= rect["y"].as_f64().unwrap() + rect["height"].as_f64().unwrap()
            );
            assert!(b.get(&format!("/element/{menu}/property/scrollTop")).as_f64().unwrap() > 0.0);
        }
        let selected = b.element("#chat-commands [aria-selected=true]");
        let command = b.get(&format!("/element/{selected}/attribute/data-command"));
        b.post(&format!("/element/{input}/value"), json!({"text":"\u{e004}"}));
        assert_eq!(b.get(&format!("/element/{input}/property/value")), command);
        assert_eq!(b.get(&format!("/element/{menu}/property/hidden")), true);
        return;
    }
    if matches!(case, BrowserCase::Documents) {
        let doc = control_context::preview_view::Document {
            id: "1AbCdEfGhIjKlMnOpQrStUvWxYz0123456789_-abcd".into(),
            title: "Document preview fixture".into(),
            text: "First draft <script>literal</script>".into(),
            truncated: false,
        };
        state
            .lock()
            .unwrap()
            .chats
            .iter_mut()
            .find(|session| session.id == chat)
            .unwrap()
            .document_previews
            .push(doc);
        b.post("/url", json!({"url":format!("{server}/dm/{chat}")}));
        let preview = b.element("details[data-previews]>summary");
        b.post(&format!("/element/{preview}/click"), json!({}));
        b.wait("Document preview fixture");
        let choice = b.element("[data-preview-list] button");
        b.post(&format!("/element/{choice}/click"), json!({}));
        b.wait("First draft <script>literal</script>");
        assert_eq!(
            b.post(
                "/elements",
                json!({"using":"css selector","value":"[data-artifact-view] pre script"})
            )
            .as_array()
            .unwrap()
            .len(),
            0
        );
        state
            .lock()
            .unwrap()
            .chats
            .iter_mut()
            .find(|session| session.id == chat)
            .unwrap()
            .document_previews[0]
            .text = "Second draft, live update".into();
        b.wait("Second draft, live update");
        let expand = b.element("details[data-previews] [data-drawer-expand]");
        b.post(&format!("/element/{expand}/click"), json!({}));
        let body = b.element(".document-preview-body");
        let rect = b.get(&format!("/element/{body}/rect"));
        assert!(
            rect["x"].as_f64().unwrap() < 20.0 && rect["width"].as_f64().unwrap() > 1200.0,
            "Focused document preview must fill the page"
        );
        b.element(".document-preview-body pre");
        b.element("[data-artifact-view] a[target='_blank'][href^='https://docs.google.com/document/d/']");
        if let Ok(path) = std::env::var("CONTROL_QA_DOCUMENT_SCREENSHOT") {
            use base64::Engine;
            std::fs::write(
                path,
                base64::engine::general_purpose::STANDARD
                    .decode(b.get("/screenshot").as_str().unwrap())
                    .unwrap(),
            )
            .unwrap();
        }
        let mut widths = Vec::new();
        b.post("/window/rect", json!({"width":1920,"height":1080}));
        for path in [
            "/?view=agents",
            "/bots/history",
            "/?view=tools",
            "/?view=personas",
            "/?view=lenses",
            "/?view=monitor",
        ] {
            b.post("/url", json!({"url":format!("{server}{path}")}));
            let main = b.element("main");
            widths.push(b.get(&format!("/element/{main}/rect"))["width"].as_f64().unwrap());
        }
        assert!(
            widths.iter().all(|width| (widths[0] - width).abs() < 1.0),
            "Standard pages should share the Bots page width: {widths:?}"
        );
        b.post("/url", json!({"url":format!("{server}/knowledge")}));
        let canvas = b.element("#knowledge-graph.live");
        let rect = b.get(&format!("/element/{canvas}/rect"));
        let viewport = b
            .get(&format!("/element/{}/property/clientHeight", b.element("html")))
            .as_f64()
            .unwrap();
        assert!(
            rect["y"].as_f64().unwrap() + rect["height"].as_f64().unwrap() <= viewport,
            "The Knowledge canvas should fit the desktop viewport"
        );
        let svg = b.element("#knowledge-graph svg");
        let zoom = b.element("[data-canvas-controls='knowledge-graph'] [data-zoom='in']");
        let initial_box = b.get(&format!("/element/{svg}/attribute/viewBox"));
        b.post(&format!("/element/{zoom}/click"), json!({}));
        let zoomed_box = b.get(&format!("/element/{svg}/attribute/viewBox"));
        let numbers = |value: &Value| {
            value
                .as_str()
                .unwrap()
                .split_whitespace()
                .map(|n| n.parse::<f64>().unwrap())
                .collect::<Vec<_>>()
        };
        assert!(
            numbers(&zoomed_box)[2] < numbers(&initial_box)[2],
            "Zoom in must narrow the visible area"
        );
        b.post("/actions", json!({"actions":[{"type":"pointer","id":"graph-mouse","parameters":{"pointerType":"mouse"},"actions":[{"type":"pointerMove","duration":0,"origin":{"element-6066-11e4-a52e-4f735466cecf":canvas},"x":0,"y":0},{"type":"pointerDown","button":0},{"type":"pointerMove","duration":200,"origin":"pointer","x":70,"y":35},{"type":"pointerUp","button":0}]}]}));
        let panned_box = b.get(&format!("/element/{svg}/attribute/viewBox"));
        assert_ne!(zoomed_box, panned_box, "Dragging must pan the graph");
        let grid = b.element("#knowledge-graph .canvas-grid rect");
        for (index, name) in ["x", "y", "width", "height"].into_iter().enumerate() {
            let value = b
                .get(&format!("/element/{grid}/attribute/{name}"))
                .as_str()
                .unwrap()
                .parse::<f64>()
                .unwrap();
            assert!(
                (value - numbers(&panned_box)[index]).abs() < 0.02,
                "Grid must cover the panned viewport"
            );
        }
        let fit = b.element("[data-canvas-controls='knowledge-graph'] [data-zoom='fit']");
        b.post(&format!("/element/{fit}/click"), json!({}));
        if let Ok(path) = std::env::var("CONTROL_QA_KNOWLEDGE_SCREENSHOT") {
            use base64::Engine;
            std::fs::write(
                path,
                base64::engine::general_purpose::STANDARD
                    .decode(b.get("/screenshot").as_str().unwrap())
                    .unwrap(),
            )
            .unwrap();
        }
        b.post("/url", json!({"url":format!("{server}/?view=rooms&channel=general")}));
        assert_eq!(
            b.post(
                "/elements",
                json!({"using":"css selector","value":".room-thread-group[open]"})
            )
            .as_array()
            .unwrap()
            .len(),
            0
        );
        let linked = b.element(".room-linked-dms .room-links a");
        assert_eq!(b.get(&format!("/element/{linked}/displayed")), false);
        let summary = b.element(".room-linked-dms>summary");
        b.post(&format!("/element/{summary}/click"), json!({}));
        assert_eq!(b.get(&format!("/element/{linked}/displayed")), true);
        let list = b.element(".room-linked-dms .room-links");
        assert!(b.get(&format!("/element/{list}/rect"))["height"].as_f64().unwrap() <= 320.0);
        let threads = b.element(".room-thread-group>summary");
        b.post(&format!("/element/{threads}/click"), json!({}));
        let thread = b.element(".room-thread-group[open] .room-threads a");
        b.post(&format!("/element/{thread}/click"), json!({}));
        b.element(".room-thread-group[open] a[aria-current='page']");
        b.post("/url", json!({"url":format!("{server}/google")}));
        let disconnect = b.element("form[action='/google/disconnect'] button.secondary");
        assert_eq!(b.get(&format!("/element/{disconnect}/css/border-top-width")), "1px");
        assert_eq!(b.get(&format!("/element/{disconnect}/css/border-radius")), "3px");
        let setup = b.element("details>summary");
        b.post(&format!("/element/{setup}/click"), json!({}));
        let save = b.element("form[action='/google/client'] button.primary");
        for property in ["font-size", "padding", "border-radius"] {
            assert_eq!(
                b.get(&format!("/element/{disconnect}/css/{property}")),
                b.get(&format!("/element/{save}/css/{property}")),
                "Integration buttons should share {property}"
            );
        }
        return;
    }
    if matches!(case, BrowserCase::Artifacts) {
        let publish = |version: &str, present: bool| {
            let source = crate::test_support::scratch("browser-publication");
            std::fs::create_dir_all(&source).unwrap();
            let file = if present { "index.html" } else { "other.html" };
            std::fs::write(source.join(file), format!("<h1>Price site version {version}</h1>")).unwrap();
            let output = crate::test_support::unique("browser-output");
            crate::artifacts::publish(&source, &output).unwrap();
            state.lock().unwrap().runtime.runs[0]
                .attempts
                .push(crate::usage::Attempt {
                    artifact: Some(output.clone()),
                    ..Default::default()
                });
            std::fs::remove_dir_all(source).unwrap();
            output
        };
        let wait_output = |output: &str| {
            let started = Instant::now();
            loop {
                let frame = b.element("[data-artifact-view] iframe");
                if b.get(&format!("/element/{frame}/property/src"))
                    .as_str()
                    .is_some_and(|src| src.contains(output))
                {
                    return frame;
                }
                assert!(
                    started.elapsed() < Duration::from_secs(12),
                    "Live viewer did not follow publication"
                );
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        let first = publish("one", true);
        b.post("/url", json!({"url":format!("{server}/dm/{chat}")}));
        let input = b.element("textarea[data-enter-sends=true]");
        b.post(&format!("/element/{input}/value"), json!({"text":"Keep this draft"}));
        let artifacts = b.element("[data-artifacts]>summary");
        b.post(&format!("/element/{artifacts}/click"), json!({}));
        let file = b.element("[data-artifact-files] button");
        b.post(&format!("/element/{file}/click"), json!({}));
        wait_output(&first);
        let link = b.element("[data-artifact-view] a[target='_blank']");
        let full_url = b.get(&format!("/element/{link}/property/href"));
        assert!(full_url.as_str().unwrap().contains("/artifacts/live?file=index.html"));
        let expand = b.element("[data-artifacts] [data-drawer-expand]");
        b.post(&format!("/element/{expand}/click"), json!({}));
        assert_eq!(b.text("[data-artifacts] [data-drawer-expand]"), "Restore");
        for width in [1280, 390] {
            b.post("/window/rect", json!({"width":width,"height":900}));
            let viewport = b
                .get(&format!("/element/{}/property/clientWidth", b.element("html")))
                .as_f64()
                .unwrap();
            let frame = b.element("[data-artifact-view] iframe");
            let rect = b.get(&format!("/element/{frame}/rect"));
            assert!(
                rect["x"].as_f64().unwrap() < 20.0 && rect["width"].as_f64().unwrap() > viewport - 24.0,
                "Expanded preview must fill viewport width"
            );
        }
        if let Ok(path) = std::env::var("CONTROL_QA_FOCUS_SCREENSHOT") {
            use base64::Engine;
            std::fs::write(
                path,
                base64::engine::general_purpose::STANDARD
                    .decode(b.get("/screenshot").as_str().unwrap())
                    .unwrap(),
            )
            .unwrap();
        }
        b.post("/window/rect", json!({"width":1280,"height":900}));
        b.post(&format!("/element/{expand}/click"), json!({}));
        assert_eq!(b.get(&format!("/element/{input}/property/value")), "Keep this draft");
        let original = b.get("/window");
        let tab = b.post("/window/new", json!({"type":"tab"}));
        b.post("/window", json!({"handle":tab["handle"]}));
        b.post("/url", json!({"url":full_url}));
        wait_output(&first);
        let second = publish("two", true);
        wait_output(&second);
        b.post("/window", json!({"handle":original}));
        let frame = wait_output(&second);
        b.post("/frame", json!({"id":{"element-6066-11e4-a52e-4f735466cecf":frame}}));
        b.wait("Price site version two");
        b.post("/frame", json!({"id":null}));
        publish("three", false);
        b.wait("index.html is not in the latest output");
        let fourth = publish("four", true);
        wait_output(&fourth);
        assert_eq!(b.get(&format!("/element/{input}/property/value")), "Keep this draft");
        b.post("/window", json!({"handle":tab["handle"]}));
        wait_output(&fourth);
        b.post("/window", json!({"handle":original}));
        return;
    }
    if matches!(case, BrowserCase::LongMessages) {
        b.post("/url", json!({"url":format!("{server}/dm/{chat}")}));
        let input = b.element("textarea[data-enter-sends=true]");
        let text = format!("{} END", "long instructions ".repeat(250));
        b.post(&format!("/element/{input}/value"), json!({"text":text}));
        assert_eq!(b.get(&format!("/element/{input}/property/value")), text);
        let send = b.element(".send-message");
        b.post(&format!("/element/{send}/click"), json!({}));
        let started = Instant::now();
        while b.get(&format!("/element/{input}/property/value")) != "" {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "Long message was not acknowledged"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(
            state
                .lock()
                .unwrap()
                .chats
                .iter()
                .find(|c| c.id == chat)
                .unwrap()
                .messages
                .last()
                .unwrap()
                .text,
            text
        );
        for _ in 0..(control_context::limits::CHAT_MESSAGE_CHARS / 4000) {
            b.post(&format!("/element/{input}/value"), json!({"text":"x".repeat(4000)}));
        }
        assert_eq!(b.get(&format!("/element/{input}/property/validationMessage")), "");
        b.post(&format!("/element/{input}/value"), json!({"text":"x"}));
        assert_eq!(
            b.get(&format!("/element/{input}/property/validationMessage")),
            control_context::limits::CHAT_MESSAGE_ERROR
        );
        let count = state
            .lock()
            .unwrap()
            .chats
            .iter()
            .find(|c| c.id == chat)
            .unwrap()
            .messages
            .len();
        b.post(&format!("/element/{send}/click"), json!({}));
        assert_eq!(
            state
                .lock()
                .unwrap()
                .chats
                .iter()
                .find(|c| c.id == chat)
                .unwrap()
                .messages
                .len(),
            count
        );
        assert_eq!(
            b.get(&format!("/element/{input}/property/value"))
                .as_str()
                .unwrap()
                .len(),
            control_context::limits::CHAT_MESSAGE_CHARS + 1
        );
        b.post(&format!("/element/{input}/value"), json!({"text":"\u{e003}"}));
        assert_eq!(b.get(&format!("/element/{input}/property/validationMessage")), "");
        b.post(&format!("/element/{send}/click"), json!({}));
        let started = Instant::now();
        while b.get(&format!("/element/{input}/property/value")) != "" {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "Maximum message was not acknowledged"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(
            state
                .lock()
                .unwrap()
                .chats
                .iter()
                .find(|c| c.id == chat)
                .unwrap()
                .messages
                .last()
                .unwrap()
                .text,
            "x".repeat(control_context::limits::CHAT_MESSAGE_CHARS)
        );
        return;
    }
    let (child, newest) = {
        let mut state = state.lock().unwrap();
        let mut parent = String::new();
        for index in 0..55 {
            parent = crate::chat::create(&mut state);
            state.chats.last_mut().unwrap().name = Some(format!("History thread {index}"));
            state
                .runtime
                .enqueue(format!("History run {index}"), RunKind::Chat, "test");
            let run = state.runtime.runs.last_mut().unwrap();
            run.status = RunStatus::Completed;
            run.chat_id = Some(parent.clone());
        }
        let child = crate::chat::create(&mut state);
        let session = state.chats.last_mut().unwrap();
        session.parent_chat = Some(parent.clone());
        session.title = "Nested history agent".into();
        (child, parent)
    };
    let count = |b: &Browser, selector: &str| {
        b.post("/elements", json!({"using":"css selector","value":selector}))
            .as_array()
            .unwrap()
            .len()
    };
    // "Show turns", where the old run history redirects (the fixture server
    // does not redirect; `url_names` tests cover that), lists every DM's turns.
    b.post("/url", json!({"url":format!("{server}/bots/history?expand=1")}));
    b.wait("History run 54");
    assert_eq!(
        count(&b, "details.history-dm[open]"),
        50,
        "One page of DMs, every row open"
    );
    assert_eq!(count(&b, ".history-turn"), 49, "The newest DM, the child, has no turns");
    // Without filters, rows load their turns when opened.
    b.post("/url", json!({"url":format!("{server}/bots/history")}));
    b.element(".sidebar a[href='/?view=agents'][aria-current='page']");
    b.element("nav[aria-label='Bots'] a[href='/bots/history'][aria-current='page']");
    assert_eq!(count(&b, "nav[aria-label='History']"), 0, "One view, no tabs");
    assert_eq!(count(&b, "details.history-dm"), 50);
    assert_eq!(count(&b, ".history-turn"), 0, "Turns load on demand");
    b.element(&format!("details.history-dm[data-dm='{child}']"));
    let row = b.element(&format!("details[data-dm='{newest}'] > summary"));
    b.post(&format!("/element/{row}/click"), json!({}));
    b.wait("History run 54");
    assert_eq!(count(&b, &format!("details[data-dm='{newest}'] .history-turn")), 1);
    assert_eq!(
        count(&b, &format!("details[data-dm='{newest}'] [data-turns-slot]")),
        0,
        "The fragment replaced the link"
    );
    if let Ok(path) = std::env::var("CONTROL_QA_HISTORY_SCREENSHOT") {
        use base64::Engine;
        let screenshot = b.get("/screenshot");
        std::fs::write(
            path,
            base64::engine::general_purpose::STANDARD
                .decode(screenshot.as_str().unwrap())
                .unwrap(),
        )
        .unwrap();
    }
    for width in [1280, 390] {
        b.post("/window/rect", json!({"width":width,"height":900}));
        let body = b.element("body");
        assert!(
            b.get(&format!("/element/{body}/property/scrollWidth"))
                .as_i64()
                .unwrap()
                <= b.get(&format!("/element/{body}/property/clientWidth"))
                    .as_i64()
                    .unwrap(),
            "History must fit narrow screens without horizontal scrolling"
        );
    }
    b.post("/window/rect", json!({"width":1280,"height":900}));
    let older = b.element(".history-controls a[href*='older=']");
    b.post(&format!("/element/{older}/click"), json!({}));
    b.wait("History thread 0");
    assert!(!b.text("body").contains("History thread 54"));
    let parent = {
        let mut state = state.lock().unwrap();
        let parent = state
            .chats
            .iter()
            .find(|session| session.id == child)
            .unwrap()
            .parent_chat
            .clone()
            .unwrap();
        for index in 0..64 {
            crate::chat::create(&mut state);
            let session = state.chats.last_mut().unwrap();
            session.parent_chat = Some(parent.clone());
            session.title = format!("Spawned worker {index}");
        }
        parent
    };
    b.post("/url", json!({"url":format!("{server}/dm/{child}")}));
    let fresh_input = b.element("textarea[data-enter-sends=true]");
    assert!(
        !b.post(
            "/elements",
            json!({"using":"css selector","value":".sidebar-dm-branch[open]"})
        )
        .as_array()
        .unwrap()
        .is_empty(),
        "The active child's parent must be expanded in the sidebar"
    );
    b.post("/window/rect", json!({"width":1280,"height":900}));
    {
        let mut state = state.lock().unwrap();
        crate::chat::create(&mut state);
        state.chats.last_mut().unwrap().name = Some("Live recent thread".into());
    }
    b.wait("Live recent thread");
    assert_eq!(
        b.get(&format!("/element/{fresh_input}/name")),
        "textarea",
        "Refreshing the live sidebar must not reload chat"
    );
    for id in [&parent, &child] {
        let link = b.element(&format!(".sidebar-dms a[href='/dm/{id}']"));
        b.post(&format!("/element/{link}/click"), json!({}));
        b.element("textarea[data-enter-sends=true]");
    }
    let new_chat = b.element("#workspace-sidebar a.sidebar-new-dm");
    b.post(&format!("/element/{new_chat}/click"), json!({}));
    b.element("textarea[data-enter-sends=true]");
    assert!(
        b.post(
            "/elements",
            json!({"using":"css selector","value":"iframe.chat-transcript"})
        )
        .as_array()
        .unwrap()
        .is_empty()
    );
    {
        let mut state = state.lock().unwrap();
        let late = crate::chat::create(&mut state);
        let session = state.chats.last_mut().unwrap();
        session.parent_chat = Some(chat.clone());
        session.title = format!("Late background child {late}");
    }
    for path in ["/?view=tools", "/bots/history", "/dms"] {
        b.post("/url", json!({"url":format!("{server}{path}")}));
    }
    b.post("/url", json!({"url":format!("{server}/dm/{chat}")}));
    let input = b.element("textarea[data-enter-sends=true]");
    b.post(&format!("/element/{input}/value"), json!({"text":"/op"}));
    let option = b.element("#command-open");
    assert_eq!(b.get(&format!("/element/{option}/displayed")), true);
    b.post(&format!("/element/{option}/click"), json!({}));
    assert_eq!(b.get(&format!("/element/{input}/property/value")), "/open");
    assert_eq!(b.text(".composer-highlight .chat-command"), "/open");
    b.post(&format!("/element/{input}/clear"), json!({}));
    b.post(
        &format!("/element/{input}/value"),
        json!({"text":"Keep this unfinished draft"}),
    );
    // A descendant's new request opens the stable panel without navigating
    // the parent or touching the draft. Once closed it stays closed while
    // the same requests are still pending.
    let page_body = b.element("body");
    let request_toggle = b.element(".dm-panel-toggle > summary");
    let toggle = b.element(".dm-panel-toggle");
    if b.get(&format!("/element/{toggle}/property/open")) == true {
        b.post(&format!("/element/{request_toggle}/click"), json!({}));
    }
    {
        let mut state = state.lock().unwrap();
        let child = crate::chat::create(&mut state);
        state.chats.last_mut().unwrap().parent_chat = Some(chat.clone());
        let mut bots = serde_json::to_value(&state.bots).unwrap();
        bots["approvals"] = json!([{"id":"bot-browser-child","chat":child,"requester":child,"origin":"fixture","every_minutes":5,"room":true,"decision":"Pending","acknowledged":false}]);
        state.bots = serde_json::from_value(bots).unwrap();
    }
    let start = Instant::now();
    while b.get(&format!("/element/{toggle}/property/open")) != true {
        assert!(start.elapsed() < Duration::from_secs(8));
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(b.get(&format!("/element/{page_body}/name")), "body");
    assert_eq!(
        b.get(&format!("/element/{input}/property/value")),
        "Keep this unfinished draft"
    );
    b.post(&format!("/element/{request_toggle}/click"), json!({}));
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(b.get(&format!("/element/{toggle}/property/open")), false);
    b.post(&format!("/element/{request_toggle}/click"), json!({}));
    let frame = b.element("iframe.chat-transcript");
    b.post("/frame", json!({"id":{"element-6066-11e4-a52e-4f735466cecf":frame}}));
    let body = b.element("body");
    b.post("/frame", json!({"id":null}));
    let requests = b.element("iframe.chat-requests-frame");
    b.post("/frame", json!({"id":{"element-6066-11e4-a52e-4f735466cecf":requests}}));
    b.wait("Trust folder and open");
    b.wait("Bot request");
    let approval = b.element(".project-picker button[name=approve]");
    let approval_color = b.get(&format!("/element/{approval}/css/background-color"));
    assert!(
        approval_color == "rgb(181, 160, 255)" || approval_color == "rgba(181, 160, 255, 1)",
        "Approval must use the theme purple: {approval_color}"
    );
    assert_eq!(b.get(&format!("/element/{approval}/css/border-radius")), "0px");
    let previous_project = b.element(".project-picker > summary");
    b.post(&format!("/element/{previous_project}/click"), json!({}));
    {
        crate::projects::request(
            &mut state.lock().unwrap(),
            &chat,
            "/fixture/replacement",
            crate::projects::Requester::Agent { run: None },
        )
        .unwrap();
    }
    b.wait("/fixture/replacement");
    let replacement = b.element(".project-picker");
    assert_eq!(
        b.get(&format!("/element/{replacement}/property/open")),
        true,
        "A new request must not inherit the old collapsed state"
    );
    b.post("/frame", json!({"id":null}));
    b.post("/frame", json!({"id":{"element-6066-11e4-a52e-4f735466cecf":frame}}));
    assert_eq!(b.get(&format!("/element/{body}/name")), "body");
    {
        let mut state = state.lock().unwrap();
        state.runtime.runs[0].attempts[0].activity.push(crate::usage::Activity {
            id: "command-1".into(),
            kind: "command_execution".into(),
            text: "cargo test".into(),
            output: "Streaming output alpha".into(),
            status: "running".into(),
        });
    }
    b.wait("Streaming output alpha");
    {
        let mut state = state.lock().unwrap();
        state.runtime.runs[0].attempts[0].activity.push(crate::usage::Activity {
            id: "visible-message-1".into(),
            kind: "message".into(),
            text: "Cedar is checking inventory".into(),
            output: String::new(),
            status: "running".into(),
        });
    }
    b.wait("Cedar is checking inventory");
    assert!(
        !b.text(".run-activity").contains("Cedar is checking inventory"),
        "Chat messages must be inline, outside the collapsed tool log"
    );
    b.wait("Service streaming alpha");
    b.wait("printf service-output");
    {
        let mut state = state.lock().unwrap();
        let mut service = serde_json::to_value(&state.services[0]).unwrap();
        service["executions"][0]["output"] = json!("Service streaming alpha\nService streaming beta");
        state.services[0] = serde_json::from_value(service).unwrap();
    }
    b.wait("Service streaming beta");
    assert_eq!(
        b.get(&format!("/element/{body}/name")),
        "body",
        "Service output must update without replacing the transcript document"
    );
    let details = b.element(".run-activity > summary");
    b.post(&format!("/element/{details}/click"), json!({}));
    b.post("/frame", json!({"id":null}));
    b.post(&format!("/element/{input}/click"), json!({}));
    b.post("/frame", json!({"id":{"element-6066-11e4-a52e-4f735466cecf":frame}}));
    failed.store(true, Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(1600));
    {
        let mut state = state.lock().unwrap();
        let run = &mut state.runtime.runs[0];
        run.status = RunStatus::Completed;
        run.result = "Finished without another user message".into();
        run.attempts[0].activity.push(crate::usage::Activity {
            id: "workspace-diff".into(),
            kind: "file_change".into(),
            text: "1 file · +1 −1".into(),
            output: "--- a/demo.rs\n+++ b/demo.rs\n@@ -1 +1 @@\n-old\n+new".into(),
            status: "completed".into(),
        });
    }
    failed.store(false, Ordering::Relaxed);
    b.wait("Finished without another user message");
    let diff = b.element(".edit-diff > summary");
    b.post(&format!("/element/{diff}/click"), json!({}));
    assert_eq!(b.text(".diff-add"), "+new");
    assert_eq!(b.text(".diff-remove"), "-old");
    b.post("/frame", json!({"id":null}));
    b.post(&format!("/element/{input}/click"), json!({}));
    b.post("/frame", json!({"id":{"element-6066-11e4-a52e-4f735466cecf":frame}}));
    let details = b.element(".run-activity");
    assert_eq!(b.get(&format!("/element/{details}/property/open")), false);
    assert_eq!(
        b.get(&format!("/element/{body}/name")),
        "body",
        "The iframe must never navigate"
    );
    let article = b.element(".assistant-message");
    std::thread::sleep(Duration::from_millis(2200));
    assert_eq!(
        b.get(&format!("/element/{article}/name")),
        "article",
        "Unchanged polls must retain DOM nodes"
    );
    {
        let mut state = state.lock().unwrap();
        let run = &mut state.runtime.runs[0];
        run.status = RunStatus::Waiting;
        run.question = Some(question);
    }
    b.wait("Decision requested");
    let activity = b.element(".run-activity");
    assert_eq!(
        b.get(&format!("/element/{activity}/property/open")),
        false,
        "Collapsed activity must survive a changed transcript in both browser realms"
    );
    b.post("/frame", json!({"id":null}));
    b.post("/frame", json!({"id":{"element-6066-11e4-a52e-4f735466cecf":requests}}));
    b.wait("Which format?");
    assert!(b.text("body").contains("Plain text"));
    let answer = b.element("form");
    assert_eq!(b.get(&format!("/element/{answer}/attribute/target")), "_top");
    b.post("/frame", json!({"id":null}));
    assert_eq!(
        b.get(&format!("/element/{input}/property/value")),
        "Keep this unfinished draft"
    );
    assert_eq!(b.get("/element/active")["element-6066-11e4-a52e-4f735466cecf"], input);
    // Fifteen real form submissions through the WASM client and HTTP command;
    // deterministic worker results isolate browser costs from model latency.
    b.post("/url", json!({"url":format!("{server}/dm/{port_chat}")}));
    let port_page = b.element("body");
    let draft = b.element("textarea[data-enter-sends=true]");
    b.post(
        &format!("/element/{draft}/value"),
        json!({"text":"Keep this draft while denying a port"}),
    );
    let port_frame = b.element("iframe.chat-requests-frame");
    b.post(
        "/frame",
        json!({"id":{"element-6066-11e4-a52e-4f735466cecf":port_frame}}),
    );
    b.wait("Port access");
    let request = b.element(".port-request");
    let deny = b.element(".port-request button[name=revoke]");
    // Deny must work without the loopback checkbox. FormData alone omits
    // submitter values and would accidentally send an approval instead.
    reject_port.store(true, Ordering::Relaxed);
    b.post(&format!("/element/{deny}/click"), json!({}));
    assert_eq!(
        b.get(&format!("/element/{deny}/property/disabled")),
        true,
        "A port decision needs immediate disabled feedback"
    );
    assert_eq!(b.get(&format!("/element/{deny}/text")), "Denying…");
    std::thread::sleep(Duration::from_millis(1100));
    assert_eq!(
        b.get(&format!("/element/{deny}/property/disabled")),
        true,
        "A transcript poll must retain the pending form"
    );
    b.post(&format!("/element/{deny}/click"), json!({}));
    assert_eq!(
        port_posts.load(Ordering::Relaxed),
        1,
        "A repeated click must not send another decision"
    );
    b.wait("fixture port save failed");
    assert_eq!(
        b.get(&format!("/element/{deny}/property/disabled")),
        false,
        "A failed decision must be retryable"
    );
    assert_eq!(b.get(&format!("/element/{deny}/text")), "Deny");
    b.post(&format!("/element/{deny}/click"), json!({}));
    let start = Instant::now();
    loop {
        let requests = b.post(
            "/elements",
            json!({"using":"css selector","value":".port-request:not([hidden])"}),
        );
        if requests.as_array().unwrap().is_empty() {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "Denied port did not leave the chat prompt"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(port_posts.load(Ordering::Relaxed), 2);
    let _ = request;
    b.post("/frame", json!({"id":null}));
    assert_eq!(
        b.get(&format!("/element/{port_page}/name")),
        "body",
        "Port decisions must not navigate the page"
    );
    assert_eq!(
        b.get(&format!("/element/{draft}/property/value")),
        "Keep this draft while denying a port"
    );
    b.post("/url", json!({"url":format!("{server}/dm/{long_chat}")}));
    let page = b.element("body");
    let input = b.element("textarea[data-enter-sends=true]");
    let frame = b.element("iframe.chat-transcript");
    rejected.store(true, Ordering::Relaxed);
    b.post(
        &format!("/element/{input}/value"),
        json!({"text":"Prompt rejected\u{E007}"}),
    );
    b.wait("Could not save the chat");
    assert_eq!(b.get(&format!("/element/{input}/property/value")), "Prompt rejected");
    assert!(
        state
            .lock()
            .unwrap()
            .chats
            .iter()
            .find(|chat| chat.id == long_chat)
            .unwrap()
            .messages
            .is_empty()
    );
    rejected.store(false, Ordering::Relaxed);
    b.post(&format!("/element/{input}/clear"), json!({}));
    let mut first = None;
    let mut first_html = Value::Null;
    let mut timings = Vec::new();
    for turn in 1..=15 {
        let start = Instant::now();
        b.post(
            &format!("/element/{input}/value"),
            json!({"text":format!("Prompt {turn}\u{E007}")}),
        );
        b.post("/frame", json!({"id":{"element-6066-11e4-a52e-4f735466cecf":frame}}));
        b.wait(&format!("Response {turn}"));
        let scroller = b.element("html");
        let height = b
            .get(&format!("/element/{scroller}/property/scrollHeight"))
            .as_f64()
            .unwrap();
        let viewport = b
            .get(&format!("/element/{scroller}/property/clientHeight"))
            .as_f64()
            .unwrap();
        let top = b
            .get(&format!("/element/{scroller}/property/scrollTop"))
            .as_f64()
            .unwrap();
        assert!(
            height - viewport - top < 80.0,
            "Turn {turn} should follow the latest reply"
        );
        let current = b.element("article");
        if let Some(first) = &first {
            assert_eq!(
                &current,
                first,
                "Earlier messages changed at turn {turn}; before {first_html}, after {}",
                b.get(&format!("/element/{current}/property/outerHTML"))
            );
        } else {
            first_html = b.get(&format!("/element/{current}/property/outerHTML"));
            first = Some(current);
        }
        b.post("/frame", json!({"id":null}));
        assert_eq!(
            b.get(&format!("/element/{page}/name")),
            "body",
            "Sending must not navigate the page"
        );
        assert_eq!(b.get(&format!("/element/{input}/property/value")), "");
        timings.push(start.elapsed());
    }
    assert_eq!(
        state
            .lock()
            .unwrap()
            .chats
            .iter()
            .find(|chat| chat.id == long_chat)
            .unwrap()
            .messages
            .len(),
        15
    );
    b.post("/frame", json!({"id":{"element-6066-11e4-a52e-4f735466cecf":frame}}));
    let scroller = b.element("html");
    let bottom_before = b
        .get(&format!("/element/{scroller}/property/scrollTop"))
        .as_f64()
        .unwrap();
    b.post("/actions",json!({"actions":[{"type":"wheel","id":"history-scroll","actions":[{"type":"scroll","x":0,"y":0,"deltaX":0,"deltaY":-1200,"duration":100,"origin":{"element-6066-11e4-a52e-4f735466cecf":scroller}}]}]}));
    std::thread::sleep(Duration::from_millis(500));
    let top = b
        .get(&format!("/element/{scroller}/property/scrollTop"))
        .as_f64()
        .unwrap();
    assert!(
        top < bottom_before - 400.0,
        "The wheel must actually scroll the transcript: {bottom_before} → {top}"
    );
    {
        let mut state = state.lock().unwrap();
        let run = state
            .runtime
            .runs
            .iter_mut()
            .rev()
            .find(|run| run.chat_id.as_deref() == Some(&long_chat))
            .unwrap();
        run.result.push_str("\n\nTail arrived while reading history.");
    }
    b.wait("Tail arrived while reading history.");
    let after = b
        .get(&format!("/element/{scroller}/property/scrollTop"))
        .as_f64()
        .unwrap();
    assert!(
        (after - top).abs() < 20.0,
        "Reading history moved from {top} to {after}"
    );
    b.post("/actions",json!({"actions":[{"type":"wheel","id":"history-scroll","actions":[{"type":"scroll","x":0,"y":0,"deltaX":0,"deltaY":1000000,"duration":100,"origin":{"element-6066-11e4-a52e-4f735466cecf":scroller}}]}]}));
    std::thread::sleep(Duration::from_millis(500));
    {
        let mut state = state.lock().unwrap();
        let run = state
            .runtime
            .runs
            .iter_mut()
            .rev()
            .find(|run| run.chat_id.as_deref() == Some(&long_chat))
            .unwrap();
        run.result.push_str(&format!(
            "\n\n{}\nFollowing resumed.",
            "An additional streamed paragraph.\n\n".repeat(20)
        ));
    }
    b.wait("Following resumed.");
    let height = b
        .get(&format!("/element/{scroller}/property/scrollHeight"))
        .as_f64()
        .unwrap();
    let viewport = b
        .get(&format!("/element/{scroller}/property/clientHeight"))
        .as_f64()
        .unwrap();
    let top = b
        .get(&format!("/element/{scroller}/property/scrollTop"))
        .as_f64()
        .unwrap();
    assert!(
        height - viewport - top < 80.0,
        "Scrolling back to the end must re-enable following"
    );
    b.post("/frame", json!({"id":null}));
    timings.sort();
    println!(
        "{}: 15 turns, median {:?}, maximum {:?}",
        if chrome { "Chrome" } else { "Firefox" },
        timings[7],
        timings[14]
    );
    assert!(
        timings[14] < Duration::from_secs(5),
        "Local fixture responses should stay responsive"
    );
}

#[test]
fn asynchronous_send_commits_before_ack_and_preserves_native_navigation() {
    let mut state = State::default();
    let id = chat::create(&mut state);
    let fields = crate::fields("message=hello&composition=1&lens=research");
    let before = serde_json::to_vec(&state).unwrap();
    let response = send_message(
        &mut state,
        &id,
        "engineering",
        "Accept: application/json",
        &fields,
        |_: &mut crate::State| Err(std::io::Error::other("disk full")),
    )
    .into_bytes();
    assert_eq!(serde_json::to_vec(&state).unwrap(), before);
    assert!(
        String::from_utf8(response)
            .unwrap()
            .contains("\"error\":\"Could not save the chat")
    );
    let response = send_message(
        &mut state,
        &id,
        "engineering",
        "Accept: application/json",
        &fields,
        |_: &mut crate::State| Ok(()),
    )
    .into_bytes();
    let response = String::from_utf8(response).unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK"));
    assert!(!response.contains("Location:"));
    assert!(response.contains("application/json"));
    assert_eq!(state.chats[0].messages.len(), 1);
    let response = send_message(
        &mut state,
        &id,
        "engineering",
        "",
        &crate::fields("message=%2Fopen"),
        |_: &mut crate::State| panic!("Picker navigation must not save"),
    )
    .into_bytes();
    assert!(
        String::from_utf8(response)
            .unwrap()
            .to_ascii_lowercase()
            .contains(&format!("location: /dm/{id}/project"))
    );
    let response = send_message(
        &mut state,
        &id,
        "engineering",
        "",
        &crate::fields("message=%2Fcancel"),
        |_: &mut crate::State| Ok(()),
    )
    .into_bytes();
    assert!(
        String::from_utf8(response)
            .unwrap()
            .starts_with("HTTP/1.1 303 See Other")
    );
}
#[test]
fn long_form_messages_checkpoint_completely_or_restore_the_draft() {
    let text = format!("{} END", "🦊".repeat(control_context::limits::CHAT_MESSAGE_CHARS - 4));
    let encoded = format!(
        "message={}%20END",
        "%F0%9F%A6%8A".repeat(control_context::limits::CHAT_MESSAGE_CHARS - 4)
    );
    let fields = crate::fields(&encoded);
    for header in ["", "Accept: application/json\r\n"] {
        let mut state = State::default();
        let id = chat::create(&mut state);
        let response = send_message(&mut state, &id, "none", header, &fields, |saved: &mut crate::State| {
            let restored: State = serde_json::from_slice(&serde_json::to_vec(saved)?).unwrap();
            assert_eq!(restored.chats[0].messages[0].text, text);
            assert_eq!(restored.runtime.runs[0].objective.as_str(), text);
            Ok(())
        })
        .into_bytes();
        assert!(String::from_utf8(response).unwrap().starts_with(if header.is_empty() {
            "HTTP/1.1 303"
        } else {
            "HTTP/1.1 200"
        }));
        let before = serde_json::to_vec(&state).unwrap();
        let response = send_message(&mut state, &id, "none", header, &fields, |_: &mut crate::State| {
            Err(std::io::Error::other("fixture disk full"))
        })
        .into_bytes();
        let response = String::from_utf8(response).unwrap();
        assert!(response.starts_with("HTTP/1.1 400"));
        if header.is_empty() {
            assert!(response.contains(&text));
        }
        assert_eq!(serde_json::to_vec(&state).unwrap(), before);
    }
}

#[test]
fn failed_design_answer_checkpoint_restores_question_and_does_not_resume() {
    let (mut state, id) = crate::design::tests::paused();
    let before = serde_json::to_vec(&state).unwrap();
    assert!(
        change_with_save(
            &mut state,
            "control_chat_send",
            &json!({"id":id,"message":"2"}),
            |_: &mut crate::State| { Err(std::io::Error::other("disk full")) }
        )
        .is_err()
    );
    assert_eq!(serde_json::to_vec(&state).unwrap(), before);
    assert!(
        change_with_save(
            &mut state,
            "control_chat_send",
            &json!({"id":id,"message":"2"}),
            |_: &mut crate::State| Ok(())
        )
        .is_ok()
    );
    assert_eq!(state.runtime.runs[0].status, RunStatus::Continued);
    assert_eq!(state.runtime.runs.len(), 2);
}
#[test]
fn first_message_wake_belongs_to_the_staged_save() {
    let store = crate::Store::new(State::default());
    let staged = store
        .staged_with(
            |state, stage| handle_with(state, stage, "POST", "/dms", "none", "", b"message=hello"),
            crate::store::scripted::durable,
        )
        .unwrap();
    let mut woke = false;
    let response = staged.wait_with(|| woke = true).unwrap().unwrap().into_bytes();
    assert!(response.starts_with(b"HTTP/1.1 303"));
    assert!(woke);
}

#[test]
fn rejected_first_message_creates_no_chat_and_keeps_the_escaped_draft() {
    let mut state = State::default();
    let response = handle(
        &mut state,
        "POST",
        "/dms",
        "none",
        "",
        b"message=%2Fanswer+%3Cb%3Edraft",
    )
    .unwrap()
    .into_bytes();
    let response = String::from_utf8(response).unwrap();
    assert!(state.chats.is_empty() && state.runtime.runs.is_empty());
    assert!(response.starts_with("HTTP/1.1 400 Bad Request\r\n"));
    assert!(response.contains("role='alert'>Use /answer"));
    assert!(response.contains("/answer &lt;b&gt;draft</textarea>") && !response.contains("<b>draft"));
}
#[test]
fn failed_cancel_checkpoint_restores_existing_run_and_conversation() {
    for status in ["queued", "running"] {
        let mut state = State::default();
        let id = chat::create(&mut state);
        chat::send(&mut state, &id, "Keep my work", "test").unwrap();
        state.runtime.runs[0].status = RunStatus::named(status);
        state.runtime.runs[0].result = "Existing progress".into();
        let before = serde_json::to_vec(&state).unwrap();
        assert!(
            change_with_save(
                &mut state,
                "control_chat_send",
                &json!({"id":id,"message":"/cancel"}),
                |_: &mut crate::State| Err(std::io::Error::other("disk full"))
            )
            .is_err()
        );
        assert_eq!(serde_json::to_vec(&state).unwrap(), before);
    }
}
#[test]
fn failed_chat_checkpoint_rolls_back_message_and_run() {
    let mut state = State::default();
    let id = chat::create(&mut state);
    let error = change_with_save(
        &mut state,
        "control_chat_send",
        &json!({"id":id,"message":"Test request"}),
        |_: &mut crate::State| Err(std::io::Error::other("disk full")),
    );
    assert!(error.is_err());
    assert!(state.runtime.runs.is_empty());
    assert!(state.chats[0].messages.is_empty());
    assert_eq!(state.chats[0].revision, 0);
    assert!(
        change_with_save(
            &mut state,
            "control_chat_send",
            &json!({"id":id,"message":"Test request"}),
            |_: &mut crate::State| Ok(())
        )
        .is_ok()
    );
    assert_eq!(state.runtime.runs.len(), 1);
}
#[test]
fn failed_mode_change_does_not_persist_mode_or_new_source_work() {
    let mut state = State::default();
    let id = chat::create(&mut state);
    let before = serde_json::to_vec(&state).unwrap();
    assert!(
        change_with_save(
            &mut state,
            "control_chat_send",
            &json!({"id":id,"mode":"improve","message":"Discuss a simpler UI"}),
            |_: &mut crate::State| Err(std::io::Error::other("disk full"))
        )
        .is_err()
    );
    assert_eq!(serde_json::to_vec(&state).unwrap(), before);
}
#[test]
fn mcp_negotiation_catalog_and_unknown_methods() {
    let mut state = State::default();
    let init = rpc(
        &mut state,
        &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}),
    );
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    let catalogue = rpc(&mut state, &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}));
    let tools = catalogue["result"]["tools"].as_array().unwrap();
    let names: std::collections::BTreeSet<_> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(names.len(), tools.len(), "MCP tools must have unique names");
    for expected in [
        "control_chat_create",
        "control_room_read",
        "control_project_request",
        "control_github_open_pr",
    ] {
        assert!(names.contains(expected));
    }
    assert_eq!(
        rpc(&mut state, &json!({"jsonrpc":"2.0","id":3,"method":"unknown"}))["error"]["code"],
        -32601
    );
}
#[test]
fn room_checkpoint_failure_rolls_back_and_invalid_membership_creates_nothing() {
    let mut state = State::default();
    assert!(
        change_with_save(
            &mut state,
            "control_room_post",
            &json!({"room":"research","message":"A finding"}),
            |_: &mut crate::State| Err(std::io::Error::other("disk full"))
        )
        .is_err()
    );
    assert!(state.collective.posts.is_empty());
    assert!(
        change_with_save(
            &mut state,
            "control_chat_create",
            &json!({"room":"../../private"}),
            |_: &mut crate::State| Ok(())
        )
        .is_err()
    );
    assert!(state.chats.is_empty());
    let chat = change_with_save(
        &mut state,
        "control_chat_create",
        &json!({"room":"research"}),
        |_: &mut crate::State| Ok(()),
    )
    .unwrap();
    assert_eq!(chat["room"], format!("research/{}", chat["id"].as_str().unwrap()));
    assert!(
        crate::rooms::read(&state, chat["room"].as_str().unwrap())["chats"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == chat["id"])
    );
}
/// Pins the operator endpoint's envelopes, including malformed input, so the
/// shared protocol module keeps each reply byte for byte.
#[test]
fn operator_mcp_envelopes_are_pinned() {
    let mut state = State::default();
    let version = env!("CARGO_PKG_VERSION");
    for (request, expected) in [
        (
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}),
            json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26","capabilities":{"tools":{}},"serverInfo":{"name":"control","version":version}}}),
        ),
        (
            json!({"jsonrpc":"2.0","id":"a","method":"initialize","params":{"protocolVersion":"1999-01-01"}}),
            json!({"jsonrpc":"2.0","id":"a","result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"control","version":version}}}),
        ),
        (
            json!({"jsonrpc":"2.0","id":2,"method":"ping"}),
            json!({"jsonrpc":"2.0","id":2,"result":{}}),
        ),
        (
            json!({"jsonrpc":"2.0","id":null,"method":"ping"}),
            json!({"jsonrpc":"2.0","id":null,"result":{}}),
        ),
        (
            json!({"jsonrpc":"1.0","id":3,"method":"ping"}),
            json!({"jsonrpc":"2.0","id":3,"error":{"code":-32600,"message":"Invalid request."}}),
        ),
        (
            json!({"id":4,"method":"ping"}),
            json!({"jsonrpc":"2.0","id":4,"error":{"code":-32600,"message":"Invalid request."}}),
        ),
        (
            json!([{"jsonrpc":"2.0","id":5,"method":"ping"}]),
            json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"Invalid request."}}),
        ),
        (
            json!({"jsonrpc":"2.0","id":6,"method":"resources/list"}),
            json!({"jsonrpc":"2.0","id":6,"error":{"code":-32601,"message":"Method not found."}}),
        ),
        (
            json!({"jsonrpc":"2.0","id":7}),
            json!({"jsonrpc":"2.0","id":7,"error":{"code":-32601,"message":"Method not found."}}),
        ),
        (
            json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"control_packages_search","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":8,"result":{"content":[{"type":"text","text":"Package tools are served by the HTTP MCP endpoint."}],"isError":true}}),
        ),
        (
            json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"control_chats_list","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":9,"result":{"content":[{"type":"text","text":"[]"}],"structuredContent":{"data":[]},"isError":false}}),
        ),
    ] {
        assert_eq!(rpc(&mut state, &request), expected, "{request}");
    }
    let listed = rpc(&mut state, &json!({"jsonrpc":"2.0","id":10,"method":"tools/list"}));
    assert_eq!(
        listed,
        json!({"jsonrpc":"2.0","id":10,"result":{"tools":crate::tool_registry::http_definitions()}})
    );
}

/// Every header of the chat routes' three response kinds (a redirect, a plain
/// refusal and a page that loads the client), so a change to how they respond
/// cannot move a byte. Bodies pass through unchanged; the two short ones are
/// pinned too.
#[test]
fn chat_route_response_bytes_are_pinned() {
    const SECURITY: &str = "Cache-Control: no-store\r\nConnection: close\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: same-origin\r\n";
    const EMBEDDED: &str = "Content-Security-Policy: default-src 'self'; script-src 'none'; connect-src 'self'; style-src 'self'; form-action 'self'; frame-ancestors 'self'; base-uri 'none'\r\n";
    const CHAT: &str = "Content-Security-Policy: default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self'; style-src 'self'; frame-src 'none'; form-action 'self'; frame-ancestors 'self'; base-uri 'none'\r\n";
    let mut state = State::default();
    let mut get = |target: &str| {
        let response = handle(&mut state, "GET", target, "none", "", &[])
            .unwrap_or_else(|| panic!("{target}"))
            .into_bytes();
        String::from_utf8(response).unwrap()
    };
    assert_eq!(
        get("/?view=evolution"),
        format!(
            "HTTP/1.1 303 See Other\r\nContent-Type: text/plain\r\nContent-Length: 0\r\n{SECURITY}{EMBEDDED}location: /dms?improve=1\r\n\r\n"
        )
    );
    assert_eq!(
        get("/dm/..."),
        format!(
            "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: 15\r\n{SECURITY}{EMBEDDED}\r\nChat not found."
        )
    );
    let page = get("/dms?new=1");
    let (head, body) = page.split_once("\r\n\r\n").unwrap();
    assert!(body.contains("/tool-window/chat-bootstrap.js"));
    assert_eq!(
        head,
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n{SECURITY}{}",
            body.len(),
            CHAT.trim_end()
        )
    );
}

/// A send or a genes change to a chat whose actor may not run a task, or to
/// no chat, is refused before anything is staged or saved and changes
/// nothing: the web send (form and composer), the genes form and the agent
/// tools' send. These no longer build the chat's detail, whose own check
/// (the chat exists, its actor may run a task) the change itself makes.
#[test]
fn refused_chat_writes_stage_and_save_nothing() {
    let mut state = State::default();
    let ids: Vec<String> = (0..3).map(|_| chat::create(&mut state)).collect();
    state.chats[0].actor = crate::identity::Actor::Unknown;
    state.chats[1].actor = crate::identity::Actor::Discord {
        user_id: "5".parse().unwrap(),
        channel_id: "6".parse().unwrap(),
    };
    state.chats[2].actor = chat::discord_actor("d-7-8").unwrap();
    let store = crate::Store::new(state);
    let before = store.read(|state| serde_json::to_vec(state).unwrap()).unwrap();
    for id in ids.iter().map(String::as_str).chain(["c-100-9"]) {
        for header in ["", "Accept: application/json"] {
            for message in ["Not allowed", "/improve on", "/model"] {
                let fields = std::collections::HashMap::from([("message".to_owned(), message.to_owned())]);
                let committed = send_commit(
                    &store,
                    id,
                    header,
                    None,
                    &fields,
                    |_, _| panic!("a refused send stages no save"),
                    || panic!("a refused send wakes no worker"),
                );
                assert!(
                    matches!(committed, Ok(crate::store::Commit::Refused(..))),
                    "{id} {message}"
                );
            }
        }
        store
            .write(|state| {
                let none = std::collections::HashMap::from([("lens".to_owned(), "none".to_owned())]);
                assert!(
                    change_lenses(state, id, &none, |_: &mut crate::State| panic!(
                        "a refused change saves nothing"
                    ))
                    .is_err()
                );
                for message in ["Not allowed", "/model", "/cancel"] {
                    let arguments = json!({"id":id,"message":message});
                    assert!(
                        send_with_tail(state, &arguments, |_: &mut crate::State| panic!(
                            "a refused send saves nothing"
                        ))
                        .is_err()
                    );
                }
            })
            .unwrap();
    }
    assert!(store.read(|state| serde_json::to_vec(state).unwrap()).unwrap() == before);
}

#[test]
fn post_dm_messages_persists_queue_mode_checkbox_and_queues_behind_running_turn() {
    let mut state = State::default();
    let id = chat::create(&mut state);
    chat::send(&mut state, &id, "Active task", "test").unwrap();
    state.runtime.runs[0].status = crate::runtime::RunStatus::Running;
    assert!(!state.chats[0].queue_mode);

    // Checking the Queue box enables queue_mode and queues cleanly as Steering behind the running turn.
    let checked = std::collections::HashMap::from([
        ("message".to_owned(), "Follow up while running".to_owned()),
        ("queue_mode_present".to_owned(), "1".to_owned()),
        ("queue_mode".to_owned(), "1".to_owned()),
    ]);
    let reply = send_message(&mut state, &id, "none", "", &checked, |_: &mut State| Ok(()));
    assert!(String::from_utf8_lossy(&reply.into_bytes()).starts_with("HTTP/1.1 303"));
    assert!(state.chats[0].queue_mode);
    assert_eq!(state.runtime.runs[0].status, crate::runtime::RunStatus::Running);
    assert_eq!(state.runtime.runs[1].kind, crate::runtime::RunKind::Steering);
    assert_eq!(state.runtime.runs[1].status, crate::runtime::RunStatus::Queued);

    // Submitting without queue_mode_present preserves the persisted queue_mode = true.
    let legacy = std::collections::HashMap::from([("message".to_owned(), "Second follow up".to_owned())]);
    let reply = send_message(&mut state, &id, "none", "", &legacy, |_: &mut State| Ok(()));
    assert!(String::from_utf8_lossy(&reply.into_bytes()).starts_with("HTTP/1.1 303"));
    assert!(state.chats[0].queue_mode);
    assert_eq!(state.runtime.runs[2].kind, crate::runtime::RunKind::Steering);

    // Unchecking the Queue box (queue_mode_present=1 without queue_mode) persists queue_mode = false.
    let unchecked = std::collections::HashMap::from([
        ("message".to_owned(), "Regular follow up".to_owned()),
        ("queue_mode_present".to_owned(), "1".to_owned()),
    ]);
    let reply = send_message(&mut state, &id, "none", "", &unchecked, |_: &mut State| Ok(()));
    assert!(String::from_utf8_lossy(&reply.into_bytes()).starts_with("HTTP/1.1 303"));
    assert!(!state.chats[0].queue_mode);
    assert_eq!(state.runtime.runs[3].kind, crate::runtime::RunKind::Chat);
}
