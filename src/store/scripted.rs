//! A disk tests script for the writer behind `Store::commit` and
//! `Store::staged`: failures before writes succeed, a gate that holds its
//! first write until the test opens it, and what it wrote.
use crate::State;
use crate::storage::Saving;
use crate::store::Staging;
use control_journal::writer::{Attempt, Fault, Log, Record, Sink, Verdict, Writer, retry_then_degrade};
use std::sync::{
    Arc, LazyLock, Mutex,
    atomic::{AtomicUsize, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(crate) struct Disk {
    pub(crate) written: Arc<Mutex<Vec<String>>>,
    pub(crate) failures: Arc<AtomicUsize>,
    pub(crate) gate: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
}
impl Disk {
    /// A disk that fails its first `failures` writes and probes.
    pub(crate) fn failing(failures: usize) -> Self {
        Self {
            failures: Arc::new(AtomicUsize::new(failures)),
            ..Self::default()
        }
    }
    fn fail(&self) -> bool {
        self.failures
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| left.checked_sub(1))
            .is_ok()
    }
    fn call(&mut self, what: String) -> Result<(), Fault> {
        if let Some((entered, open)) = self.gate.take() {
            entered.send(()).unwrap();
            open.recv().unwrap();
        }
        if self.fail() {
            return Err(Fault::NotReplaced(std::io::Error::other("disk full")));
        }
        self.written.lock().unwrap().push(what);
        Ok(())
    }
}
impl Sink for Disk {
    fn append(&mut self, lines: &[&[u8]]) -> Result<(), Fault> {
        self.call(format!("{} line(s)", lines.len()))
    }
    fn compact(&mut self, _: &[u8], _: &[u8]) -> Result<Log, Fault> {
        self.call("compact".into()).map(|()| Log::Restarted)
    }
    fn probe(&mut self) -> std::io::Result<()> {
        if self.fail() {
            Err(std::io::Error::other("disk full"))
        } else {
            Ok(())
        }
    }
}
/// `retry_then_degrade` with pauses short enough for a test.
pub(crate) fn quick(attempt: &Attempt) -> Verdict {
    match retry_then_degrade(attempt) {
        Verdict::Retry(_) => Verdict::Retry(Duration::from_millis(1)),
        Verdict::Degrade(_) => Verdict::Degrade(Duration::from_millis(2)),
        Verdict::Halt => Verdict::Halt,
    }
}
/// Stages one line on `writer`, as `storage::submit` does on the node's.
pub(crate) fn stage(writer: &Writer) -> impl Fn(&mut State, Staging) -> std::io::Result<Saving> + Copy + '_ {
    move |_, _| {
        writer
            .submit(Some(Record::Line(b"{}".to_vec())))
            .map(Saving::staged)
            .map_err(|refused| std::io::Error::other(format!("{refused:?}")))
    }
}
/// Stages one line on a writer whose disk never fails, shared by the tests
/// that only need their saves to become durable.
pub(crate) fn durable(state: &mut State, staging: Staging) -> std::io::Result<Saving> {
    static WRITER: LazyLock<Writer> =
        LazyLock::new(|| Writer::new(&crate::test_support::threads(), Disk::default(), quick));
    stage(&WRITER)(state, staging)
}
/// Refuses before staging, as `storage::submit` does while storage is unavailable.
pub(crate) fn refused(_: &mut State, _: Staging) -> std::io::Result<Saving> {
    Err(std::io::Error::other("storage unavailable: disk full; not saved"))
}
/// Waits (up to ten seconds) until `done`.
pub(crate) fn until(done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(1));
    }
}
