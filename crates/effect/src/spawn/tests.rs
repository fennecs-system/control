use super::*;
use crate::threads::Threads;
use std::sync::atomic::{AtomicUsize, Ordering};

fn threads() -> Spawner {
    Spawner::new(Arc::new(Threads))
}

#[test]
fn joined_work_returns_its_value_and_a_panic_is_reported() {
    let spawner = threads();
    let task = spawner.spawn(Kind::Job, Some("value".into()), || 7).unwrap();
    assert_eq!(task.join(), Ok(7));
    let task = spawner
        .spawn(Kind::Job, None, || -> u8 { panic!("expected test panic") })
        .unwrap();
    assert_eq!(task.join(), Err(Stopped::Panicked));
}

#[test]
fn a_dropped_effect_reports_unstarted_and_a_refused_one_runs_its_compensation() {
    let (start, task) = Start::joined(Kind::Job, None, || 1);
    drop(start);
    assert!(task.is_finished());
    assert_eq!(task.join(), Err(Stopped::Unstarted));

    let inline = Arc::new(Inline::refusing());
    let spawner = Spawner::new(inline.clone());
    let compensated = Arc::new(AtomicUsize::new(0));
    let seen = compensated.clone();
    let ran = Arc::new(AtomicUsize::new(0));
    let job = ran.clone();
    let start = Start::job(Some("refused".into()), move || {
        job.fetch_add(1, Ordering::Relaxed);
    })
    .or_else(move |_| {
        seen.fetch_add(1, Ordering::Relaxed);
    });
    assert!(spawner.run(start).is_err());
    assert_eq!(
        (ran.load(Ordering::Relaxed), compensated.load(Ordering::Relaxed)),
        (0, 1)
    );
    assert_eq!(inline.started(), [(Kind::Job, Some("refused".into()))]);
}

#[test]
fn the_inline_runtime_runs_jobs_at_once_and_records_services_unrun() {
    let inline = Arc::new(Inline::default());
    let spawner = Spawner::new(inline.clone());
    let task = spawner.spawn(Kind::Job, Some("job".into()), || 3).unwrap();
    assert!(task.is_finished());
    assert_eq!(task.join(), Ok(3));
    let service = spawner
        .spawn(Kind::Service, Some("loop".into()), || {
            unreachable!("a scripted service never runs")
        })
        .unwrap();
    assert_eq!(service.join(), Err(Stopped::Unstarted));
    assert_eq!(
        inline.started(),
        [(Kind::Job, Some("job".into())), (Kind::Service, Some("loop".into()))]
    );
}

#[test]
fn scoped_work_borrows_and_reports_each_outcome() {
    for spawner in [threads(), Spawner::new(Arc::new(Inline::default()))] {
        let words = ["a", "bb", "ccc"];
        let lengths = spawner.parallel(words.iter().map(|word| move || word.len()));
        assert_eq!(lengths, [Ok(1), Ok(2), Ok(3)]);
        let (beside, here) = spawner.alongside(|| words.len(), || words[0]);
        assert_eq!((beside, here), (Ok(3), "a"));
    }
    let (beside, here) = threads().alongside(|| -> u8 { panic!("expected test panic") }, || 1);
    assert_eq!((beside, here), (Err(Stopped::Panicked), 1));
}

#[test]
fn a_spawning_service_starts_its_own_work_on_the_spawner_that_started_it() {
    let spawner = threads();
    let (sender, received) = std::sync::mpsc::channel();
    let start = Start::service_spawning(Some("accept".into()), move |spawner| {
        let task = spawner.spawn(Kind::Job, None, || 5).unwrap();
        let _ = sender.send(task.join());
    });
    assert_eq!(start.kind(), Kind::Service);
    spawner.run(start).unwrap();
    assert_eq!(received.recv().unwrap(), Ok(5));
}
