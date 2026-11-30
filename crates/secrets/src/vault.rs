//! The vault: one sealed file per secret generation plus an index that
//! records, per name, the generation and digest of the only file that may be
//! opened. The index is MACed with a key derived from the root key, so
//! sealing (which needs only public keys) cannot forge, swap or roll back an
//! entry; replacing the index file is the single commit point of every write.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use hmac::{Hmac, KeyInit, Mac};
use rand_core::CryptoRng;
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

use crate::{Backend, Error, Generation, Metadata, RootKey, Sealed, Secret, SecretName, UnixSeconds};

const INDEX: &str = "index.json";
const INDEX_LIMIT: usize = 1 << 20;
const SEALED_LIMIT: usize = crate::VALUE_LIMIT + 64 * 1024;
const FORMAT: u32 = 1;

/// The index MAC key, derived from the root key; zeroed on drop.
pub struct IndexKey([u8; 32]);

impl IndexKey {
    pub fn derive(root: &RootKey) -> Self {
        let mut key = [0; 32];
        crate::derive(&root.0, b"control-secrets v1 index mac", &mut key);
        Self(key)
    }

    fn mac(&self) -> Hmac<Sha256> {
        let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(&self.0).expect("HMAC takes any key length");
        mac.update(b"control-secrets index v1\0");
        mac
    }
}

impl Drop for IndexKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Why a recipient is listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// The key the node unlocks with.
    Root,
    /// An offline key that can still open every file if the root key is lost.
    Recovery,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecipientEntry {
    pub role: Role,
    /// The backend's public encoding of the recipient.
    pub key: String,
}

/// What the index knows about one secret. Never holds the value.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    pub generation: Generation,
    pub created: UnixSeconds,
    pub updated: UnixSeconds,
    /// SHA-256 of the sealed file, base64.
    sha256: String,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Body {
    format: u32,
    recipients: Vec<RecipientEntry>,
    secrets: BTreeMap<SecretName, Entry>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Stored {
    /// The body exactly as MACed, so verification never depends on re-encoding.
    body: String,
    mac: String,
}

impl serde::Serialize for SecretName {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> serde::Deserialize<'de> for SecretName {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        SecretName::try_from(text.as_str()).map_err(serde::de::Error::custom)
    }
}

