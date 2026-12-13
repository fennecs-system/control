//! The one handle to the application state. Every lock of `State` goes through
//! here, so what sits behind the handle (today one mutex) can change in this
//! module alone.
//!
//! `write` runs a closure inside the critical section. `read` runs its view on
//! a published snapshot instead, outside the lock: views never wait for one
//! another or hold up a writer. Either closure's result cannot borrow the state
//! or hold the guard: its type is chosen before the borrow exists.
//!
//! The snapshot is published lazily. Every writer drops it as it takes the
//! lock, so a change copies only the parts a reader still holds (`Part`), and
//! the first read after a change publishes the state again: a clone that
//! shares every part, made under the lock (so it holds whole changes only),
//! with the mark of the newest change it can contain. A request that wrote
//! and then reads sees its write: its write dropped the older snapshot.
//!
//! `guard` holds the lock across statements a closure cannot yet wrap
//! (dispatch moving it into a handler, a release mid-branch or inside a
//! loop); each use is a candidate for a closure later.
//!
//! `commit` is the driver for changes that release the lock before waiting
//! for the disk: lock, apply, stage, unlock, wait, then release the
//! operation's effects with the writer's proof of durability. Others can see
//! such a change before it is durable, so the store keeps the newest one's
//! mark, each snapshot keeps the mark as it was when it was published, and
//! `read_seen` hands it to replies, which wait on it (`Seen`) before they are
//! written.
//!
//! `staged` is the same driver for sites that save through a passed-in
//! interpreter (`Save`), possibly several times: each save is staged under
//! the lock, effects are held (`Stage`), and the answer is released only
//! after the unlock once the newest save is durable (`Staged::wait`).
//!
//! A panic while the lock is held poisons it. Every method then returns
//! `Unavailable` and the caller keeps its own answer (503, an error, a skipped
//! tick); `Store` never clears poison. A view panics outside the lock and
//! poisons nothing: it changed nothing.
use crate::State;
use crate::application::{
    effects::{Effects, Released},
    runs::Tx,
};
use control_journal::writer::{Mark, Unsaved};
#[cfg(test)]
pub(crate) mod scripted;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// A cheap-to-clone handle to the shared application state.
#[derive(Clone)]
pub(crate) struct Store(Arc<Shared>);

struct Shared {
    state: Mutex<State>,
    /// The server's integrations: never persisted, never under `state`.
    integrations: crate::integrations::Integrations,
    /// The newest change `commit` let others see before it was durable. Set
    /// only while `state` is held, and copied into a snapshot under it, so a
    /// snapshot and its mark come from one critical section.
    seen: Mutex<Option<Mark>>,
    /// What reads see: the state as of the last change, or `None` from the
    /// moment a writer takes `state` until the next read publishes it again.
    /// Locked after `state` when both are held.
    published: Mutex<Option<Snapshot>>,
}

/// An immutable copy of the state that shares its parts with the live one,
/// and the mark of the newest change it can contain.
#[derive(Clone)]
struct Snapshot {
    state: Arc<State>,
    seen: Option<Mark>,
}
impl Snapshot {
    /// What a reply built from this snapshot waits for.
    fn seen(&self) -> Seen {
        Seen::of(self.seen.as_ref())
    }
}

/// The state lock was poisoned by a panic while it was held.
#[derive(Debug)]
pub(crate) struct Unavailable;

impl From<Unavailable> for std::io::Error {
    fn from(_: Unavailable) -> Self {
        std::io::Error::other("State unavailable")
    }
}

/// Exclusive access held across statements; see the module notes.
pub(crate) struct Guard<'a>(MutexGuard<'a, State>);

impl Deref for Guard<'_> {
    type Target = State;
    fn deref(&self) -> &State {
        &self.0
    }
}

impl DerefMut for Guard<'_> {
    fn deref_mut(&mut self) -> &mut State {
        &mut self.0
    }
}

/// Permission to stage a save that others may see before it is durable;
/// only `commit` has one, so no such save skips the reply gate.
pub(crate) struct Staging(());

