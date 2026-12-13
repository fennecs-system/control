//! Reads served from a published snapshot (`Store::read`): views run outside
//! the state lock, so they neither wait for one another nor hold up a
//! writer; a snapshot keeps showing the state it was published from, holds
//! whole changes only, and carries the mark of the newest change it can
//! show; a request that wrote reads its write.
use super::*;
use crate::store::Commit;
use crate::store::scripted::{Disk, quick, stage};
use control_journal::writer::Writer;
use std::collections::HashMap;
use std::sync::mpsc;
use std::time::Duration;

fn with_chat() -> (Store, String) {
    let mut state = State::default();
    let id = chat::create(&mut state);
    (Store::new(state), id)
}
fn title(store: &Store) -> String {
    store.read(|state| state.chats[0].title.clone()).unwrap()
}
/// Runs `view` on another thread and parks it there, mid-view, until the
/// returned sender is used (or dropped).
fn parked<'scope, T: Send + 'scope>(
    scope: &'scope std::thread::Scope<'scope, '_>,
    store: &'scope Store,
    view: impl FnOnce(&State) -> T + Send + 'scope,
) -> (
    mpsc::Sender<()>,
    std::thread::ScopedJoinHandle<'scope, (T, crate::store::Seen)>,
) {
    let (inside, inside_rx) = mpsc::channel();
    let (release, release_rx) = mpsc::channel::<()>();
    let handle = scope.spawn(move || {
        store
            .read_seen(|state| {
                inside.send(()).unwrap();
                let _ = release_rx.recv();
                view(state)
            })
            .unwrap()
    });
    inside_rx.recv().unwrap();
    (release, handle)
}

#[test]
fn a_slow_view_holds_up_neither_reads_nor_writes_and_keeps_its_snapshot() {
    let (store, _) = with_chat();
    let (done, done_rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let (release, slow) = parked(scope, &store, |state| {
            (state.chats[0].title.clone(), state.runtime.runs.len())
        });
        scope.spawn(|| {
            let before = title(&store);
            store
                .write(|state| {
                    state.chats[0].title = "Renamed".into();
                    state.runtime.enqueue("Later".into(), runtime::RunKind::Task, "test");
                })
                .unwrap();
            done.send((before, title(&store))).unwrap();
        });
        // Bounded, so a read or write that waits for the parked view fails
        // here instead of hanging.
        let finished = done_rx.recv_timeout(Duration::from_secs(10));
        release.send(()).unwrap();
        assert_eq!(
            finished.expect("a read and a write finish while another view is parked"),
            ("New chat".to_owned(), "Renamed".to_owned())
        );
        let ((shown, runs), _) = slow.join().unwrap();
        assert_eq!(
            (shown.as_str(), runs),
            ("New chat", 0),
            "the parked view still shows the state it started from"
        );
    });
    store
        .read(|state| {
            assert_eq!(
                (state.chats[0].title.as_str(), state.runtime.runs.len()),
                ("Renamed", 1)
            )
        })
        .unwrap();
}

#[test]
fn a_snapshot_shows_no_change_newer_than_the_mark_its_reply_waits_for() {
    let (store, id) = with_chat();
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
    let shows = |state: &State| state.chats[0].messages.iter().any(|message| message.text == "Pending");
    let message = HashMap::from([("message".to_owned(), "Pending".to_owned())]);
    std::thread::scope(|scope| {
        // Published before the change and parked across it.
        let (release, older) = parked(scope, &store, shows);
        let sender = scope.spawn(|| session_http::send_commit(&store, &id, "", None, &message, stage(&writer), || {}));
        // The change is applied and held at the disk: visible, not durable.
        let held = entered_rx.recv_timeout(Duration::from_secs(10));
        let newer = store.read_seen(shows).unwrap();
        release.send(()).unwrap();
        held.expect("the change does not wait for the parked view");
        let (shown, seen) = newer;
        assert!(shown, "a snapshot published after the change shows it");
        assert!(!seen.is_clear(), "and its reply waits until the change is durable");
        let (older_shown, older_seen) = older.join().unwrap();
        assert!(!older_shown, "the older snapshot does not show the change");
        assert!(older_seen.is_clear(), "so its reply waits for nothing");
        open.send(()).unwrap();
        assert!(matches!(sender.join().unwrap(), Ok(Commit::Saved(_))));
        assert!(seen.wait_durable());
    });
}

#[test]
fn a_request_that_wrote_reads_its_write() {
    let (store, id) = with_chat();
    // A snapshot is published before every write below.
    assert_eq!(title(&store), "New chat");
    store.write(|state| state.chats[0].title = "Written".into()).unwrap();
    assert_eq!(title(&store), "Written");
    let mut guard = store.guard().unwrap();
    guard.chats[0].title = "Guarded".into();
    drop(guard);
    assert_eq!(title(&store), "Guarded");
    let writer = Writer::new(&crate::test_support::threads(), Disk::default(), quick);
    let message = HashMap::from([("message".to_owned(), "Committed".to_owned())]);
    let committed = session_http::send_commit(&store, &id, "", None, &message, stage(&writer), || {}).unwrap();
    assert!(matches!(committed, Commit::Saved(_)));
    let (shown, seen) = store
        .read_seen(|state| {
            state.chats[0]
                .messages
                .iter()
                .any(|message| message.text == "Committed")
        })
        .unwrap();
    assert!(shown);
    assert!(seen.is_clear(), "the write is durable, so the reply waits for nothing");
}

#[test]
fn a_poisoned_state_serves_no_snapshot_published_before_the_panic() {
    let (store, _) = with_chat();
    assert_eq!(title(&store), "New chat");
    let _ = std::panic::catch_unwind(|| {
        let mut guard = store.guard().unwrap();
        guard.chats[0].title = "Half done".into();
        panic!("simulate interrupted state mutation");
    });
    assert!(store.read(|_| ()).is_err());
    assert!(store.read_seen(|_| ()).is_err());
}

#[test]
fn a_visible_intent_with_a_failed_write_does_not_authorize_launch() {
    let (store, _) = with_chat();
    let writer = Writer::new(&crate::test_support::threads(), Disk::failing(usize::MAX), quick);
    let save = stage(&writer);
    let staged = store.staged_with(|s, stage| stage.save(s), save).unwrap();
    let (_, seen) = store.read_seen(|_| ()).unwrap();
    assert!(staged.wait().is_err());
    assert!(!seen.wait_durable());
}
