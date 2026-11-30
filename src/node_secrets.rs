//! The node's secrets vault as the server holds it, by tier:
//!
//! - everyday: the unlocked `Store`, opened on first need (a key-file read,
//!   never a prompt) and kept for the process;
//! - standard: a session the operator opens with the Unlock control (a
//!   touch when the key file has a hardware factor), kept until its
//!   auto-lock; with no factor, each use opens a session for that use only;
//! - guarded: never held; the server has no path that asks for presence.
//!
//! Only [`NodeSecrets::unlock`] takes the hardware factor, and only operator
//! actions call it, so a background refresh that finds standard locked gets
//! [`Error::Locked`] and nothing prompts.
use control_secrets::{Error, HardwareFactor, Held, Paths, Session, Store, UnixSeconds};
use std::{
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

/// The auto-lock when `secrets.json` does not set one.
const AUTO_LOCK: Duration = Duration::from_secs(15 * 60);
const SETTINGS: &str = "secrets.json";

/// The operator's vault settings, in `secrets.json` in the node configuration.
#[derive(serde::Deserialize)]
struct Settings {
    /// Seconds a standard unlock lasts; 0 unlocks for the one action only.
    auto_lock_seconds: u64,
}

pub(crate) struct NodeSecrets {
    paths: Option<Paths>,
    store: Mutex<Option<Arc<Store>>>,
    standard: Mutex<Held>,
    auto_lock: Duration,
}

/// Where the standard tier stands, for the operator's page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Standing {
    /// No vault, or it could not be opened.
    Unavailable,
    /// No hardware factor: each use reads the key file; nothing to unlock.
    PerUse,
    Locked,
    Unlocked {
        seconds_left: u64,
    },
}

impl NodeSecrets {
    /// The node's vault and the operator's auto-lock.
    pub(crate) fn node() -> Self {
        let auto_lock = crate::config::directory()
            .ok()
            .and_then(|dir| crate::config::read_regular(&dir.join(SETTINGS), 4096, false).ok())
            .and_then(|bytes| serde_json::from_slice::<Settings>(&bytes).ok())
            .map_or(AUTO_LOCK, |settings| Duration::from_secs(settings.auto_lock_seconds));
        Self::at(crate::secrets_cli::node_paths().ok(), auto_lock)
    }

    pub(crate) fn at(paths: Option<Paths>, auto_lock: Duration) -> Self {
        Self {
            paths,
            store: Mutex::new(None),
            standard: Mutex::new(Held::default()),
            auto_lock,
        }
    }

    /// The unlocked everyday store, opening it on first need. Never prompts.
    pub(crate) fn store(&self) -> Option<Arc<Store>> {
        let mut slot = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.is_none() {
            *slot = self
                .paths
                .clone()
                .and_then(|paths| Store::unlock(paths).ok())
                .map(Arc::new);
        }
        slot.clone()
    }

    /// Runs `use_session` with the held standard session, or, when standard
    /// needs no factor, a session for this use only. Never prompts: locked
    /// is [`Error::Locked`].
    pub(crate) fn with_standard<T>(
        &self,
        now: UnixSeconds,
        use_session: impl FnOnce(&Store, &Session) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let store = self.store().ok_or(Error::NoVault)?;
        let mut held = self.standard.lock().unwrap_or_else(PoisonError::into_inner);
        match held.current(now) {
            Some(session) => use_session(&store, session),
            None => {
                let once = store.unlock_standard(None, now, Duration::ZERO)?;
                use_session(&store, &once)
            }
        }
    }

    /// The operator's Unlock: one confirmation on `factor` (when the key
    /// file needs one) opens standard until the auto-lock. With an auto-lock
    /// of 0 the session covers only the second it was opened in, which is
    /// enough for the action that asked.
    pub(crate) fn unlock(&self, factor: Option<&dyn HardwareFactor>, now: UnixSeconds) -> Result<(), Error> {
        let store = self.store().ok_or(Error::NoVault)?;
        let session = store.unlock_standard(factor, now, self.auto_lock)?;
        self.standard
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .hold(session);
        Ok(())
    }

    /// Where standard stands at `now`; a lapsed session is dropped (zeroed) here.
    pub(crate) fn standing(&self, now: UnixSeconds) -> Standing {
        let Some(store) = self.store() else {
            return Standing::Unavailable;
        };
        let left = self.standard.lock().unwrap_or_else(PoisonError::into_inner).lapse(now);
        match (store.has_factor(), left) {
            (false, _) => Standing::PerUse,
            (true, Some(seconds_left)) => Standing::Unlocked { seconds_left },
            (true, None) => Standing::Locked,
        }
    }
}

#[cfg(test)]
mod tests;