/// What a reply showed of changes that were not durable yet. A reply waits
/// on it before it is written; when nothing was in flight it holds nothing
/// and cost an uncontended lock and one atomic load.
#[must_use = "a reply that showed a change waits until it is durable"]
pub(crate) struct Seen(Option<Mark>);
impl Seen {
    /// What waits for `mark`, unless it is durable already.
    fn of(mark: Option<&Mark>) -> Self {
        Self(mark.filter(|mark| !mark.durable()).cloned())
    }
    /// Whether nothing was in flight.
    #[cfg(test)]
    pub(crate) fn is_clear(&self) -> bool {
        self.0.is_none()
    }
    /// A read that will launch external work needs positive acknowledgement.
    /// Mark::wait also returns on storage failure, when launching is unsafe.
    pub(crate) fn wait_durable(self) -> bool {
        self.0.is_none_or(|mark| {
            mark.wait();
            mark.durable()
        })
    }
    /// Until every change the reply may show is durable, or storage is
    /// unavailable (those changes stay queued and are written on recovery).
    pub(crate) fn wait(self) {
        if let Some(mark) = self.0 {
            mark.wait();
        }
    }
}

/// An operation's change, applied under the lock: its answer, what to do
/// once durable, and how to take the change back if storage refuses it while
/// the lock is still held (nobody has seen it then).
pub(crate) struct Applied<T, U: FnOnce(&mut State)> {
    pub(crate) answer: T,
    pub(crate) effects: Effects,
    pub(crate) undo: U,
}

/// How a `commit` ended, by what the caller may tell its client.
#[must_use = "the caller answers its client by how the commit ended"]
pub(crate) enum Commit<T, R> {
    /// Durable; the effects were released.
    Saved(T),
    /// Applied and visible to others, but storage failed after it was
    /// staged: it stays queued and is saved when storage recovers (or never,
    /// when the writer halted and Control is stopping). Effects were forgone.
    NotYet(T, Unsaved),
    /// The operation refused; it changed nothing. A reply built under the
    /// lock may show others' changes: it waits on `Seen` first.
    Refused(R, Seen),
    /// Storage refused before anyone could see the change, so it was never
    /// applied or was undone: "not saved".
    NotSaved(std::io::Error),
}

impl Store {
    pub(crate) fn new(state: State) -> Self {
        Self::from_integrations(state, crate::integrations::Integrations::new())
    }

    #[cfg(test)]
    pub(crate) fn with_secrets(state: State, secrets: crate::node_secrets::NodeSecrets) -> Self {
        Self::from_integrations(state, crate::integrations::Integrations::with_secrets(secrets))
    }

    fn from_integrations(state: State, integrations: crate::integrations::Integrations) -> Self {
        Self(Arc::new(Shared {
            state: Mutex::new(state),
            integrations,
            seen: Mutex::new(None),
            published: Mutex::new(None),
        }))
    }

    /// The server's integrations, for the edge that dispatches a call to one.
    pub(crate) fn integrations(&self) -> &crate::integrations::Integrations {
        &self.0.integrations
    }

