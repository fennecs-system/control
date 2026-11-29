//! Disposable transport hints. Readers re-read authorised views; these neither
//! persist state nor wake agents, and never carry conversation contents.
use control_effect::sync::{CancelToken, Changes, Newer};
use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

fn changes() -> &'static Arc<Changes> {
    static CHANGES: OnceLock<Arc<Changes>> = OnceLock::new();
    CHANGES.get_or_init(Changes::new)
}
pub(crate) fn notify() {
    // With no connected presentation clients there is nothing to invalidate.
    // New subscribers always receive an initial fresh-read hint.
    if SUBSCRIBERS.load(Ordering::Acquire) != 0 {
        changes().bump();
    }
}

/// Progress that lives only in memory (a folder copy's entry count) has no
/// checkpoint to announce it. Readers are hinted at most this often, so a long
/// copy shows progress without one re-read per entry.
pub(crate) const PROGRESS_INTERVAL: Duration = Duration::from_millis(500);

/// Hints readers about in-memory progress when `last` is unset or at least
/// [`PROGRESS_INTERVAL`] old; returns whether it did and records the time.
pub(crate) fn progress(last: &mut Option<Instant>, now: Instant) -> bool {
    if last.is_some_and(|last| now.saturating_duration_since(last) < PROGRESS_INTERVAL) {
        return false;
    }
    *last = Some(now);
    notify();
    true
}

static SUBSCRIBERS: AtomicUsize = AtomicUsize::new(0);
const MAX_SUBSCRIBERS: usize = 16;
struct Subscriber;
impl Subscriber {
    fn acquire() -> Option<Self> {
        SUBSCRIBERS
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < MAX_SUBSCRIBERS).then_some(n + 1)
            })
            .ok()
            .map(|_| Self)
    }
}
impl Drop for Subscriber {
    fn drop(&mut self) {
        SUBSCRIBERS.fetch_sub(1, Ordering::AcqRel);
    }
}
/// `GET /events` for a new reader: its slot, held while the stream lasts, and
/// the stream; or the refusal once [`MAX_SUBSCRIBERS`] are connected.
pub(crate) fn subscribe() -> Result<(impl Sized, Feed<'static>), Vec<u8>> {
    let Some(subscriber) = Subscriber::acquire() else {
        let mut refusal = Vec::new();
        let _ = control_http::respond(
            &mut refusal,
            "503 Service Unavailable",
            "text/plain",
            b"Live connection limit reached",
            "Retry-After: 5\r\n",
            control_http::Policy::Page,
        );
        return Err(refusal);
    };
    Ok((subscriber, Feed::new(changes(), crate::shutdown::token())))
}

const HEAD: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n";
const CHANGED: &[u8] = b"data: changed\n\n";
const KEEPALIVE: &[u8] = b": keepalive\n\n";

/// A reader's event stream as data: the response head, a first hint, then a
/// hint per change or a keepalive every 15 s, until `token` is cancelled. The
/// socket asks for each chunk once the one before is written.
pub(crate) struct Feed<'a> {
    changes: &'a Arc<Changes>,
    token: CancelToken,
    opened: bool,
    seen: Option<u64>,
}
impl<'a> Feed<'a> {
    pub(crate) fn new(changes: &'a Arc<Changes>, token: CancelToken) -> Self {
        Self {
            changes,
            token,
            opened: false,
            seen: None,
        }
    }
}
impl Iterator for Feed<'_> {
    type Item = &'static [u8];
    fn next(&mut self) -> Option<&'static [u8]> {
        if !self.opened {
            self.opened = true;
            return Some(HEAD);
        }
        let Some(seen) = self.seen else {
            // Reconnects always refresh. Reading the generation before writing means a
            // concurrent update cannot be lost between the initial hint and the wait.
            self.seen = Some(self.changes.generation());
            return Some(CHANGED);
        };
        match self
            .changes
            .wait_newer(seen, Some(Instant::now() + Duration::from_secs(15)), &self.token)
        {
            Newer::Changed(generation) => {
                self.seen = Some(generation);
                Some(CHANGED)
            }
            Newer::Elapsed => Some(KEEPALIVE),
            Newer::Cancelled => None,
        }
    }
}

#[cfg(test)]
pub(crate) fn fixture_stream(stream: &mut impl std::io::Write, token: &CancelToken) -> std::io::Result<()> {
    let _subscriber = Subscriber::acquire().ok_or_else(|| std::io::Error::other("fixture stream limit"))?;
    crate::server::socket::send(stream, Feed::new(changes(), token.clone()))
}

/// A connected reader for tests outside this module, and the hint generation it
/// would observe.
#[cfg(test)]
pub(crate) fn fixture_subscriber() -> Option<impl Sized> {
    Subscriber::acquire()
}
#[cfg(test)]
pub(crate) fn generation() -> u64 {
    changes().generation()
}

#[cfg(test)]
mod tests;
