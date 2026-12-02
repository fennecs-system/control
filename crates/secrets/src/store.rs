//! The store: what the rest of Control calls. An unlocked [`Store`] holds
//! only the everyday tier's key (which also authenticates the index), so it
//! can list, write and open everyday secrets for the process's life. A
//! standard or guarded value needs more, presented per use as an [`Unlock`]:
//!
//! - a [`Session`] for standard: derived from the key file at the moment of
//!   use, or, when the key file gates standard behind a hardware factor,
//!   from one confirmation on that factor; it lapses at its `expires` time;
//! - a [`Presence`] for guarded: one confirmation on the factor, consumed by
//!   the one use it allows.
//!
//! Only [`Store::unlock_standard`] and [`Store::presence`] can make a device
//! prompt, and both need the factor passed in; code that is never handed the
//! factor (a background refresh) cannot cause a prompt. Every call takes the
//! directory lock it needs and checks the rollback anchor; a value reaches
//! the caller only as `&Secret` inside [`Store::with_secret`].
use std::path::{Path, PathBuf};
use std::time::Duration;

use rand_core::CryptoRng;

use crate::fs::{Exclusive, FsDir, Shared};
use crate::key_file::Fresh;
use crate::xwing::{Identity, Recipient, XWing};
use crate::{
    Entry, Error, Expect, Generation, HardwareFactor, IndexKey, KeyFile, RecipientEntry, Recovered, Role, RootKey,
    Secret, SecretName, Tier, UnixSeconds, Vault,
};

/// How long a writer waits for another writer before refusing.
const WRITER_WAIT: Duration = Duration::from_secs(10);
const ANCHOR_LIMIT: usize = 256;

/// Where the vault, its key and its rollback anchor live. The key and anchor
/// sit outside the vault directory, so a copy or restore of the directory
/// alone neither opens it nor rolls it back unnoticed.
#[derive(Clone, Debug)]
pub struct Paths {
    pub vault: PathBuf,
    pub key: PathBuf,
    pub anchor: PathBuf,
}

/// An unlocked store: the everyday key, nothing above it. `Debug` shows paths only.
pub struct Store {
    paths: Paths,
    everyday: RootKey,
    factor: bool,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("paths", &self.paths)
            .finish_non_exhaustive()
    }
}

/// The standard tier's key until `expires`. Zeroed when dropped; no `Clone`.
///
/// ```compile_fail
/// fn needs<T: Clone>() {}
/// needs::<control_secrets::Session>();
/// ```
/// ```compile_fail
/// fn needs<T: std::fmt::Debug>() {}
/// needs::<control_secrets::Session>();
/// ```
pub struct Session {
    key: RootKey,
    expires: UnixSeconds,
}

impl Session {
    /// The first second at which the session no longer opens anything.
    pub fn expires(&self) -> UnixSeconds {
        self.expires
    }

    pub fn lapsed(&self, now: UnixSeconds) -> bool {
        now >= self.expires
    }
}

/// Proof that a person confirmed on the hardware factor just now: it carries
/// the guarded key, so only that confirmation can make one, and one use
/// consumes it. Zeroed when dropped.
///
/// ```compile_fail
/// fn needs<T: Clone>() {}
/// needs::<control_secrets::Presence>();
/// ```
/// ```compile_fail
/// fn needs<T: std::fmt::Debug>() {}
/// needs::<control_secrets::Presence>();
/// ```
/// Nothing outside the crate can build one:
/// ```compile_fail
/// let forged = control_secrets::Presence { key: todo!() };
/// ```
/// and one cannot serve two uses:
/// ```compile_fail
/// use control_secrets::{Presence, SecretName, Store, UnixSeconds, Unlock};
/// fn twice(store: &Store, presence: Presence, name: &SecretName) {
///     let _ = store.with_secret(name, Unlock::Guarded(presence), UnixSeconds(0), |_| ());
///     let _ = store.with_secret(name, Unlock::Guarded(presence), UnixSeconds(0), |_| ());
/// }
/// ```
pub struct Presence {
    key: RootKey,
}

/// What one use of a secret presents; it must match the secret's tier.
pub enum Unlock<'a> {
    Everyday,
    Standard(&'a Session),
    Guarded(Presence),
}

