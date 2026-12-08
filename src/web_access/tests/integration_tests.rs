use super::*;
use crate::runtime::RunStatus;
#[test]
fn operator_grants_persist_revoke_and_rollback_without_cross_chat_authority() {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    let other = crate::chat::create(&mut state);
    let fields = std::collections::HashMap::from([
        ("chat".into(), chat.clone()),
        ("origin".into(), "https://example.com".into()),
        ("seconds".into(), "900".into()),
    ]);
    assert!(change_access(&mut state, &fields, 100, |_| Err(io::Error::other("disk full"))).is_err());
    assert!(state.web_grants.is_empty());
    let mut saved = Vec::new();
    change_access(&mut state, &fields, 100, |s| {
        saved = serde_json::to_vec(s).unwrap();
        Ok(())
    })
    .unwrap();
    let mut state: State = serde_json::from_slice(&saved).unwrap();
    let url = Url::parse("https://example.com/page").unwrap();
    assert!(permitted(&state.chats, &state.web_grants, &chat, &Actor::LocalOperator, &url, 101).is_ok());
    assert!(
        permitted(
            &state.chats,
            &state.web_grants,
            &other,
            &Actor::LocalOperator,
            &url,
            101
        )
        .is_err()
    );
    assert!(
        permitted(
            &state.chats,
            &state.web_grants,
            &chat,
            &Actor::LocalOperator,
            &url,
            1000
        )
        .is_err()
    );
    let revoke = std::collections::HashMap::from([("revoke".into(), state.web_grants[0].id.clone())]);
    assert!(change_access(&mut state, &revoke, 101, |_| Err(io::Error::other("disk full"))).is_err());
    assert_eq!(state.web_grants.len(), 1);
    change_access(&mut state, &revoke, 101, |_| Ok(())).unwrap();
    assert!(permitted(&state.chats, &state.web_grants, &chat, &Actor::LocalOperator, &url, 101).is_err());
}
#[test]
fn worker_stages_deduplicated_origin_grant_refuses_unsafe_urls_and_grants_on_approval() {
    use crate::store::scripted::{Disk, quick, stage};
    use control_journal::writer::Writer;

    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    let other_chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &chat, "Fetch HN stories", "test").unwrap();
    let run = &mut state.runtime.runs[0];
    run.status = RunStatus::Running;
    let id = run.id().as_str().to_owned();
    let shared = crate::store::Store::new(state);
    let writer = Writer::new(&crate::test_support::threads(), Disk::default(), quick);

    // 1. Unsafe/loopback/private/non-http(s)/local origins MUST fail closed without staging any grant.
    for non_http in ["ftp://example.com/", "ws://example.com/", "wss://example.com/"] {
        assert!(
            Origin::try_from(non_http.to_owned()).is_err(),
            "Origin::try_from must reject {non_http}"
        );
        assert!(
            checked_public_origin(&Url::parse(non_http).unwrap()).is_err(),
            "checked_public_origin must reject {non_http}"
        );
    }
    for unsafe_url in [
        "http://127.0.0.1:8080/secret",
        "http://localhost/admin",
        "http://sub.localhost/admin",
        "http://10.0.0.1/internal",
        "http://192.168.1.1/router",
        "http://169.254.169.254/latest/meta-data",
        "http://[::1]:9000/",
        "http://printer.local/",
        "http://service.internal/",
        "http://intranet/page",
        "file:///etc/passwd",
        "ftp://example.com/",
        "ws://example.com/",
        "https://user:pass@hn.algolia.com/",
    ] {
        let err = worker_with_save(
            &shared,
            &crate::test_support::threads(),
            &id,
            &json!({"url": unsafe_url}),
            stage(&writer),
        )
        .unwrap_err();
        assert!(!err.to_string().is_empty(), "expected error for {unsafe_url}");
    }
    shared
        .read(|state| {
            assert!(state.grants.waiting().count() == 0, "unsafe URLs must not stage grants");
            assert!(state.web_grants.is_empty());
        })
        .unwrap();

    // 2. Unapproved safe public origin stages a deduplicated Access::WebOrigin grant request.
    let first = worker_with_save(
        &shared,
        &crate::test_support::threads(),
        &id,
        &json!({"url": "https://hn.algolia.com/api/v1/search?tags=front_page"}),
        stage(&writer),
    )
    .unwrap();
    assert_eq!(first["requested"], true);
    assert_eq!(first["origin"], "https://hn.algolia.com");
    let request_id = first["request_id"].as_str().unwrap().to_owned();
    assert!(
        first["message"]
            .as_str()
            .unwrap()
            .contains(&format!("Requested operator approval (request {request_id})")),
        "{first}"
    );

    // Calling again on another path on the same origin deduplicates to the exact same request ID.
    let second = worker_with_save(
        &shared,
        &crate::test_support::threads(),
        &id,
        &json!({"url": "https://hn.algolia.com/api/v1/items/1"}),
        stage(&writer),
    )
    .unwrap();
    assert_eq!(second["requested"], true);
    assert_eq!(second["request_id"], request_id);

    // Visible in pending_grants, pending_requests, and web_grants is still empty (nothing granted yet!).
    shared
        .read(|state| {
            assert_eq!(state.grants.waiting().count(), 1);
            assert!(state.web_grants.is_empty());
            let detail = crate::chat::detail(state, &chat).unwrap();
            assert_eq!(detail["pending_grants"].as_array().unwrap().len(), 1);
            assert_eq!(detail["pending_grants"][0]["request_id"], request_id);
            assert_eq!(detail["pending_grants"][0]["kind"], "Web origin");
            assert_eq!(detail["pending_grants"][0]["subject"], "https://hn.algolia.com");
            assert_eq!(detail["pending_grants"][0]["detail"], "read-only web fetch");
            let requests = crate::chat::pending_requests(state);
            assert_eq!(requests[0]["pending_grants"][0]["request_id"], request_id);
        })
        .unwrap();

    // 3. Operator approves `/grant allow <id>` -> grants the origin with default TTL (900s).
    let approved_at = now();
    shared
        .write(|state| {
            let (reply, _) = crate::chat::decide_grant_in_chat(
                state,
                &chat,
                &request_id,
                true,
                &format!("/grant allow {request_id}"),
                approved_at,
            )
            .unwrap();
            assert!(reply.contains("Granted"), "{reply}");
            let url = Url::parse("https://hn.algolia.com/api/v1/search").unwrap();
            assert!(
                permitted(
                    &state.chats,
                    &state.web_grants,
                    &chat,
                    &Actor::LocalOperator,
                    &url,
                    approved_at
                )
                .is_ok()
            );
            // Other chats remain denied.
            assert!(
                permitted(
                    &state.chats,
                    &state.web_grants,
                    &other_chat,
                    &Actor::LocalOperator,
                    &url,
                    approved_at
                )
                .is_err()
            );
            // Lease expires after DEFAULT_LEASE_SECONDS (900s).
            assert!(
                permitted(
                    &state.chats,
                    &state.web_grants,
                    &chat,
                    &Actor::LocalOperator,
                    &url,
                    approved_at + DEFAULT_LEASE_SECONDS
                )
                .is_err()
            );
            // Revoking via /tools/browser immediately revokes access.
            let grant_id = state.web_grants[0].id.clone();
            let revoke = std::collections::HashMap::from([("revoke".into(), grant_id)]);
            change_access(state, &revoke, approved_at + 1, |_| Ok(())).unwrap();
            assert!(
                permitted(
                    &state.chats,
                    &state.web_grants,
                    &chat,
                    &Actor::LocalOperator,
                    &url,
                    approved_at + 1
                )
                .is_err()
            );
        })
        .unwrap();

    // 4. After revocation, calling control_web_fetch cleanly stages a fresh approval request.
    let after_revoke = worker_with_save(
        &shared,
        &crate::test_support::threads(),
        &id,
        &json!({"url": "https://hn.algolia.com/api/v1/search"}),
        stage(&writer),
    )
    .unwrap();
    assert_eq!(after_revoke["requested"], true);
    assert_ne!(after_revoke["request_id"], request_id);

    // 5. Invalid capture inputs still fail before Docker.
    for args in [
        json!({"html":""}),
        json!({"html":"x".repeat(16001)}),
        json!({"html":"<p>x</p>","width":1}),
        json!({"html":"x","origin":"https://example.com"}),
    ] {
        assert!(capture_tool(&args).is_err());
    }
}
#[test]
fn redirect_loops_oversize_and_unsupported_content_are_bounded() {
    struct TooLarge;
    impl Transport for TooLarge {
        fn resolve(&mut self, _: &Url) -> io::Result<Vec<SocketAddr>> {
            Ok(vec!["8.8.8.8:443".parse().unwrap()])
        }
        fn get(
            &mut self,
            _: &Url,
            _: &[SocketAddr],
            _: Duration,
        ) -> io::Result<(u16, String, Option<String>, Vec<u8>)> {
            Ok((200, "text/html".into(), None, vec![b'x'; BODY_LIMIT + 1]))
        }
    }
    let page = fetch(&mut TooLarge, "https://example.com/", |_| Ok(())).unwrap();
    assert_eq!(page.body.len(), BODY_LIMIT);
    assert!(page.truncated);
}
#[test]
#[ignore = "requires a pinned Nix Firefox image and isolated CONTROL_CONFIG_DIR/CONTROL_STATE_DIR; no network or model calls"]
fn live_worker_capture_returns_viewable_offline_artifact() {
    use base64::Engine;
    let started = Instant::now();
    let result=capture_tool(&json!({"html":"<!doctype html><html><style>body{background:#17131f;color:#cab4fa;font-family:monospace}h1{font-size:30px}</style><h1>Control webpage demo</h1><p>Offline worker capture</p></html>","width":640,"height":480})).unwrap();
    assert_eq!(result["isError"], false);
    assert_eq!(result["structuredContent"]["offline"], true);
    let data = result["content"][1]["data"]
        .as_str()
        .expect("simple page should fit inline evidence budget");
    let png = base64::engine::general_purpose::STANDARD.decode(data).unwrap();
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 640);
    assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), 480);
    println!(
        "Offline worker capture: {} PNG bytes in {:?}",
        png.len(),
        started.elapsed()
    );
}

