//! Process-local vault access. Background callers can use existing Standard
//! access and never receive the factor that can prompt the operator.
use control_secrets::{Error, HardwareFactor, Held, Paths, Session, Store, UnixSeconds};
use std::{
    os::unix::fs::MetadataExt,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

const AUTO_LOCK: Duration = Duration::from_secs(60 * 60);
const SETTINGS: &str = "secrets.json";

#[derive(serde::Deserialize)]
struct Settings {
    auto_lock_seconds: u64,
}

pub(crate) struct NodeSecrets {
    paths: Option<Paths>,
    open: Mutex<Open>,
    auto_lock: Duration,
}

#[derive(Default)]
struct Open {
    store: Option<(KeyFileStamp, Arc<Store>)>,
    standard: Held,
    deadline: Option<Instant>,
}

impl Open {
    fn lock_standard(&mut self) {
        self.standard = Held::default();
        self.deadline = None;
    }

    fn expire(&mut self, now: UnixSeconds) -> Option<u64> {
        if self.deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            self.lock_standard();
        }
        let left = self.standard.lapse(now);
        if left.is_none() {
            self.deadline = None;
        }
        left
    }
}

/// Rekey and recovery publish a replacement key file by rename. Renaming
/// invalidates both the cached store and any session opened under the old key.
/// The store still authenticates the index and rollback anchor on each use.
#[derive(Clone, Copy, PartialEq, Eq)]
struct KeyFileStamp {
    device: u64,
    inode: u64,
    changed: i64,
    changed_ns: i64,
}

impl KeyFileStamp {
    fn read(paths: &Paths) -> Option<Self> {
        let key = std::fs::symlink_metadata(&paths.key).ok()?;
        key.is_file().then(|| Self {
            device: key.dev(),
            inode: key.ino(),
            changed: key.ctime(),
            changed_ns: key.ctime_nsec(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Standing {
    Unavailable,
    PerUse,
    Locked,
    Unlocked { seconds_left: u64 },
}

impl Standing {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::PerUse => "per_use",
            Self::Locked => "locked",
            Self::Unlocked { .. } => "unlocked",
        }
    }
}

impl NodeSecrets {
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
            open: Mutex::new(Open::default()),
            auto_lock,
        }
    }

    fn load(&self, open: &mut Open) -> Option<Arc<Store>> {
        let paths = self.paths.as_ref()?;
        let stamp = KeyFileStamp::read(paths);
        if let Some((cached, store)) = &open.store
            && Some(*cached) == stamp
        {
            return Some(Arc::clone(store));
        }
        open.store = None;
        open.lock_standard();
        let stamp = stamp?;
        let store = Arc::new(Store::unlock(paths.clone()).ok()?);
        if KeyFileStamp::read(paths) != Some(stamp) {
            return None;
        }
        open.store = Some((stamp, Arc::clone(&store)));
        Some(store)
    }

    /// The Everyday store, opened on first use without prompting.
    pub(crate) fn store(&self) -> Option<Arc<Store>> {
        self.load(&mut self.open.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Uses existing Standard access or derives a per-use key when the vault
    /// has no hardware factor. A locked hardware vault returns Locked.
    pub(crate) fn with_standard<T>(
        &self,
        now: UnixSeconds,
        use_session: impl FnOnce(&Store, &Session) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        let store = self.load(&mut open).ok_or(Error::NoVault)?;
        open.expire(now);
        match open.standard.current(now) {
            Some(session) => use_session(&store, session),
            None => {
                let once = store.unlock_standard(None, now, Duration::ZERO)?;
                use_session(&store, &once)
            }
        }
    }

    pub(crate) fn unlock(
        &self,
        factor: Option<&dyn HardwareFactor>,
        now: impl FnOnce() -> UnixSeconds,
    ) -> Result<(), Error> {
        let store = self.store().ok_or(Error::NoVault)?;
        if !store.has_factor() {
            return Ok(());
        }
        let session = store.unlock_standard_with_clock(factor, self.auto_lock, now)?;
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        let current = self.load(&mut open).ok_or(Error::NoVault)?;
        if !Arc::ptr_eq(&store, &current) {
            return Err(Error::Locked);
        }
        open.deadline = Instant::now().checked_add(self.auto_lock.max(Duration::from_secs(1)));
        open.standard.hold(session);
        Ok(())
    }

    /// OAuth sign-in spans the browser redirect and needs a Standard lease.
    pub(crate) fn browser_unlock_possible(&self) -> bool {
        !self.auto_lock.is_zero() || self.store().is_some_and(|store| !store.has_factor())
    }

    pub(crate) fn standing(&self, now: UnixSeconds) -> Standing {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(store) = self.load(&mut open) else {
            return Standing::Unavailable;
        };
        match (store.has_factor(), open.expire(now)) {
            (false, _) => Standing::PerUse,
            (true, Some(seconds_left)) => Standing::Unlocked { seconds_left },
            (true, None) => Standing::Locked,
        }
    }

    /// Reads an Everyday or Standard vault secret by name inside a zeroizing
    /// closure. Guarded secrets require per-use hardware approval and are refused.
    pub(crate) fn with_secret<T>(
        &self,
        name: &control_secrets::SecretName,
        use_secret: impl FnOnce(&control_secrets::Secret) -> std::io::Result<T>,
    ) -> std::io::Result<T> {
        use control_secrets::{Tier, Unlock};
        let store = self.store().ok_or_else(|| {
            std::io::Error::other("Secrets vault is unavailable. Open /secrets to initialize or recover it.")
        })?;
        let tier = store
            .list()
            .map_err(std::io::Error::other)?
            .into_iter()
            .find(|(entry_name, _)| entry_name == name)
            .map(|(_, entry)| entry.tier)
            .ok_or_else(|| {
                std::io::Error::other(format!(
                    "Vault secret '{}' was not found. Add it at /github or /secrets.",
                    name.as_str()
                ))
            })?;
        let now = UnixSeconds(crate::config::unix_seconds());
        match tier {
            Tier::Everyday => {
                let (outcome, _) = store
                    .with_secret(name, Unlock::Everyday, now, use_secret)
                    .map_err(std::io::Error::other)?;
                outcome
            }
            Tier::Standard => {
                let (outcome, _) = self
                    .with_standard(now, |store, session| {
                        store.with_secret(name, Unlock::Standard(session), now, use_secret)
                    })
                    .map_err(|err| match err {
                        Error::Locked => std::io::Error::other(
                            "Secrets vault is locked for Standard secrets. Unlock it on /github or /secrets first.",
                        ),
                        other => std::io::Error::other(other),
                    })?;
                outcome
            }
            Tier::Guarded => Err(std::io::Error::other(
                "Guarded vault secrets require per-use hardware approval; store this credential in Everyday or Standard tier.",
            )),
        }
    }

    /// Sweep expired in-memory keys on the server's existing maintenance tick.
    pub(crate) fn expire(&self, now: UnixSeconds) {
        self.open.lock().unwrap_or_else(PoisonError::into_inner).expire(now);
    }
}

#[cfg(test)]
mod tests;
