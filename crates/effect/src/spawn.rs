//! Concurrent work as an effect. Logic returns a `Start` ("run this job",
//! "run this service") as data and one spawner, passed in only where effects
//! are interpreted, starts it. Nothing here names a thread, so swapping the
//! execution model (threads today, an async runtime later) replaces the one
//! `Spawn` implementation, not the call sites.
use std::{
    io,
    sync::{Arc, Condvar, Mutex, PoisonError},
};

/// A job handed to the spawner, boxed once when it is started.
pub type Job = Box<dyn FnOnce() + Send + 'static>;
/// A job that borrows from its caller; it ends before `Spawner::alongside` or
/// `Spawner::parallel` returns.
pub type Scoped<'a> = Box<dyn FnOnce() + Send + 'a>;
type Unstarted = Box<dyn FnOnce(io::Error) + Send + 'static>;
/// Work that starts more work as it runs, given the spawner that started it.
type Spawning = Box<dyn FnOnce(&Spawner) + Send + 'static>;

/// What a `Start` runs: a plain job, or one handed the spawner.
enum Work {
    Plain(Job),
    Spawning(Spawning),
}

/// How long the work lives, so a spawner can place it: a `Job` ends by
/// itself; a `Service` loops until shutdown or its own cancellation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Job,
    Service,
}

/// Why joined work produced no value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stopped {
    /// The spawner could not start it; it was dropped unrun.
    Unstarted,
    Panicked,
}

/// The effect: start this work concurrently. If the spawner cannot start it,
/// the job is dropped unrun and `or_else`'s compensation runs instead.
#[must_use = "a Start does nothing until a spawner runs it"]
pub struct Start {
    kind: Kind,
    name: Option<String>,
    work: Work,
    unstarted: Option<Unstarted>,
}
impl Start {
    pub fn job(name: Option<String>, job: impl FnOnce() + Send + 'static) -> Self {
        Self::new(Kind::Job, name, Box::new(job))
    }
    pub fn service(name: Option<String>, job: impl FnOnce() + Send + 'static) -> Self {
        Self::new(Kind::Service, name, Box::new(job))
    }
    /// A service that starts more work as it runs (an accept loop's
    /// connections): it is handed the spawner that starts it.
    pub fn service_spawning(name: Option<String>, job: impl FnOnce(&Spawner) + Send + 'static) -> Self {
        Self::spawning(Kind::Service, name, Box::new(job))
    }
    /// A job that runs scoped work beside itself (pipe readers beside a
    /// child it waits on): it is handed the spawner that starts it.
    pub fn job_spawning(name: Option<String>, job: impl FnOnce(&Spawner) + Send + 'static) -> Self {
        Self::spawning(Kind::Job, name, Box::new(job))
    }
    fn spawning(kind: Kind, name: Option<String>, job: Spawning) -> Self {
        Self {
            kind,
            name,
            work: Work::Spawning(job),
            unstarted: None,
        }
    }
    /// The effect and a handle to its outcome.
    pub fn joined<T: Send + 'static>(
        kind: Kind,
        name: Option<String>,
        job: impl FnOnce() -> T + Send + 'static,
    ) -> (Self, Task<T>) {
        let slot = Arc::new(Slot {
            result: Mutex::new(None),
            done: Condvar::new(),
        });
        let mut done = Done(Some(slot.clone()));
        let start = Self::new(
            kind,
            name,
            Box::new(move || {
                let value = job();
                done.finish(Ok(value));
            }),
        );
        (start, Task(slot))
    }
    fn new(kind: Kind, name: Option<String>, job: Job) -> Self {
        Self {
            kind,
            name,
            work: Work::Plain(job),
            unstarted: None,
        }
    }
    /// What runs, with the error, if the spawner cannot start the job.
    pub fn or_else(mut self, unstarted: impl FnOnce(io::Error) + Send + 'static) -> Self {
        self.unstarted = Some(Box::new(unstarted));
        self
    }
    pub fn kind(&self) -> Kind {
        self.kind
    }
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }
}

