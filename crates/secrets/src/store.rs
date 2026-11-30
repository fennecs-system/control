//! The store: what the rest of Control calls. It holds the root key for the
//! process's life (unlock once, e.g. at server start) and opens a secret
//! only for the duration of a closure: open → use → zeroize. Every call takes
//! the directory lock it needs and checks the rollback anchor.
//!
//! A value reaches the caller only as `&Secret` inside [`Store::with_secret`].
//! `Secret` has no `Debug`, `Display`, `Serialize`, `Clone`, `AsRef` or
//! `Deref`, so it cannot be formatted into a log, a page or MCP output, or
//! handed to a container spec, by accident; the one way out is an explicit
//! `expose()` at the point of use (an outbound request header).
use std::path::{Path, PathBuf};
use std::time::Duration;

use rand_core::CryptoRng;

use crate::fs::{Exclusive, FsDir, Shared};
use crate::xwing::{Identity, Recipient, XWing};
use crate::{
    Entry, Error, Expect, Generation, HardwareFactor, IndexKey, KeyFile, KeySource, RecipientEntry, Recovered, Role,
    RootKey, Secret, SecretName, UnixSeconds, Vault,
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

/// An unlocked store. `Debug` shows paths only.
pub struct Store {
    paths: Paths,
    root: RootKey,
    factor: Option<&'static str>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("paths", &self.paths)
            .finish_non_exhaustive()
    }
}

fn backend(root: &RootKey) -> impl FnOnce(&[RecipientEntry]) -> Result<XWing, Error> + '_ {
    move |recipients| XWing::new(Identity::derive(root), parse(recipients)?)
}

fn parse(recipients: &[RecipientEntry]) -> Result<Vec<Recipient>, Error> {
    recipients.iter().map(|entry| Recipient::decode(&entry.key)).collect()
}