/// The unlocks an operation over several tiers holds (retier, rekey).
#[derive(Default)]
pub struct Keys<'a> {
    pub standard: Option<&'a Session>,
    pub guarded: Option<Presence>,
}

/// A standard session kept between uses by a long-running process. It hands
/// the session out only before it lapses and drops it (zeroing the key) at
/// the first look after; [`Held::lapse`] is that look for a periodic caller.
#[derive(Default)]
pub struct Held(Option<Session>);

impl Held {
    pub fn hold(&mut self, session: Session) {
        self.0 = Some(session);
    }

    /// The session, if it is still live at `now`.
    pub fn current(&mut self, now: UnixSeconds) -> Option<&Session> {
        self.lapse(now);
        self.0.as_ref()
    }

    /// Drops a lapsed session; returns the seconds left on a live one.
    pub fn lapse(&mut self, now: UnixSeconds) -> Option<u64> {
        if self.0.as_ref().is_some_and(|session| session.lapsed(now)) {
            self.0 = None;
        }
        self.0.as_ref().map(|session| session.expires.0 - now.0)
    }

    /// Locks now, whatever is left.
    pub fn lock(&mut self) {
        self.0 = None;
    }
}

fn backend(recipients: &[RecipientEntry]) -> Result<XWing, Error> {
    XWing::new(parse(recipients)?)
}

fn parse(recipients: &[RecipientEntry]) -> Result<Vec<(Role, Recipient)>, Error> {
    recipients
        .iter()
        .map(|entry| Recipient::decode(&entry.key).map(|recipient| (entry.role, recipient)))
        .collect()
}

fn entry(role: Role, key: &RootKey) -> RecipientEntry {
    RecipientEntry {
        role,
        key: Identity::derive(key).recipient().encode(),
    }
}

