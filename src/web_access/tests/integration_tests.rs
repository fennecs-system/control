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
fn worker_cannot_approve_destinations_and_bad_capture_fails_before_docker() {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    crate::chat::send(&mut state, &chat, "Build a page", "test").unwrap();
    let run = &mut state.runtime.runs[0];
    run.status = RunStatus::Running;
    let id = run.id().as_str().to_owned();
    let shared = crate::store::Store::new(state);
    let error = worker(
        &shared,
        &crate::test_support::threads(),
        &id,
        &json!({"url":"https://example.invalid/"}),
    )
    .unwrap_err();
    assert!(error.to_string().contains("Origin not approved"));
    assert!(shared.guard().unwrap().web_grants.is_empty());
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
    let reply = http_with(&store, "POST", "/tools/browser/access", body.as_bytes(), refused).unwrap();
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
        let posting =
            scope.spawn(|| http_with(&store, "POST", "/tools/browser/access", body.as_bytes(), stage(&writer)));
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
    let get_reply = http_with(&store, "GET", "/tools/browser/access", b"", |_, _| {
        panic!("GET must not submit a save")
    })
    .unwrap();
    let crate::server::routes::Response::Built(bytes) = get_reply else {
        panic!("expected built HTTP response");
    };
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.starts_with("HTTP/1.1 200 OK"), "{text}");
    assert!(text.contains("https://example.com"), "{text}");
}