/// Every recipient as before, with the root replaced by `root`'s.
fn with_root(recipients: &[RecipientEntry], root: &RootKey) -> Vec<RecipientEntry> {
    let own = Identity::derive(root).recipient().encode();
    recipients
        .iter()
        .map(|entry| match entry.role {
            Role::Root => RecipientEntry {
                role: Role::Root,
                key: own.clone(),
            },
            Role::Recovery => entry.clone(),
        })
        .collect()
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

impl Store {
    /// Creates the vault, its key file (with `factor`, if given), an offline
    /// recovery key at `recovery_out` and the anchor. All or nothing: on any
    /// failure, everything it created is removed again.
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
        let recovery = KeyFile::new(recovery_out.to_owned(), None).create(rng)?;
        undo.file(recovery_out);
        let root = KeyFile::new(paths.key.clone(), factor).create(rng)?;
        undo.file(&paths.key);
        crate::fs::create_private_dir(&paths.vault)?;
        undo.dir(&paths.vault);
        let identity = Identity::derive(&root);
        let recovery_identity = Identity::derive(&recovery);
        let recipients = vec![
            RecipientEntry {
                role: Role::Root,
                key: identity.recipient().encode(),
            },
            RecipientEntry {
                role: Role::Recovery,
                key: recovery_identity.recipient().encode(),
            },
        ];
        let backend = XWing::new(identity, parse(&recipients)?)?;
        let dir = FsDir::exclusive(&paths.vault, WRITER_WAIT)?;
        let vault = Vault::create(dir, backend, &root, IndexKey::derive(&recovery), recipients, rng)?;
        crate::fs::write_new(&paths.anchor, &crate::encode_anchor(vault.epoch(), &root), 0o600)?;
        undo.file(&paths.anchor);
        undo.finish();
        Ok(Self {
            paths,
            root,
            factor: factor.map(|factor| factor.name()),
        })
    }

    /// Unlocks with the key file (and its factor, if it has one), checking
    /// that the vault opens and has not been rolled back.
    pub fn unlock(paths: Paths, factor: Option<&dyn HardwareFactor>) -> Result<Self, Error> {
        let (root, factor) = KeyFile::new(paths.key.clone(), factor).unlock_with_factor()?;
        let store = Self { paths, root, factor };
        store.read()?;
        Ok(store)
    }

    fn read(&self) -> Result<Vault<XWing, FsDir<Shared>>, Error> {
        let vault = Vault::open(FsDir::shared(&self.paths.vault)?, &self.root, backend(&self.root))?;
        self.check_anchor(&vault)?;
        Ok(vault)
    }

    fn write(&self) -> Result<Vault<XWing, FsDir<Exclusive>>, Error> {
        let vault = Vault::open(
            FsDir::exclusive(&self.paths.vault, WRITER_WAIT)?,
            &self.root,
            backend(&self.root),
        )?;
        self.check_anchor(&vault)?;
        Ok(vault)
    }

    fn check_anchor<D: crate::Dir>(&self, vault: &Vault<XWing, D>) -> Result<(), Error> {
        let anchor = crate::fs::read(&self.paths.anchor, ANCHOR_LIMIT)?;
        crate::check_anchor(anchor.as_deref(), &self.root, vault.epoch())
    }

    fn advance_anchor<D: crate::Dir>(&self, vault: &Vault<XWing, D>) -> Result<(), Error> {
        crate::fs::replace(
            &self.paths.anchor,
            &crate::encode_anchor(vault.epoch(), &self.root),
            0o600,
        )
        .map_err(|_| Error::AnchorNotAdvanced)
    }

    /// Opens `name`, runs `use_value` with it, and zeroizes it before
    /// returning `use_value`'s result and the generation that was read.
    pub fn with_secret<T>(
        &self,
        name: &SecretName,
        use_value: impl FnOnce(&Secret) -> T,
    ) -> Result<(T, Generation), Error> {
        let (secret, generation) = self.read()?.open_secret(name)?;
        Ok((use_value(&secret), generation))
    }

    /// Writes `value` under `name` if `expect` holds, atomically: readers see
    /// the old value or the new, never a mix. For a rotating credential (an
    /// OAuth refresh token), pass the generation `with_secret` returned so a
    /// concurrent rotation is refused with [`Error::Conflict`].
    pub fn put<R: CryptoRng + ?Sized>(
        &self,
        name: SecretName,
        value: &Secret,
        expect: Expect,
        now: UnixSeconds,
        rng: &mut R,
    ) -> Result<Entry, Error> {
        let mut vault = self.write()?;
        let entry = vault.put(name, value, expect, now, rng)?;
        self.advance_anchor(&vault)?;
        Ok(entry)
    }

    /// The hardware factor the key file requires, if any.
    pub fn factor(&self) -> Option<&'static str> {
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
    /// resealed for it; the old key opens nothing afterwards.
    pub fn rekey<R: CryptoRng + ?Sized>(
        self,
        factor: Option<&dyn HardwareFactor>,
        now: UnixSeconds,
        rng: &mut R,
    ) -> Result<Self, Error> {
        let vault = self.write()?;
        let (root, staged) = KeyFile::new(self.paths.key.clone(), factor)
            .stage(rng)
            .map_err(staged_error)?;
        let recipients = with_root(vault.recipients(), &root);
        let backend = XWing::new(Identity::derive(&root), parse(&recipients)?)?;
        let next = Store {
            paths: self.paths.clone(),
            root,
            factor: factor.map(|factor| factor.name()),
        };
        let staged = std::cell::Cell::new(Some(staged));
        let result = vault.rekey(backend, &next.root, recipients, now, rng, || {
            staged.take().map_or(Ok(()), crate::Staged::commit)
        });
        finish_rekey(result, staged.take()).and_then(|vault| next.advance_anchor(&vault))?;
        Ok(next)
    }

    /// Moves the vault to a new key file using only the offline recovery key
    /// at `recovery_key`, for when the key file or its device is lost. The
    /// index is authenticated with the recovery key's own MAC. The anchor,
    /// MACed with the lost key, cannot be checked and is replaced.
    pub fn recover<R: CryptoRng + ?Sized>(
        paths: Paths,
        recovery_key: &Path,
        factor: Option<&dyn HardwareFactor>,
        now: UnixSeconds,
        rng: &mut R,
    ) -> Result<Self, Error> {
        let recovery = KeyFile::new(recovery_key.to_owned(), None).unlock()?;
        let dir = FsDir::exclusive(&paths.vault, WRITER_WAIT)?;
        let recovered = Recovered::open(dir, &recovery, backend(&recovery))?;
        let (root, staged) = KeyFile::new(paths.key.clone(), factor)
            .stage(rng)
            .map_err(staged_error)?;
        let recipients = with_root(recovered.recipients(), &root);
        let backend = XWing::new(Identity::derive(&root), parse(&recipients)?)?;
        let next = Store {
            paths,
            root,
            factor: factor.map(|factor| factor.name()),
        };
        let staged = std::cell::Cell::new(Some(staged));
        let result = recovered.rekey(backend, &next.root, recipients, now, rng, || {
            staged.take().map_or(Ok(()), crate::Staged::commit)
        });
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