/// The node's recipients for a fresh key file, then `recovery`.
fn recipients(fresh: &Fresh, recovery: RecipientEntry) -> Vec<RecipientEntry> {
    [
        Some(entry(Role::Node(Tier::Everyday), &fresh.node.everyday())),
        Some(entry(Role::Node(Tier::Standard), &fresh.standard)),
        fresh.guarded.as_ref().map(|key| entry(Role::Node(Tier::Guarded), key)),
        Some(recovery),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn recovery_entry(recipients: &[RecipientEntry]) -> Result<RecipientEntry, Error> {
    recipients
        .iter()
        .find(|entry| entry.role == Role::Recovery)
        .cloned()
        .ok_or(Error::BadRecipient)
}

/// Files and directories `init` created, removed again unless it finishes.
struct Undo(Vec<(PathBuf, bool)>);

impl Undo {
    fn file(&mut self, path: &Path) {
        self.0.push((path.to_owned(), false));
    }

    fn dir(&mut self, path: &Path) {
        self.0.push((path.to_owned(), true));
    }

    fn finish(mut self) {
        self.0.clear();
    }
}

impl Drop for Undo {
    fn drop(&mut self) {
        self.0.iter().rev().for_each(|(path, dir)| {
            let _ = if *dir {
                std::fs::remove_dir_all(path)
            } else {
                std::fs::remove_file(path)
            };
        });
    }
}

/// A session's end: `lease` after `now`, never before the end of `now`'s
/// second, so the action that opened it can always use it once.
fn expiry(now: UnixSeconds, lease: Duration) -> UnixSeconds {
    UnixSeconds(now.0.saturating_add(lease.as_secs().max(1)))
}

impl Store {
    /// Creates the vault, its key file (enrolling `factor` for the standard
    /// and guarded tiers, if given), an offline recovery key at
    /// `recovery_out` and the anchor. All or nothing: on any failure,
    /// everything it created is removed again.
    pub fn init<R: CryptoRng + ?Sized>(
        paths: Paths,
        recovery_out: &Path,
        factor: Option<&dyn HardwareFactor>,
        rng: &mut R,
    ) -> Result<Self, Error> {
        if [&paths.key, &paths.anchor, &paths.vault, &recovery_out.to_owned()]
            .iter()
            .any(|path| path.exists())
        {
            return Err(Error::AlreadyInitialized);
        }
        [&paths.key, &paths.anchor]
            .iter()
            .filter_map(|path| path.parent())
            .try_for_each(std::fs::create_dir_all)
            .map_err(crate::fs::io("create the node state directory"))?;
        let mut undo = Undo(Vec::new());
        let recovery = KeyFile::new(recovery_out.to_owned(), None)
            .create(rng)?
            .node
            .into_recovery()?;
        undo.file(recovery_out);
        let fresh = KeyFile::new(paths.key.clone(), factor).create(rng)?;
        undo.file(&paths.key);
        crate::fs::create_private_dir(&paths.vault)?;
        undo.dir(&paths.vault);
        let everyday = fresh.node.everyday();
        let recipients = recipients(&fresh, entry(Role::Recovery, &recovery));
        let dir = FsDir::exclusive(&paths.vault, WRITER_WAIT)?;
        let vault = Vault::create(
            dir,
            backend(&recipients)?,
            &everyday,
            IndexKey::derive(&recovery),
            recipients,
            rng,
        )?;
        crate::fs::write_new(&paths.anchor, &crate::encode_anchor(vault.epoch(), &everyday), 0o600)?;
        undo.file(&paths.anchor);
        undo.finish();
        Ok(Self {
            paths,
            everyday,
            factor: factor.is_some(),
        })
    }

    /// Unlocks the everyday tier from the key file, checking that the vault
    /// opens and has not been rolled back. Never prompts.
    pub fn unlock(paths: Paths) -> Result<Self, Error> {
        let node = KeyFile::new(paths.key.clone(), None).read()?;
        let store = Self {
            everyday: node.everyday(),
            factor: node.factor().is_some(),
            paths,
        };
        store.read()?;
        Ok(store)
    }

    fn read(&self) -> Result<Vault<XWing, FsDir<Shared>>, Error> {
        let vault = Vault::open(FsDir::shared(&self.paths.vault)?, &self.everyday, backend)?;
        self.check_anchor(&vault)?;
        Ok(vault)
    }

    fn write(&self) -> Result<Vault<XWing, FsDir<Exclusive>>, Error> {
        let vault = Vault::open(
            FsDir::exclusive(&self.paths.vault, WRITER_WAIT)?,
            &self.everyday,
            backend,
        )?;
        self.check_anchor(&vault)?;
        Ok(vault)
    }

    fn check_anchor<D: crate::Dir>(&self, vault: &Vault<XWing, D>) -> Result<(), Error> {
        let anchor = crate::fs::read(&self.paths.anchor, ANCHOR_LIMIT)?;
        crate::check_anchor(anchor.as_deref(), &self.everyday, vault.epoch())
    }

    fn advance_anchor<D: crate::Dir>(&self, vault: &Vault<XWing, D>) -> Result<(), Error> {
        crate::fs::replace(
            &self.paths.anchor,
            &crate::encode_anchor(vault.epoch(), &self.everyday),
            0o600,
        )
        .map_err(|_| Error::AnchorNotAdvanced)
    }

    /// A standard session lasting `lease` from `now`. When the key file gates
    /// standard behind a device, this is one confirmation on `factor`, and
    /// without `factor` it is [`Error::Locked`]: only a caller acting for the
    /// operator holds the factor. Otherwise it reads the key file and never
    /// prompts; such a caller should open one per use and drop it.
    pub fn unlock_standard(
        &self,
        factor: Option<&dyn HardwareFactor>,
        now: UnixSeconds,
        lease: Duration,
    ) -> Result<Session, Error> {
        self.unlock_standard_with_clock(factor, lease, || now)
    }

    /// Starts the lease after the hardware gesture, if one was needed.
    pub fn unlock_standard_with_clock(
        &self,
        factor: Option<&dyn HardwareFactor>,
        lease: Duration,
        now: impl FnOnce() -> UnixSeconds,
    ) -> Result<Session, Error> {
        let node = KeyFile::new(self.paths.key.clone(), None).read()?;
        if node.standard_needs_factor() && factor.is_none() {
            return Err(Error::Locked);
        }
        Ok(Session {
            key: node.standard(factor)?,
            expires: expiry(now(), lease),
        })
    }

    /// One confirmation on `factor`, good for one guarded use.
    pub fn presence(&self, factor: &dyn HardwareFactor) -> Result<Presence, Error> {
        let node = KeyFile::new(self.paths.key.clone(), None).read()?;
        Ok(Presence {
            key: node.guarded(factor)?,
        })
    }

    /// Whether this node can open guarded secrets at all.
    pub fn has_guarded(&self) -> Result<bool, Error> {
        Ok(KeyFile::new(self.paths.key.clone(), None).read()?.has_guarded())
    }

    /// Opens `name` with `unlock`, runs `use_value` with it, and zeroizes it
    /// before returning `use_value`'s result and the generation read. A
    /// lapsed session is [`Error::Locked`]; a guarded presence is spent
    /// whatever the outcome.
    pub fn with_secret<T>(
        &self,
        name: &SecretName,
        unlock: Unlock<'_>,
        now: UnixSeconds,
        use_value: impl FnOnce(&Secret) -> T,
    ) -> Result<(T, Generation), Error> {
        let (tier, key) = match &unlock {
            Unlock::Everyday => (Tier::Everyday, &self.everyday),
            Unlock::Standard(session) if session.lapsed(now) => return Err(Error::Locked),
            Unlock::Standard(session) => (Tier::Standard, &session.key),
            Unlock::Guarded(presence) => (Tier::Guarded, &presence.key),
        };
        let (secret, generation) = self.read()?.open_secret(name, tier, key)?;
        Ok((use_value(&secret), generation))
    }

    /// Writes `value` under `name` at `tier` if `expect` holds, atomically:
    /// readers see the old value or the new, never a mix. Needs no unlock
    /// beyond the store's (sealing uses public keys), and never changes an
    /// existing secret's tier. For a rotating credential (an OAuth refresh
    /// token), pass the generation `with_secret` returned so a concurrent
    /// rotation is refused with [`Error::Conflict`].
    pub fn put<R: CryptoRng + ?Sized>(
        &self,
        name: SecretName,
        tier: Tier,
        value: &Secret,
        expect: Expect,
        now: UnixSeconds,
        rng: &mut R,
    ) -> Result<Entry, Error> {
        let mut vault = self.write()?;
        let entry = vault.put(name, tier, value, expect, now, rng)?;
        self.advance_anchor(&vault)?;
        Ok(entry)
    }

    /// The key `keys` holds for `tier`, if any (and live).
    fn key_for<'k>(&'k self, tier: Tier, keys: &'k Keys<'_>, now: UnixSeconds) -> Result<&'k RootKey, Error> {
        match tier {
            Tier::Everyday => Ok(&self.everyday),
            Tier::Standard => keys
                .standard
                .filter(|session| !session.lapsed(now))
                .map(|session| &session.key)
                .ok_or(Error::Locked),
            Tier::Guarded => keys
                .guarded
                .as_ref()
                .map(|presence| &presence.key)
                .ok_or(Error::PresenceRequired),
        }
    }

    /// Moves `name` to tier `to`. Needs the unlock of both its current tier
    /// (to read it) and `to`, so it always costs at least what the higher
    /// of the two costs. A guarded presence in `keys` is spent.
    pub fn retier<R: CryptoRng + ?Sized>(
        &self,
        name: &SecretName,
        to: Tier,
        keys: Keys<'_>,
        now: UnixSeconds,
        rng: &mut R,
    ) -> Result<Entry, Error> {
        let mut vault = self.write()?;
        let from = vault.tier(name)?;
        self.key_for(to, &keys, now)?;
        let (value, seen) = vault.open_secret(name, from, self.key_for(from, &keys, now)?)?;
        let entry = vault.retier(name.clone(), seen, to, &value, now, rng)?;
        self.advance_anchor(&vault)?;
        Ok(entry)
    }

    /// Whether the key file has a hardware factor enrolled.
    pub fn has_factor(&self) -> bool {
        self.factor
    }

    /// Names and metadata only.
    pub fn list(&self) -> Result<Vec<(SecretName, Entry)>, Error> {
        Ok(self
            .read()?
            .list()
            .map(|(name, entry)| (name.clone(), entry.clone()))
            .collect())
    }

    pub fn remove(&self, name: &SecretName) -> Result<(), Error> {
        let mut vault = self.write()?;
        vault.remove(name)?;
        self.advance_anchor(&vault)
    }

    /// A new key file (enrolling `factor` afresh, if given) and every secret
    /// resealed for it, so the old key opens nothing afterwards. Reading the
    /// standard and guarded secrets takes their unlocks from `keys` (a
    /// presence is needed only if guarded secrets exist and the old node
    /// had a guarded key).
    pub fn rekey<R: CryptoRng + ?Sized>(
        self,
        factor: Option<&dyn HardwareFactor>,
        keys: Keys<'_>,
        now: UnixSeconds,
        rng: &mut R,
    ) -> Result<Self, Error> {
        let vault = self.write()?;
        let (fresh, staged) = KeyFile::new(self.paths.key.clone(), factor)
            .stage(rng)
            .map_err(staged_error)?;
        let recipients = recipients(&fresh, recovery_entry(vault.recipients())?);
        let next = Store {
            paths: self.paths.clone(),
            everyday: fresh.node.everyday(),
            factor: factor.is_some(),
        };
        let staged = std::cell::Cell::new(Some(staged));
        let old = |tier| self.key_for(tier, &keys, now).ok();
        let result = vault.rekey(
            &old,
            backend(&recipients)?,
            &next.everyday,
            recipients,
            now,
            rng,
            || staged.take().map_or(Ok(()), crate::Staged::commit),
        );
        finish_rekey(result, staged.take()).and_then(|vault| next.advance_anchor(&vault))?;
        Ok(next)
    }

    /// Moves the vault to a new key file using only the offline recovery key
    /// at `recovery_key`, for when the key file or its device is lost. The
    /// recovery key opens every tier; the index is authenticated with its
    /// own MAC. The anchor, MACed with the lost key, cannot be checked and
    /// is replaced.
    pub fn recover<R: CryptoRng + ?Sized>(
        paths: Paths,
        recovery_key: &Path,
        factor: Option<&dyn HardwareFactor>,
        now: UnixSeconds,
        rng: &mut R,
    ) -> Result<Self, Error> {
        let recovery = KeyFile::new(recovery_key.to_owned(), None).read()?.into_recovery()?;
        let dir = FsDir::exclusive(&paths.vault, WRITER_WAIT)?;
        let recovered = Recovered::open(dir, &recovery, backend)?;
        let (fresh, staged) = KeyFile::new(paths.key.clone(), factor)
            .stage(rng)
            .map_err(staged_error)?;
        let recipients = recipients(&fresh, recovery_entry(recovered.recipients())?);
        let next = Store {
            paths,
            everyday: fresh.node.everyday(),
            factor: factor.is_some(),
        };
        let staged = std::cell::Cell::new(Some(staged));
        let result = recovered.rekey(
            &recovery,
            backend(&recipients)?,
            &next.everyday,
            recipients,
            now,
            rng,
            || staged.take().map_or(Ok(()), crate::Staged::commit),
        );
        finish_rekey(result, staged.take()).and_then(|vault| next.advance_anchor(&vault))?;
        Ok(next)
    }
}