fn base64(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn file_name(name: &SecretName, generation: Generation) -> String {
    format!("{name}.{}.sec", generation.0)
}

fn digest(sealed: &Sealed) -> String {
    base64(&Sha256::digest(&sealed.0))
}

fn encode_index(body: &Body, key: &IndexKey) -> Result<Vec<u8>, Error> {
    let body = serde_json::to_string(body).map_err(|_| Error::Malformed)?;
    let mac = base64(&key.mac().chain_update(body.as_bytes()).finalize().into_bytes());
    serde_json::to_vec_pretty(&Stored { body, mac }).map_err(|_| Error::Malformed)
}

fn decode_index(bytes: &[u8], key: &IndexKey) -> Result<Body, Error> {
    use base64::Engine;
    let stored: Stored = serde_json::from_slice(bytes).map_err(|_| Error::Malformed)?;
    let mac = base64::engine::general_purpose::STANDARD
        .decode(&stored.mac)
        .map_err(|_| Error::Malformed)?;
    // Constant-time comparison; nothing in the body is trusted before this.
    key.mac()
        .chain_update(stored.body.as_bytes())
        .verify_slice(&mac)
        .map_err(|_| Error::Tampered)?;
    let body: Body = serde_json::from_str(&stored.body).map_err(|_| Error::Malformed)?;
    (body.format == FORMAT).then_some(body).ok_or(Error::Malformed)
}

/// The directory capability the vault writes through, so the vault logic runs
/// the same over a real directory or an in-memory one.
pub trait Dir {
    /// The file's bytes, or `None` if it does not exist; refuses past `limit`.
    fn read(&self, file: &str, limit: usize) -> Result<Option<Vec<u8>>, Error>;
    /// Writes a file that must not exist yet, durably.
    fn create(&self, file: &str, bytes: &[u8]) -> Result<(), Error>;
    /// Replaces a file atomically: readers see the old or the new bytes.
    fn replace(&self, file: &str, bytes: &[u8]) -> Result<(), Error>;
    /// Removes a file; a missing file is not an error.
    fn remove(&self, file: &str) -> Result<(), Error>;
}

/// An open vault: its index has been authenticated with the root key.
pub struct Vault<B, D> {
    dir: D,
    backend: B,
    key: IndexKey,
    body: Body,
}

impl<B: Backend, D: Dir> Vault<B, D> {
    /// Starts an empty vault in `dir`; refuses if one exists.
    pub fn create(dir: D, backend: B, key: IndexKey, recipients: Vec<RecipientEntry>) -> Result<Self, Error> {
        if dir.read(INDEX, INDEX_LIMIT)?.is_some() {
            return Err(Error::AlreadyInitialized);
        }
        let body = Body {
            format: FORMAT,
            recipients,
            secrets: BTreeMap::new(),
        };
        dir.create(INDEX, &encode_index(&body, &key)?)?;
        Ok(Self {
            dir,
            backend,
            key,
            body,
        })
    }

    /// Opens the vault in `dir`, authenticating its index with `key`, then
    /// building the backend from the recipients the index lists.
    pub fn open(
        dir: D,
        key: IndexKey,
        backend: impl FnOnce(&[RecipientEntry]) -> Result<B, Error>,
    ) -> Result<Self, Error> {
        let bytes = dir.read(INDEX, INDEX_LIMIT)?.ok_or(Error::NoVault)?;
        let body = decode_index(&bytes, &key)?;
        let backend = backend(&body.recipients)?;
        Ok(Self {
            dir,
            backend,
            key,
            body,
        })
    }

    /// Names and metadata only.
    pub fn list(&self) -> impl Iterator<Item = (&SecretName, &Entry)> {
        self.body.secrets.iter()
    }

    pub fn recipients(&self) -> &[RecipientEntry] {
        &self.body.recipients
    }

    /// Seals `value` under `name`. An existing name is refused unless
    /// `replace`, which writes the next generation and retires the old file.
    pub fn add<R: CryptoRng + ?Sized>(
        &mut self,
        name: SecretName,
        value: &Secret,
        replace: bool,
        now: UnixSeconds,
        rng: &mut R,
    ) -> Result<Entry, Error> {
        let previous = self.body.secrets.get(&name).cloned();
        if previous.is_some() && !replace {
            return Err(Error::Exists(name));
        }
        let meta = Metadata {
            name: name.clone(),
            generation: Generation(previous.as_ref().map_or(1, |entry| entry.generation.0 + 1)),
            created: previous.as_ref().map_or(now, |entry| entry.created),
        };
        let sealed = self.backend.seal(&meta, value, rng)?;
        let entry = self.write(&meta, &sealed, now)?;
        let mut body = self.body.clone();
        body.secrets.insert(name.clone(), entry.clone());
        self.commit(body)?;
        if let Some(previous) = previous {
            self.dir.remove(&file_name(&name, previous.generation))?;
        }
        Ok(entry)
    }

    /// Opens `name`, refusing a file that is not exactly the indexed one.
    pub fn open_secret(&self, name: &SecretName) -> Result<Secret, Error> {
        let (meta, sealed) = self.sealed(name)?;
        self.backend.open(&meta, &sealed)
    }

    /// Forgets `name` in the backend, drops it from the index, removes its file.
    pub fn remove(&mut self, name: &SecretName) -> Result<(), Error> {
        let entry = self
            .body
            .secrets
            .get(name)
            .cloned()
            .ok_or_else(|| Error::Missing(name.clone()))?;
        self.backend.forget(&meta(name, &entry))?;
        let mut body = self.body.clone();
        body.secrets.remove(name);
        self.commit(body)?;
        self.dir.remove(&file_name(name, entry.generation))
    }

    /// Reseals every secret for `backend` (fresh data keys, next generation)
    /// and authenticates the new index with `key`. The new index is the commit
    /// point: until it is written the old vault is intact and `committed` is
    /// not called; right after it, `committed` puts the new key in place
    /// (from then on only the new key opens the index), then the old files
    /// are removed and nothing the old key opens remains.
    pub fn rekey<B2: Backend, R: CryptoRng + ?Sized>(
        self,
        backend: B2,
        key: IndexKey,
        recipients: Vec<RecipientEntry>,
        now: UnixSeconds,
        rng: &mut R,
        committed: impl FnOnce() -> Result<(), Error>,
    ) -> Result<Vault<B2, D>, Error> {
        let secrets = self
            .body
            .secrets
            .iter()
            .map(|(name, entry)| {
                let value = self.open_secret(name)?;
                let next = Metadata {
                    name: name.clone(),
                    generation: Generation(entry.generation.0 + 1),
                    created: entry.created,
                };
                let sealed = backend.seal(&next, &value, rng)?;
                let entry = self.write(&next, &sealed, now)?;
                Ok((name.clone(), entry))
            })
            .collect::<Result<BTreeMap<_, _>, Error>>()?;
        let body = Body {
            format: FORMAT,
            recipients,
            secrets,
        };
        self.dir.replace(INDEX, &encode_index(&body, &key)?)?;
        committed()?;
        self.body
            .secrets
            .iter()
            .try_for_each(|(name, entry)| self.dir.remove(&file_name(name, entry.generation)))?;
        Ok(Vault {
            dir: self.dir,
            backend,
            key,
            body,
        })
    }

    fn sealed(&self, name: &SecretName) -> Result<(Metadata, Sealed), Error> {
        let entry = self
            .body
            .secrets
            .get(name)
            .ok_or_else(|| Error::Missing(name.clone()))?;
        let expected = meta(name, entry);
        let sealed = self
            .dir
            .read(&file_name(name, entry.generation), SEALED_LIMIT)?
            .map(Sealed)
            .ok_or_else(|| Error::Missing(name.clone()))?;
        // Header first, for a precise error on a swapped or restored file; the
        // digest then pins the exact bytes, and the backend authenticates them.
        expected.expect(&self.backend.inspect(&sealed)?)?;
        if digest(&sealed) != entry.sha256 {
            return Err(Error::NotIndexed(name.clone()));
        }
        Ok((expected, sealed))
    }

    fn write(&self, meta: &Metadata, sealed: &Sealed, now: UnixSeconds) -> Result<Entry, Error> {
        // Replace, not create: a file left by an interrupted write is unindexed
        // and safe to overwrite.
        self.dir.replace(&file_name(&meta.name, meta.generation), &sealed.0)?;
        Ok(Entry {
            generation: meta.generation,
            created: meta.created,
            updated: now,
            sha256: digest(sealed),
        })
    }

    fn commit(&mut self, body: Body) -> Result<(), Error> {
        self.dir.replace(INDEX, &encode_index(&body, &self.key)?)?;
        self.body = body;
        Ok(())
    }
}

fn meta(name: &SecretName, entry: &Entry) -> Metadata {
    Metadata {
        name: name.clone(),
        generation: entry.generation,
        created: entry.created,
    }
}

/// A private directory on disk (0700, files 0600).
pub struct FsDir(PathBuf);

impl FsDir {
    /// Creates `path` if needed and makes it owner-only.
    pub fn private(path: &Path) -> Result<Self, Error> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path).map_err(io("create the vault directory"))?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(io("restrict the vault directory"))?;
        Ok(Self(path.to_owned()))
    }

    /// An existing directory, never created; a missing one is [`Error::NoVault`].
    pub fn existing(path: &Path) -> Result<Self, Error> {
        path.is_dir().then(|| Self(path.to_owned())).ok_or(Error::NoVault)
    }
}