    // `lock` and `holding` are never inlined: profiles and the perf harness
    // find the wait for the state lock and the time it is held by these frames.
    // Every writer takes the lock here, and drops the snapshot first thing:
    // a part no reader still holds is then changed in place, not copied.
    #[inline(never)]
    fn lock(&self) -> Result<MutexGuard<'_, State>, Unavailable> {
        let state = self.0.state.lock().map_err(|_| Unavailable)?;
        self.published().take();
        Ok(state)
    }

    fn published(&self) -> MutexGuard<'_, Option<Snapshot>> {
        self.0.published.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The published snapshot, publishing the state first if a change made
    /// since dropped it. Waits for the lock only then, and holds it for a
    /// clone that shares every part.
    #[inline(never)]
    fn snapshot(&self) -> Result<Snapshot, Unavailable> {
        if self.is_unavailable() {
            return Err(Unavailable);
        }
        if let Some(snapshot) = self.published().clone() {
            return Ok(snapshot);
        }
        let state = self.0.state.lock().map_err(|_| Unavailable)?;
        let mut published = self.published();
        let snapshot = published.get_or_insert_with(|| Snapshot {
            state: Arc::new(State::clone(&state)),
            seen: self.0.seen.lock().unwrap_or_else(PoisonError::into_inner).clone(),
        });
        Ok(snapshot.clone())
    }

    /// Run `work` with the state lock held.
    #[inline(never)]
    fn holding<T>(&self, work: impl FnOnce(&mut State) -> T) -> Result<T, Unavailable> {
        self.lock().map(|mut state| work(&mut state))
    }

    /// The newest released change, if it is not durable yet. With the state
    /// lock held it covers exactly what the caller saw; without it, a later
    /// mark, which covers at least that (marks are set before the release
    /// and become durable in order).
    pub(crate) fn pending(&self) -> Seen {
        Seen::of(self.0.seen.lock().unwrap_or_else(PoisonError::into_inner).as_ref())
    }

    /// Run `view` on a snapshot, outside the lock, and return what it
    /// copied out.
    pub(crate) fn read<T>(&self, view: impl FnOnce(&State) -> T) -> Result<T, Unavailable> {
        self.snapshot().map(|snapshot| view(&snapshot.state))
    }

    /// `read`, with what a reply built from the copy waits for: the newest
    /// change the snapshot can contain.
    pub(crate) fn read_seen<T>(&self, view: impl FnOnce(&State) -> T) -> Result<(T, Seen), Unavailable> {
        self.snapshot().map(|snapshot| (view(&snapshot.state), snapshot.seen()))
    }

    /// Run `change` with exclusive access and return its result.
    pub(crate) fn write<T>(&self, change: impl FnOnce(&mut State) -> T) -> Result<T, Unavailable> {
        self.holding(change)
    }

    /// Lock; refuse at once while storage cannot take saves; read the clock
    /// for `Tx`; apply `operation`; stage the save; unlock; wait for the
    /// disk; release the effects with the writer's proof. A save that fails
    /// after the unlock stays queued (`Commit::NotYet`): others may already
    /// have seen and built on it. One refused while the lock is still held is
    /// undone (`Commit::NotSaved`).
    pub(crate) fn commit<T, U: FnOnce(&mut State), R>(
        &self,
        operation: impl FnOnce(&mut State, Tx) -> Result<Applied<T, U>, R>,
    ) -> Result<Commit<T, R>, Unavailable> {
        self.commit_with(operation, crate::storage::submit, crate::worker::wake)
    }

    /// `commit` with the stage and the wake passed in, so tests can stage
    /// on a writer whose disk they script and see when the wake happens.
    pub(crate) fn commit_with<T, U: FnOnce(&mut State), R>(
        &self,
        operation: impl FnOnce(&mut State, Tx) -> Result<Applied<T, U>, R>,
        submit: impl FnOnce(&mut State, Staging) -> std::io::Result<crate::storage::Saving>,
        wake: impl FnOnce(),
    ) -> Result<Commit<T, R>, Unavailable> {
        // Err: how the commit ended while the lock was still held.
        let staged = self.holding(|state| {
            match crate::storage::health() {
                crate::storage::Health::Ready => {}
                crate::storage::Health::Degraded(unavailable) => return Err(Commit::NotSaved(unavailable.into())),
                crate::storage::Health::Halted(halted) => return Err(Commit::NotSaved(halted.into())),
            }
            let Applied { answer, effects, undo } = match operation(state, Tx::at(crate::ids::stamp())) {
                Ok(applied) => applied,
                Err(refusal) => return Err(Commit::Refused(refusal, self.pending())),
            };
            match submit(state, Staging(())) {
                Ok(saving) => {
                    *self.0.seen.lock().unwrap_or_else(PoisonError::into_inner) = Some(saving.mark());
                    Ok((answer, effects, saving))
                }
                Err(error) => {
                    undo(state);
                    effects.forgo();
                    Err(Commit::NotSaved(error))
                }
            }
        })?;
        let (answer, effects, saving) = match staged {
            Ok(staged) => staged,
            Err(ended) => return Ok(ended),
        };
        Ok(match saving.wait() {
            Ok(durable) => {
                perform_with(effects.release(&durable), Some(self), wake);
                Commit::Saved(answer)
            }
            Err(unsaved) => {
                effects.forgo();
                Commit::NotYet(answer, unsaved)
            }
        })
    }

    /// `write` for a site that saves through a passed-in interpreter
    /// (`Save`): its saves are staged under the lock and waited for after
    /// it is released (`Staged::wait`), and the effects it holds are
    /// released only then.
    pub(crate) fn staged<T>(
        &self,
        work: impl FnOnce(&mut State, &mut Stage<'_>) -> T,
    ) -> Result<Staged<T>, Unavailable> {
        self.staged_with(work, crate::storage::submit)
    }

    /// `staged` with the stage passed in, so tests can stage on a writer
    /// whose disk they script.
    pub(crate) fn staged_with<T>(
        &self,
        work: impl FnOnce(&mut State, &mut Stage<'_>) -> T,
        mut submit: impl FnMut(&mut State, Staging) -> std::io::Result<crate::storage::Saving>,
    ) -> Result<Staged<T>, Unavailable> {
        self.holding(|state| self.stage_in(state, work, &mut submit))
    }

    /// `staged` with the lock a caller already holds, released before the
    /// returned wait.
    pub(crate) fn staged_in<T>(
        &self,
        mut guard: Guard<'_>,
        work: impl FnOnce(&mut State, &mut Stage<'_>) -> T,
        mut submit: impl FnMut(&mut State, Staging) -> std::io::Result<crate::storage::Saving>,
    ) -> Staged<T> {
        self.stage_in(&mut guard, work, &mut submit)
    }

    fn stage_in<T>(
        &self,
        state: &mut State,
        work: impl FnOnce(&mut State, &mut Stage<'_>) -> T,
        submit: &mut dyn FnMut(&mut State, Staging) -> std::io::Result<crate::storage::Saving>,
    ) -> Staged<T> {
        let mut stage = Stage {
            saves: Saves {
                store: self,
                submit,
                saving: None,
            },
            effects: Effects::none(),
        };
        let answer = work(state, &mut stage);
        let Stage {
            saves: Saves { saving, .. },
            effects,
        } = stage;
        let wait = saving.map_or_else(|| Wait::Seen(self.pending()), Wait::Saving);
        Staged {
            answer,
            wait,
            effects,
            store: self.clone(),
        }
    }

    /// Hold the lock across statements. Prefer `read` or `write`.
    pub(crate) fn guard(&self) -> Result<Guard<'_>, Unavailable> {
        self.lock().map(Guard)
    }

    /// The guard if the lock is free now, for tests that check a path does
    /// not hold it.
    #[cfg(test)]
    pub(crate) fn try_guard(&self) -> Option<Guard<'_>> {
        let state = self.0.state.try_lock().ok()?;
        self.published().take();
        Some(Guard(state))
    }

    /// The state, if this is the last handle, for tests that take it back.
    #[cfg(test)]
    pub(crate) fn into_state(self) -> Option<State> {
        Arc::try_unwrap(self.0).ok()?.state.into_inner().ok()
    }

    /// Whether a panic poisoned the lock; does not wait for it.
    pub(crate) fn is_unavailable(&self) -> bool {
        self.0.state.is_poisoned()
    }
}

/// How a site saves its change through a passed-in interpreter: one that
/// waits under the lock (a closure: `storage::save`, or a test's), or a
/// `Stage`, which waits after the lock is released. Either way an `Err`
/// means nothing was saved and the caller undoes its change.
pub(crate) trait Save {
    fn save(&mut self, state: &mut State) -> std::io::Result<()>;
    /// `save`, then `effects` once it is durable;
    /// forgone when the save failed.
    fn save_then(&mut self, state: &mut State, effects: Effects) -> std::io::Result<()>;
}
impl<F: FnMut(&mut State) -> std::io::Result<()>> Save for F {
    fn save(&mut self, state: &mut State) -> std::io::Result<()> {
        self(state)
    }
    fn save_then(&mut self, state: &mut State, effects: Effects) -> std::io::Result<()> {
        let saved = self(state);
        perform(effects.after_held_save(&saved));
        saved
    }
}

/// The saves of one `Store::staged` call, each staged under the lock. The
/// newest covers the earlier ones: records become durable in order.
pub(crate) struct Stage<'a> {
    saves: Saves<'a>,
    effects: Effects,
}
struct Saves<'a> {
    store: &'a Store,
    submit: &'a mut dyn FnMut(&mut State, Staging) -> std::io::Result<crate::storage::Saving>,
    saving: Option<crate::storage::Saving>,
}
impl Stage<'_> {
    /// Stages `state`'s change; see `Save`.
    pub(crate) fn save(&mut self, state: &mut State) -> std::io::Result<()> {
        self.saves.save(state)
    }
    /// The stage as the save and the effect holder of a driver that hands
    /// over its effects only after its save returned: they are held until
    /// that save is durable.
    pub(crate) fn split(
        &mut self,
    ) -> (
        impl FnMut(&mut State) -> std::io::Result<()> + '_,
        impl FnMut(Effects) + '_,
    ) {
        let Self { saves, effects } = self;
        (
            |state: &mut State| saves.save(state),
            |more: Effects| *effects = std::mem::take(effects).and(more),
        )
    }
}
impl Save for &mut Stage<'_> {
    fn save(&mut self, state: &mut State) -> std::io::Result<()> {
        self.saves.save(state)
    }
    fn save_then(&mut self, state: &mut State, effects: Effects) -> std::io::Result<()> {
        let saved = self.saves.save(state);
        match saved {
            Ok(()) => self.effects = std::mem::take(&mut self.effects).and(effects),
            Err(_) => effects.forgo(),
        }
        saved
    }
}
impl Saves<'_> {
    /// Refuses at once while storage cannot take saves, as `commit` does, so
    /// the caller undoes its change before anyone sees it.
    fn save(&mut self, state: &mut State) -> std::io::Result<()> {
        match crate::storage::health() {
            crate::storage::Health::Ready => {}
            crate::storage::Health::Degraded(unavailable) => return Err(unavailable.into()),
            crate::storage::Health::Halted(halted) => return Err(halted.into()),
        }
        let saving = (self.submit)(state, Staging(()))?;
        *self.store.0.seen.lock().unwrap_or_else(PoisonError::into_inner) = Some(saving.mark());
        self.saving = Some(match self.saving.take() {
            Some(earlier) => saving.after(earlier),
            None => saving,
        });
        Ok(())
    }
}