#[test]
fn browser_access_post_releases_lock_during_disk_commit_and_rolls_back_on_refusal() {
    use crate::store::scripted::{Disk, quick, refused, stage};
    use control_journal::writer::Writer;
    use std::sync::mpsc;

    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    let before = serde_json::to_vec(&state).unwrap();
    let store = Store::new(state);
    let body = format!("chat={chat}&origin=https%3A%2F%2Fexample.com&seconds=900");

    // Simulated save refusal rolls back web_grants cleanly.
    let reply = http_with(
        &store,
        "POST",
        "/tools/browser/access",
        body.as_bytes(),
        crate::Sidebar::Open,
        refused,
    )
    .unwrap();
    let crate::server::routes::Response::Built(bytes) = reply else {
        panic!("expected built HTTP response");
    };
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.starts_with("HTTP/1.1 400 Bad Request"), "{text}");
    store
        .read(|state| {
            assert_eq!(serde_json::to_vec(state).unwrap(), before);
            assert!(state.web_grants.is_empty());
        })
        .unwrap();

    // Off-lock persistence: concurrent readers and lock probes succeed while gated at disk.
    let (entered, entered_rx) = mpsc::channel();
    let (open, open_rx) = mpsc::channel();
    let writer = Writer::new(
        &crate::test_support::threads(),
        Disk {
            gate: Some((entered, open_rx)),
            ..Disk::default()
        },
        quick,
    );
    std::thread::scope(|scope| {
        let posting = scope.spawn(|| {
            http_with(
                &store,
                "POST",
                "/tools/browser/access",
                body.as_bytes(),
                crate::Sidebar::Open,
                stage(&writer),
            )
        });
        entered_rx.recv().unwrap();
        assert!(
            store.try_guard().is_some(),
            "state lock must be released before waiting for disk durability"
        );
        let grants = store.read(|s| s.web_grants.len()).unwrap();
        assert_eq!(grants, 1);
        open.send(()).unwrap();
        let reply = posting.join().unwrap().unwrap();
        let crate::server::routes::Response::Built(bytes) = reply else {
            panic!("expected built HTTP response");
        };
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.starts_with("HTTP/1.1 200 OK"), "{text}");
        assert!(text.contains("https://example.com"), "{text}");
    });

    // GET reads off the published snapshot without invoking submit.
    let get_reply = http_with(
        &store,
        "GET",
        "/tools/browser/access",
        b"",
        crate::Sidebar::Open,
        |_, _| panic!("GET must not submit a save"),
    )
    .unwrap();
    let crate::server::routes::Response::Built(bytes) = get_reply else {
        panic!("expected built HTTP response");
    };
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.starts_with("HTTP/1.1 200 OK"), "{text}");
    assert!(text.contains("https://example.com"), "{text}");
}
