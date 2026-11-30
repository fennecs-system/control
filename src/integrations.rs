//! The server's integrations with the outside world: in-memory state each
//! one keeps for the life of the process. Never persisted and never under
//! the state lock. The server owns one value; the edge that dispatches a
//! call hands the integration it needs to the code that uses it.
use crate::toolbox::search::Searcher;
use std::{
    io,
    sync::{Arc, Mutex, PoisonError},
};

pub(crate) struct Integrations {
    search: Searcher,
    google: crate::google_connect::Connection,
    secrets: Secrets,
}
impl Integrations {
    pub(crate) fn new() -> Self {
        Self {
            search: Searcher::default(),
            google: crate::google_connect::Connection::default(),
            secrets: Secrets::default(),
        }
    }
    /// Web search's limits and answer cache.
    pub(crate) fn search(&self) -> &Searcher {
        &self.search
    }
    /// Google sign-ins the operator has open.
    pub(crate) fn google(&self) -> &crate::google_connect::Connection {
        &self.google
    }
    /// The node's secrets vault, if it is unlocked.
    pub(crate) fn secrets(&self) -> Option<Arc<control_secrets::Store>> {
        self.secrets.store()
    }
    /// What is connected, for the tools a turn lists.
    pub(crate) fn connected(&self) -> control_context::Connected {
        control_context::Connected {
            google: self.google.connected(),
        }
    }
    /// Unlocks the node's vault with `open`, unless it already is, and
    /// learns what the vault enables. Called once at server start and again
    /// only when the operator asks; nothing retries on its own, so a vault
    /// with a hardware factor prompts once per start.
    pub(crate) fn unlock(&self, open: impl FnOnce() -> io::Result<control_secrets::Store>) -> bool {
        let unlocked = self.secrets.unlock(open);
        if let Some(store) = self.secrets.store() {
            self.google.detect(&crate::google_connect::Vault::over(Some(store)));
        }
        unlocked
    }
}

/// The node's vault, unlocked at most once per process unless the operator
/// asks again. Holding the unlocked store keeps the root key in memory for
/// the process's life, as `control_secrets::Store` is designed to; each value
/// is still opened only inside `with_secret`.
#[derive(Default)]
pub(crate) struct Secrets {
    store: Mutex<Option<Arc<control_secrets::Store>>>,
}
impl Secrets {
    /// Unlocks with `open` if not unlocked yet. `open` is not called when the
    /// store is already held, so nothing prompts twice.
    pub(crate) fn unlock(&self, open: impl FnOnce() -> io::Result<control_secrets::Store>) -> bool {
        let mut slot = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.is_some() {
            return true;
        }
        match open() {
            Ok(store) => {
                *slot = Some(Arc::new(store));
                true
            }
            Err(_) => false,
        }
    }
    pub(crate) fn store(&self) -> Option<Arc<control_secrets::Store>> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

#[cfg(test)]
mod tests;