/// What a `Staged` answer waits for once the lock is released.
enum Wait {
    /// Its own saves.
    Saving(crate::storage::Saving),
    /// Nothing of its own: the changes of others it may show.
    Seen(Seen),
}

/// A `Store::staged` answer, built under the lock, that its caller may use
/// only once every change it staged is durable.
#[must_use = "a staged answer is acknowledged only after `wait`"]
pub(crate) struct Staged<T> {
    answer: T,
    wait: Wait,
    effects: Effects,
    store: Store,
}
impl<T> Staged<T> {
    /// The answer once its changes are durable, after its held effects are
    /// released. Err: storage failed after the release, so others may have
    /// seen the change and it stays queued, saved once storage recovers; the
    /// answer and the effects are forgone.
    pub(crate) fn wait(self) -> Result<T, Unsaved> {
        self.wait_with(crate::worker::wake)
    }
    /// `wait` with the wake passed in, so tests see when it happens.
    pub(crate) fn wait_with(self, wake: impl FnOnce()) -> Result<T, Unsaved> {
        let (answer, saved) = self.kept_with(wake);
        saved.map(|()| answer)
    }
    /// The answer after the same wait, also when storage failed after the
    /// release: for a reply about a change that stays in memory either way
    /// (withholding it would lose what the change recorded as delivered).
    pub(crate) fn kept(self) -> (T, Result<(), Unsaved>) {
        self.kept_with(crate::worker::wake)
    }
    fn kept_with(self, wake: impl FnOnce()) -> (T, Result<(), Unsaved>) {
        let saved = match self.wait {
            Wait::Seen(seen) => {
                seen.wait();
                self.effects.forgo();
                Ok(())
            }
            Wait::Saving(saving) => match saving.wait() {
                Ok(durable) => {
                    perform_with(self.effects.release(&durable), Some(&self.store), wake);
                    Ok(())
                }
                Err(unsaved) => {
                    self.effects.forgo();
                    Err(unsaved)
                }
            },
        };
        (self.answer, saved)
    }
}