/// An execution model: the edge that turns started work into concurrency.
pub trait Spawn: Send + Sync {
    /// Starts `job` concurrently. `Err` means it did not start and was dropped.
    fn start(&self, kind: Kind, name: Option<&str>, job: Job) -> io::Result<()>;
    /// Runs `here` on the caller while each of `beside` runs concurrently and
    /// returns once all have ended, with each of `beside`'s outcomes in order.
    fn scope(&self, beside: Vec<Scoped<'_>>, here: &mut dyn FnMut()) -> Vec<Result<(), Stopped>>;
}

/// The interpreter of `Start` effects, held only by the loops that interpret
/// them: boot-time services and the connection accept path.
#[derive(Clone)]
pub struct Spawner(Arc<dyn Spawn>);
impl Spawner {
    pub fn new(model: Arc<dyn Spawn>) -> Self {
        Self(model)
    }
    /// Runs the effect. On failure its compensation has run before this returns.
    pub fn run(&self, start: Start) -> io::Result<()> {
        let Start {
            kind,
            name,
            work,
            unstarted,
        } = start;
        let job = match work {
            Work::Plain(job) => job,
            Work::Spawning(job) => {
                let spawner = self.clone();
                Box::new(move || job(&spawner)) as Job
            }
        };
        self.0.start(kind, name.as_deref(), job).inspect_err(|error| {
            if let Some(unstarted) = unstarted {
                unstarted(io::Error::new(error.kind(), error.to_string()));
            }
        })
    }
    /// Runs each effect; a refused one has run its own compensation.
    pub fn run_all(&self, starts: impl IntoIterator<Item = Start>) {
        starts.into_iter().for_each(|start| {
            let _ = self.run(start);
        });
    }
    /// Starts a job and hands back its outcome.
    pub fn spawn<T: Send + 'static>(
        &self,
        kind: Kind,
        name: Option<String>,
        job: impl FnOnce() -> T + Send + 'static,
    ) -> io::Result<Task<T>> {
        let (start, task) = Start::joined(kind, name, job);
        self.run(start).map(|()| task)
    }
    /// Runs `beside` concurrently with `here` (on the caller); both may borrow.
    pub fn alongside<A: Send, B>(
        &self,
        beside: impl FnOnce() -> A + Send,
        here: impl FnOnce() -> B,
    ) -> (Result<A, Stopped>, B) {
        let (mut a, mut b, mut here) = (None, None, Some(here));
        let outcome = self.0.scope(vec![Box::new(|| a = Some(beside()))], &mut || {
            b = here.take().map(|here| here())
        });
        let a = outcome
            .into_iter()
            .next()
            .unwrap_or(Err(Stopped::Unstarted))
            .and_then(|()| a.ok_or(Stopped::Panicked));
        (a, b.expect("a spawner runs `here` on the caller"))
    }
    /// Runs every job concurrently and returns their outcomes in order once
    /// all have ended; the jobs may borrow from the caller.
    pub fn parallel<'a, T: Send + 'a>(
        &self,
        jobs: impl IntoIterator<Item = impl FnOnce() -> T + Send + 'a>,
    ) -> Vec<Result<T, Stopped>> {
        let jobs = jobs.into_iter().collect::<Vec<_>>();
        let mut values = jobs.iter().map(|_| None).collect::<Vec<Option<T>>>();
        let outcomes = self.0.scope(
            values
                .iter_mut()
                .zip(jobs)
                .map(|(value, job)| Box::new(move || *value = Some(job())) as Scoped<'_>)
                .collect(),
            &mut || {},
        );
        outcomes
            .into_iter()
            .zip(values)
            .map(|(outcome, value)| outcome.and_then(|()| value.ok_or(Stopped::Panicked)))
            .collect()
    }
}

/// The outcome of started work. Joining blocks until the job has ended.
pub struct Task<T>(Arc<Slot<T>>);
struct Slot<T> {
    result: Mutex<Option<Result<T, Stopped>>>,
    done: Condvar,
}
impl<T> Task<T> {
    pub fn is_finished(&self) -> bool {
        self.0.result.lock().unwrap_or_else(PoisonError::into_inner).is_some()
    }
    /// The job's value, or why there is none: it panicked or never started.
    pub fn join(self) -> Result<T, Stopped> {
        let mut result = self.0.result.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            match result.take() {
                Some(result) => return result,
                None => result = self.0.done.wait(result).unwrap_or_else(PoisonError::into_inner),
            }
        }
    }
}
/// Fills the slot once: with the value, or on drop with why there is none
/// (unwinding from a panic, or dropped unrun). No `catch_unwind`, so a panic
/// still ends the job exactly as it would without the slot.
struct Done<T>(Option<Arc<Slot<T>>>);
impl<T> Done<T> {
    fn finish(&mut self, result: Result<T, Stopped>) {
        if let Some(slot) = self.0.take() {
            *slot.result.lock().unwrap_or_else(PoisonError::into_inner) = Some(result);
            slot.done.notify_all();
        }
    }
}
impl<T> Drop for Done<T> {
    fn drop(&mut self) {
        self.finish(Err(if std::thread::panicking() {
            Stopped::Panicked
        } else {
            Stopped::Unstarted
        }));
    }
}

/// A scripted spawner for tests: jobs run at once on the caller, services are
/// recorded and dropped unrun, and `alongside` runs `here` before the rest.
/// `refusing` fails every start, to drive compensations.
#[cfg(any(test, feature = "testing"))]
#[derive(Default)]
pub struct Inline {
    refuse: bool,
    started: Mutex<Vec<(Kind, Option<String>)>>,
}
#[cfg(any(test, feature = "testing"))]
impl Inline {
    pub fn refusing() -> Self {
        Self {
            refuse: true,
            ..Self::default()
        }
    }
    /// What was started (or refused), in order.
    pub fn started(&self) -> Vec<(Kind, Option<String>)> {
        self.started.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}
#[cfg(any(test, feature = "testing"))]
impl Spawn for Inline {
    fn start(&self, kind: Kind, name: Option<&str>, job: Job) -> io::Result<()> {
        self.started
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((kind, name.map(str::to_owned)));
        match (self.refuse, kind) {
            (true, _) => Err(io::Error::other("scripted spawner refuses to start work")),
            (false, Kind::Job) => {
                job();
                Ok(())
            }
            (false, Kind::Service) => Ok(()),
        }
    }
    fn scope(&self, beside: Vec<Scoped<'_>>, here: &mut dyn FnMut()) -> Vec<Result<(), Stopped>> {
        here();
        beside
            .into_iter()
            .map(|job| {
                if self.refuse {
                    Err(Stopped::Unstarted)
                } else {
                    job();
                    Ok(())
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;
