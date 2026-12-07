use crate::{
    State,
    accounts::{AccountName, Ended, UnixSeconds},
    backend::Backend,
    runtime::RunStatus,
};
use std::time::SystemTime;

const CAPPED: &str = "Held: codex account capped is running its limit of 1 at once.";

#[test]
fn refresh_reloads_changed_accounts_and_skips_unchanged_files() {
    let directory = crate::test_support::scratch("accounts-refresh");
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("accounts.json");
    std::fs::write(
        &path,
        br#"{"accounts":[{"backend":"codex","name":"first","kind":"subscription"}]}"#,
    )
    .unwrap();
    // Set explicit mtimes so this does not depend on filesystem clock resolution.
    let set_time = |seconds| {
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds)),
            )
            .unwrap();
    };
    set_time(100);
    let state = crate::store::Store::new(State::default());
    super::refresh_in(&state, &directory);
    assert!(
        state
            .read(|s| s
                .runtime
                .accounts
                .get(Backend::Codex, &AccountName::try_from("first").unwrap())
                .is_some())
            .unwrap()
    );
    let (first_time, first) = super::reload(None, &directory).unwrap();
    assert!(
        first
            .unwrap()
            .get(Backend::Codex, &AccountName::try_from("first").unwrap())
            .is_some()
    );
    assert!(super::reload(first_time, &directory).is_none());
    std::fs::write(
        &path,
        br#"{"accounts":[{"backend":"codex","name":"second","kind":"subscription"}]}"#,
    )
    .unwrap();
    set_time(200);
    super::refresh_in(&state, &directory);
    assert!(
        state
            .read(|s| s
                .runtime
                .accounts
                .get(Backend::Codex, &AccountName::try_from("second").unwrap())
                .is_some())
            .unwrap()
    );
    let (second_time, second) = super::reload(first_time, &directory).unwrap();
    assert_ne!(first_time, second_time);
    let second = second.unwrap();
    assert!(
        second
            .get(Backend::Codex, &AccountName::try_from("second").unwrap())
            .is_some()
    );
    assert!(
        second
            .get(Backend::Codex, &AccountName::try_from("first").unwrap())
            .is_none()
    );
    assert!(super::reload(second_time, &directory).is_none());
    std::fs::write(&path, b"invalid accounts").unwrap();
    set_time(300);
    super::refresh_in(&state, &directory);
    state
        .read(|s| {
            assert!(
                s.runtime
                    .accounts
                    .get(Backend::Codex, &AccountName::try_from("second").unwrap())
                    .is_some()
            );
            assert!(s.runtime.notice.starts_with("accounts.json was not reloaded:"));
            assert!(super::reload(s.runtime.accounts_read, &directory).is_none());
        })
        .unwrap();
    std::fs::remove_file(path).unwrap();
    let (deleted_time, deleted) = super::reload(second_time, &directory).unwrap();
    assert_eq!(deleted_time, None);
    assert!(
        deleted
            .unwrap()
            .get(Backend::Codex, &AccountName::try_from("second").unwrap())
            .is_none()
    );
    std::fs::remove_dir_all(directory).unwrap();
}
const PROBING: &str = "Held: codex account probed reached its usage limit; one turn is checking whether it has lifted. Clear on the providers page or run `control accounts clear codex probed`.";