fn staged_error(error: Error) -> Error {
    match error {
        Error::AlreadyInitialized => Error::InterruptedRekey,
        other => other,
    }
}

/// A reseal that failed before its commit leaves the old key in charge, so
/// the staged one is removed; after the commit it was already moved in place.
fn finish_rekey<V>(result: Result<V, Error>, staged: Option<crate::Staged>) -> Result<V, Error> {
    result.or_else(|error| {
        if let Some(staged) = staged {
            staged.abandon()?;
        }
        Err(error)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(expires: u64) -> Session {
        Session {
            key: RootKey([9; 32]),
            expires: UnixSeconds(expires),
        }
    }

    /// The default auto-lock: live through the 899th second, gone at the 900th.
    #[test]
    fn a_held_session_lapses_at_its_boundary_and_is_dropped() {
        let touched = UnixSeconds(1_000);
        let mut held = Held::default();
        held.hold(session(expiry(touched, Duration::from_secs(900)).0));
        assert_eq!(held.lapse(touched), Some(900));
        assert!(held.current(UnixSeconds(1_899)).is_some());
        assert_eq!(held.lapse(UnixSeconds(1_899)), Some(1));
        assert!(held.current(UnixSeconds(1_900)).is_none());
        assert!(held.0.is_none(), "the lapsed session (and its key) was dropped");
        held.hold(session(5_000));
        held.lock();
        assert!(held.current(UnixSeconds(0)).is_none());
    }

    /// A zero lease still covers the second it was opened in, never more.
    #[test]
    fn a_zero_lease_serves_only_the_opening_second() {
        let now = UnixSeconds(42);
        let once = session(expiry(now, Duration::ZERO).0);
        assert!(!once.lapsed(now));
        assert!(once.lapsed(UnixSeconds(43)));
    }
}