fn io(action: &'static str) -> impl Fn(std::io::Error) -> Error {
    move |error| Error::Io {
        action,
        kind: error.kind(),
    }
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::AlreadyExists => Error::AlreadyInitialized,
            kind => Error::Io {
                action: "create a vault file",
                kind,
            },
        })?;
    file.write_all(bytes).map_err(io("write a vault file"))?;
    file.sync_all().map_err(io("sync a vault file"))
}

impl Dir for FsDir {
    fn read(&self, file: &str, limit: usize) -> Result<Option<Vec<u8>>, Error> {
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;
        let opened = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.0.join(file));
        let file = match opened {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(Error::Io {
                    action: "open a vault file",
                    kind: error.kind(),
                });
            }
        };
        let mut bytes = Vec::new();
        file.take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(io("read a vault file"))?;
        (bytes.len() <= limit).then_some(Some(bytes)).ok_or(Error::Malformed)
    }

    fn create(&self, file: &str, bytes: &[u8]) -> Result<(), Error> {
        write_new(&self.0.join(file), bytes)
    }

    fn replace(&self, file: &str, bytes: &[u8]) -> Result<(), Error> {
        let temporary = self.0.join(format!(".{file}.new"));
        self.remove(&format!(".{file}.new"))?;
        write_new(&temporary, bytes)?;
        std::fs::rename(&temporary, self.0.join(file)).map_err(io("replace a vault file"))?;
        // The rename is durable only once the directory entry is synced.
        std::fs::File::open(&self.0)
            .and_then(|dir| dir.sync_all())
            .map_err(io("sync the vault directory"))
    }

    fn remove(&self, file: &str) -> Result<(), Error> {
        match std::fs::remove_file(self.0.join(file)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(Error::Io {
                action: "remove a vault file",
                kind: error.kind(),
            }),
            _ => Ok(()),
        }
    }
}