/// The clock reading for a change a legacy driver saves under the lock: the
/// read its old `enqueue_for` made, moved out of the logic to the driver.
pub(crate) fn legacy_tx() -> Tx {
    Tx::at(crate::ids::stamp())
}

/// Performs released effects for a legacy driver, after its save under the
/// lock returned (`Effects::after_held_save`).
pub(crate) fn perform(released: Released) {
    perform_with(released, None, crate::worker::wake);
}
/// Performs released effects, with the wake passed in (tests see it).
/// Unit tests never touch the node's spool directory or host launchers.
fn perform_with(released: Released, store: Option<&Store>, wake: impl FnOnce()) {
    for abort in released.aborts {
        abort.perform();
    }
    if released.wake {
        wake();
    }
    if !cfg!(test) {
        crate::watches::discard(&released.spools);
        if let Some(store) = store {
            for (chat_id, spec) in released.deployments {
                let shared = store.clone();
                let _ = std::thread::Builder::new()
                    .name(format!("control-model-deploy-{}", spec.alias))
                    .spawn(move || {
                        crate::inference::deploy_and_register(&shared, &crate::inference::HostRunner, &chat_id, &spec);
                    });
            }
            for (chat_id, secret) in released.vault_unlocks {
                let shared = store.clone();
                let _ = std::thread::Builder::new()
                    .name("control-vault-unlock".into())
                    .spawn(move || {
                        crate::vault_gate::unlock_and_report(
                            &shared,
                            &crate::vault_gate::HostUnlocker,
                            &chat_id,
                            secret.as_deref(),
                        );
                    });
            }
        }
    }
}