/// One chat whose queued turns are held two ways: by a capped account that
/// runs its one attempt, and by a cooled account whose retry time has passed
/// while another turn probes it. `finished` completed runs are added after.
fn fixture(finished: usize) -> (State, String) {
    let mut state = State::default();
    let chat = crate::chat::create(&mut state);
    for text in [
        "Capped and running",
        "Capped and queued",
        "Probe and running",
        "Probed and queued",
    ] {
        crate::chat::send(&mut state, &chat, text, "test").unwrap();
    }
    state.runtime.accounts = crate::accounts::Store::parse(
        br#"{"accounts":[{"backend":"codex","name":"capped","kind":"subscription","cap":1},{"backend":"codex","name":"probed","kind":"subscription"}]}"#,
    )
    .unwrap();
    let account = |name: &str| crate::providers::Target {
        backend: Backend::Codex,
        account: AccountName::try_from(name.to_owned()).unwrap(),
        ..Default::default()
    };
    for (index, (name, status)) in [
        ("capped", RunStatus::Running),
        ("capped", RunStatus::Queued),
        ("probed", RunStatus::Running),
        ("probed", RunStatus::Queued),
    ]
    .into_iter()
    .enumerate()
    {
        let run = &mut state.runtime.runs[index];
        run.target = account(name);
        run.status = status;
    }
    let long_ago = UnixSeconds(super::now().0 - 7200);
    let runtime = &mut state.runtime;
    runtime.account_status = runtime.account_status.ended(
        Backend::Codex,
        &AccountName::try_from("probed".to_owned()).unwrap(),
        long_ago,
        Ended::Limited(None),
        long_ago,
    );
    let template = state.runtime.runs[0].clone();
    for index in 0..finished {
        let mut run = template.clone().with_id(format!("finished-{index}"));
        run.status = RunStatus::Completed;
        state.runtime.runs.push(run);
    }
    (state, chat)
}

/// What every interface shows for held turns, pinned before the hold facts
/// were computed once per listing instead of once per run.
#[test]
fn held_turns_read_the_same_in_every_view() {
    let (state, chat) = fixture(3);
    let list = crate::chat::list(&state);
    assert_eq!(list[0]["held"], CAPPED, "{list}");
    let detail = crate::chat::detail(&state, &chat).unwrap();
    let held = detail["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["held"].as_str().unwrap_or(""))
        .collect::<Vec<_>>();
    assert_eq!(held, ["", CAPPED, "", PROBING]);
    let transcript = crate::chat::transcript(&state, &chat).unwrap().render();
    assert_eq!(
        transcript
            .matches(&format!("<p class='message-status'>{}</p>", crate::escape(CAPPED)))
            .count(),
        1,
        "{transcript}"
    );
    assert_eq!(
        transcript
            .matches(&format!("<p class='message-status'>{}</p>", crate::escape(PROBING)))
            .count(),
        1
    );
    let notices = super::held_notices(&state.runtime);
    assert_eq!(notices, [(3, Some(PROBING.to_owned()))]);
    assert_eq!(crate::scheduler::next_in(&state), None, "both queued turns are held");
    let notes = super::notes(&state.runtime, super::now());
    assert_eq!(notes.len(), 1);
    assert_eq!(
        notes[0].note,
        "cooling: one turn is checking whether the limit has lifted, 1 turn held"
    );
}

thread_local! {
    /// How many times `Holds` counted the attempts occupying account slots.
    pub(super) static SLOT_COUNTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
fn slot_counts(view: impl FnOnce()) -> usize {
    SLOT_COUNTS.with(|counts| counts.set(0));
    view();
    SLOT_COUNTS.with(std::cell::Cell::get)
}

/// Thousands of runs, two queued and held: every view counts account slots
/// once, not once per queued run or per chat; a view whose queued runs do
/// not depend on the count (none queued, or no cap or cooldown) counts none.
#[test]
fn each_view_counts_account_slots_at_most_once() {
    let (state, chat) = fixture(5_000);
    assert_eq!(state.runtime.runs.len(), 5_004);
    assert_eq!(slot_counts(|| drop(crate::chat::list(&state))), 1);
    assert_eq!(slot_counts(|| drop(crate::chat::detail(&state, &chat))), 1);
    assert_eq!(slot_counts(|| drop(crate::chat::transcript(&state, &chat))), 1);
    assert_eq!(slot_counts(|| drop(super::held_notices(&state.runtime))), 1);
    assert_eq!(
        slot_counts(|| {
            let _ = crate::scheduler::next_in(&state);
        }),
        1
    );
    let (mut idle, _) = fixture(5_000);
    idle.runtime
        .runs
        .iter_mut()
        .filter(|run| run.status == RunStatus::Queued)
        .for_each(|run| run.status = RunStatus::Completed);
    assert_eq!(slot_counts(|| drop(crate::chat::list(&idle))), 0);
    // Queued turns on an account with no cap and no cooldown need no count.
    let (mut free, _) = fixture(5_000);
    free.runtime
        .runs
        .iter_mut()
        .for_each(|run| run.target = Default::default());
    assert_eq!(slot_counts(|| drop(crate::chat::list(&free))), 0);
}
