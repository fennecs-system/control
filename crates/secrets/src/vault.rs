//! The vault: one sealed file per secret generation plus an index that
//! records, per name, the generation and digest of the only file that may be
//! opened. The index carries two MACs, one under a key derived from the root
//! key and one under a key derived from the recovery key, so either holder
//! can authenticate it while sealing (which needs only public keys) cannot
//! forge, swap or roll back an entry. Replacing the index is the single
//! commit point of every write, and each commit raises the index's epoch,
//! which an anchor kept outside the directory checks against restores.
use std::collections::BTreeMap;

use chacha20poly1305::aead::AeadInOut;
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hmac::{Hmac, KeyInit, Mac};
use rand_core::CryptoRng;
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, Zeroizing};

use crate::{Backend, Error, Generation, Metadata, RootKey, Sealed, Secret, SecretName, Tier, UnixSeconds};

const INDEX: &str = "index.json";
const INDEX_LIMIT: usize = 1 << 20;
const SEALED_LIMIT: usize = crate::VALUE_LIMIT + 64 * 1024;
const FORMAT: u32 = 2;

/// An index MAC key, derived from a root or recovery key; zeroed on drop.
pub struct IndexKey([u8; 32]);

impl IndexKey {
    pub fn derive(root: &RootKey) -> Self {
        let mut key = [0; 32];
        crate::derive(&root.0, b"control-secrets v2 index mac", &mut key);
        Self(key)
    }

    fn mac(&self, domain: &[u8]) -> Hmac<Sha256> {
        let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(&self.0).expect("HMAC takes any key length");
        mac.update(domain);
        mac
    }
}

impl Drop for IndexKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// The recovery MAC key travels in the index wrapped under this key, so a
/// root-key holder can keep the recovery MAC current without the offline key.
fn wrap_key(root: &RootKey) -> Zeroizing<[u8; 32]> {
    let mut key = Zeroizing::new([0; 32]);
    crate::derive(&root.0, b"control-secrets v2 recovery mac wrap", &mut key[..]);
    key
}

const WRAP_AAD: &[u8] = b"control-secrets v2 recovery index key";

fn wrap_recovery<R: CryptoRng + ?Sized>(root: &RootKey, recovery: &IndexKey, rng: &mut R) -> String {
    let mut nonce = [0; 24];
    rng.fill_bytes(&mut nonce);
    let mut buffer = Vec::with_capacity(32 + 16);
    buffer.extend_from_slice(&recovery.0);
    XChaCha20Poly1305::new_from_slice(&wrap_key(root)[..])
        .expect("32-byte key")
        .encrypt_in_place(&XNonce::from(nonce), WRAP_AAD, &mut buffer)
        .expect("short input");
    base64(&[&nonce[..], &buffer].concat())
}

fn unwrap_recovery(root: &RootKey, wrapped: &str) -> Result<IndexKey, Error> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(wrapped)
        .map_err(|_| Error::Malformed)?;
    let (nonce, sealed) = bytes.split_first_chunk::<24>().ok_or(Error::Malformed)?;
    let mut buffer = Zeroizing::new(sealed.to_vec());
    XChaCha20Poly1305::new_from_slice(&wrap_key(root)[..])
        .expect("32-byte key")
        .decrypt_in_place(&XNonce::from(*nonce), WRAP_AAD, &mut *buffer)
        .map_err(|_| Error::Tampered)?;
    let key: [u8; 32] = buffer.as_slice().try_into().map_err(|_| Error::Malformed)?;
    Ok(IndexKey(key))
}

/// Why a recipient is listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// The node's key for one tier.
    Node(Tier),
    /// An offline key that can still open every file if the node's key is lost.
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
    pub tier: Tier,
    pub generation: Generation,
    pub created: UnixSeconds,
    pub updated: UnixSeconds,
    /// SHA-256 of the sealed file, base64.
    sha256: String,
}

/// What a write expects to find, so concurrent rotations (an OAuth refresh
/// token replaced by two refreshes at once) cannot silently overwrite each other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expect {
    /// The name must be new.
    Absent,
    /// The name must be at exactly this generation.
    Current(Generation),
    /// Create or replace whatever is there.
    Any,
}

/// How many commits the index has seen; checked against an anchor kept
/// outside the vault directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct Epoch(pub u64);

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Body {
    format: u32,
    epoch: Epoch,
    recipients: Vec<RecipientEntry>,
    /// The recovery MAC key, wrapped under the root key.
    recovery_mac_key: String,
    secrets: BTreeMap<SecretName, Entry>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Stored {
    /// The body exactly as MACed, so verification never depends on re-encoding.
    body: String,
    root_mac: String,
    recovery_mac: String,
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

const ROOT_DOMAIN: &[u8] = b"control-secrets index v2 root\0";
const RECOVERY_DOMAIN: &[u8] = b"control-secrets index v2 recovery\0";

/// Both MAC keys: whoever writes the index must keep both MACs valid.
struct MacKeys {
    root: IndexKey,
    recovery: IndexKey,
}

fn encode_index(body: &Body, keys: &MacKeys) -> Result<Vec<u8>, Error> {
    let body = serde_json::to_string(body).map_err(|_| Error::Malformed)?;
    let tag = |key: &IndexKey, domain| base64(&key.mac(domain).chain_update(body.as_bytes()).finalize().into_bytes());
    let (root_mac, recovery_mac) = (tag(&keys.root, ROOT_DOMAIN), tag(&keys.recovery, RECOVERY_DOMAIN));
    serde_json::to_vec_pretty(&Stored {
        body,
        root_mac,
        recovery_mac,
    })
    .map_err(|_| Error::Malformed)
}

/// Which key authenticates the index on open.
#[derive(Clone, Copy)]
enum Holder {
    Root,
    Recovery,
}

fn decode_index(bytes: &[u8], key: &IndexKey, holder: Holder) -> Result<Body, Error> {
    use base64::Engine;
    let stored: Stored = serde_json::from_slice(bytes).map_err(|_| Error::Malformed)?;
    let (mac, domain) = match holder {
        Holder::Root => (&stored.root_mac, ROOT_DOMAIN),
        Holder::Recovery => (&stored.recovery_mac, RECOVERY_DOMAIN),
    };
    let mac = base64::engine::general_purpose::STANDARD
        .decode(mac)
        .map_err(|_| Error::Malformed)?;
    // Constant-time comparison; nothing in the body is trusted before this.
    key.mac(domain)
        .chain_update(stored.body.as_bytes())
        .verify_slice(&mac)
        .map_err(|_| Error::Tampered)?;
    let body: Body = serde_json::from_str(&stored.body).map_err(|_| Error::Malformed)?;
    (body.format == FORMAT).then_some(body).ok_or(Error::Malformed)
}

/// The anchor: the highest epoch this node has committed, MACed with the
/// root key and kept outside the vault directory. An index older than its
/// anchor was restored from an earlier copy.
pub fn encode_anchor(epoch: Epoch, root: &RootKey) -> Vec<u8> {
    format!("{} {}\n", epoch.0, base64(&anchor_mac(epoch, root))).into_bytes()
}

fn anchor_hmac(epoch: Epoch, root: &RootKey) -> Hmac<Sha256> {
    let mut key = Zeroizing::new([0; 32]);
    crate::derive(&root.0, b"control-secrets v2 anchor mac", &mut key[..]);
    <Hmac<Sha256> as KeyInit>::new_from_slice(&key[..])
        .expect("HMAC takes any key length")
        .chain_update(epoch.0.to_be_bytes())
}

fn anchor_mac(epoch: Epoch, root: &RootKey) -> Vec<u8> {
    anchor_hmac(epoch, root).finalize().into_bytes().to_vec()
}

/// Refuses an index whose epoch is below the anchor's, an altered anchor, or
/// a missing one (a vault always has one from `init` on).
pub fn check_anchor(anchor: Option<&[u8]>, root: &RootKey, index: Epoch) -> Result<(), Error> {
    use base64::Engine;
    let text = std::str::from_utf8(anchor.ok_or(Error::AnchorMissing)?).map_err(|_| Error::Malformed)?;
    let (epoch, mac) = text.trim_end().split_once(' ').ok_or(Error::Malformed)?;
    let epoch = Epoch(epoch.parse().map_err(|_| Error::Malformed)?);
    let mac = base64::engine::general_purpose::STANDARD
        .decode(mac)
        .map_err(|_| Error::Malformed)?;
    anchor_hmac(epoch, root)
        .verify_slice(&mac)
        .map_err(|_| Error::Tampered)?;
    if epoch > index {
        return Err(Error::RolledBack {
            index: index.0,
            anchor: epoch.0,
        });
    }
    Ok(())
}

/// Reading the directory the vault lives in.
pub trait Dir {
    /// The file's bytes, or `None` if it does not exist; refuses past `limit`.
    fn read(&self, file: &str, limit: usize) -> Result<Option<Vec<u8>>, Error>;
}

/// Writing it. Only a directory held under an exclusive lock implements
/// this, so no two writers can interleave.
pub trait DirMut: Dir {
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
    keys: MacKeys,
    body: Body,
}

/// A vault opened with the recovery key: readable, and able only to move
/// everything to a new root key.
pub struct Recovered<B, D> {
    dir: D,
    backend: B,
    recovery: IndexKey,
    body: Body,
}

impl<B: Backend, D: DirMut> Vault<B, D> {
    /// Starts an empty vault in `dir`; refuses if one exists. `root` is the
    /// key the index is authenticated with (the node's everyday key).
    pub fn create<R: CryptoRng + ?Sized>(
        dir: D,
        backend: B,
        root: &RootKey,
        recovery: IndexKey,
        recipients: Vec<RecipientEntry>,
        rng: &mut R,
    ) -> Result<Self, Error> {
        if dir.read(INDEX, INDEX_LIMIT)?.is_some() {
            return Err(Error::AlreadyInitialized);
        }
        let body = Body {
            format: FORMAT,
            epoch: Epoch(1),
            recipients,
            recovery_mac_key: wrap_recovery(root, &recovery, rng),
            secrets: BTreeMap::new(),
        };
        let keys = MacKeys {
            root: IndexKey::derive(root),
            recovery,
        };
        dir.create(INDEX, &encode_index(&body, &keys)?)?;
        Ok(Self {
            dir,
            backend,
            keys,
            body,
        })
    }

    /// Seals `value` under `name` at `tier` if `expect` holds, as the next
    /// generation, and retires the previous file. Sealing needs only public
    /// keys, so no tier has to be unlocked; an existing secret keeps its
    /// tier ([`Error::TierChange`] otherwise; see [`Vault::retier`]).
    pub fn put<R: CryptoRng + ?Sized>(
        &mut self,
        name: SecretName,
        tier: Tier,
        value: &Secret,
        expect: Expect,
        now: UnixSeconds,
        rng: &mut R,
    ) -> Result<Entry, Error> {
        match self.body.secrets.get(&name) {
            Some(entry) if entry.tier != tier => Err(Error::TierChange { name, tier: entry.tier }),
            _ => self.write_generation(name, tier, value, expect, now, rng),
        }
    }

    /// Moves `name` to `tier`: `value` (read by the caller with the old
    /// tier's unlock) is sealed afresh for the new one, as the next generation.
    pub fn retier<R: CryptoRng + ?Sized>(
        &mut self,
        name: SecretName,
        seen: Generation,
        tier: Tier,
        value: &Secret,
        now: UnixSeconds,
        rng: &mut R,
    ) -> Result<Entry, Error> {
        self.write_generation(name, tier, value, Expect::Current(seen), now, rng)
    }

    fn write_generation<R: CryptoRng + ?Sized>(
        &mut self,
        name: SecretName,
        tier: Tier,
        value: &Secret,
        expect: Expect,
        now: UnixSeconds,
        rng: &mut R,
    ) -> Result<Entry, Error> {
        let previous = self.body.secrets.get(&name).cloned();
        let found = previous.as_ref().map(|entry| entry.generation);
        match (expect, found) {
            (Expect::Absent, Some(_)) => return Err(Error::Exists(name)),
            (Expect::Current(expected), found) if found != Some(expected) => {
                return Err(Error::Conflict { name, expected, found });
            }
            _ => {}
        }
        let meta = Metadata {
            name: name.clone(),
            generation: Generation(found.map_or(1, |generation| generation.0 + 1)),
            created: previous.as_ref().map_or(now, |entry| entry.created),
            tier,
        };
        let sealed = self.backend.seal(&meta, value, rng)?;
        let entry = write(&self.dir, &meta, &sealed, now)?;
        let mut body = self.body.clone();
        body.secrets.insert(name.clone(), entry.clone());
        self.commit(body)?;
        if let Some(previous) = previous {
            self.dir.remove(&file_name(&name, previous.generation))?;
        }
        Ok(entry)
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

    /// Reseals every secret for `backend` under `root`, opening each with
    /// its tier's key from `keys`; see [`reseal`].
    #[allow(clippy::too_many_arguments)]
    pub fn rekey<'k, B2: Backend, R: CryptoRng + ?Sized>(
        self,
        keys: &dyn Fn(Tier) -> Option<&'k RootKey>,
        backend: B2,
        root: &RootKey,
        recipients: Vec<RecipientEntry>,
        now: UnixSeconds,
        rng: &mut R,
        committed: impl FnOnce() -> Result<(), Error>,
    ) -> Result<Vault<B2, D>, Error> {
        let Self {
            dir,
            backend: old,
            keys: mac,
            body,
        } = self;
        reseal(
            dir,
            Old {
                backend: &old,
                body: &body,
                keys,
            },
            backend,
            root,
            mac.recovery,
            recipients,
            now,
            rng,
            committed,
        )
    }

    fn commit(&mut self, mut body: Body) -> Result<(), Error> {
        body.epoch = Epoch(self.body.epoch.0 + 1);
        self.dir.replace(INDEX, &encode_index(&body, &self.keys)?)?;
        self.body = body;
        Ok(())
    }
}

impl<B: Backend, D: Dir> Vault<B, D> {
    /// Opens the vault in `dir`, authenticating its index with `root`, then
    /// building the backend from the recipients the index lists.
    pub fn open(
        dir: D,
        root: &RootKey,
        backend: impl FnOnce(&[RecipientEntry]) -> Result<B, Error>,
    ) -> Result<Self, Error> {
        let bytes = dir.read(INDEX, INDEX_LIMIT)?.ok_or(Error::NoVault)?;
        let own = IndexKey::derive(root);
        let body = decode_index(&bytes, &own, Holder::Root)?;
        let keys = MacKeys {
            root: own,
            recovery: unwrap_recovery(root, &body.recovery_mac_key)?,
        };
        let backend = backend(&body.recipients)?;
        Ok(Self {
            dir,
            backend,
            keys,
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

    pub fn epoch(&self) -> Epoch {
        self.body.epoch
    }

    /// The tier `name` is stored at.
    pub fn tier(&self, name: &SecretName) -> Result<Tier, Error> {
        self.body
            .secrets
            .get(name)
            .map(|entry| entry.tier)
            .ok_or_else(|| Error::Missing(name.clone()))
    }

    /// Opens `name` with `key`, the key of `tier`, refusing a secret of
    /// another tier and a file that is not exactly the indexed one.
    pub fn open_secret(&self, name: &SecretName, tier: Tier, key: &RootKey) -> Result<(Secret, Generation), Error> {
        let stored = self.tier(name)?;
        if stored != tier {
            return Err(Error::WrongTier {
                name: name.clone(),
                tier: stored,
            });
        }
        open_indexed(&self.dir, &self.backend, &self.body, name, key)
    }
}

impl<B: Backend, D: DirMut> Recovered<B, D> {
    /// Authenticates the index with the recovery key alone.
    pub fn open(
        dir: D,
        recovery: &RootKey,
        backend: impl FnOnce(&[RecipientEntry]) -> Result<B, Error>,
    ) -> Result<Self, Error> {
        let bytes = dir.read(INDEX, INDEX_LIMIT)?.ok_or(Error::NoVault)?;
        let key = IndexKey::derive(recovery);
        let body = decode_index(&bytes, &key, Holder::Recovery)?;
        let backend = backend(&body.recipients)?;
        Ok(Self {
            dir,
            backend,
            recovery: key,
            body,
        })
    }

    pub fn list(&self) -> impl Iterator<Item = (&SecretName, &Entry)> {
        self.body.secrets.iter()
    }

    pub fn recipients(&self) -> &[RecipientEntry] {
        &self.body.recipients
    }

    /// Reseals everything under a new node key, opening every tier with
    /// the recovery key; see [`reseal`].
    #[allow(clippy::too_many_arguments)]
    pub fn rekey<B2: Backend, R: CryptoRng + ?Sized>(
        self,
        recovery: &RootKey,
        backend: B2,
        root: &RootKey,
        recipients: Vec<RecipientEntry>,
        now: UnixSeconds,
        rng: &mut R,
        committed: impl FnOnce() -> Result<(), Error>,
    ) -> Result<Vault<B2, D>, Error> {
        let Self {
            dir,
            backend: old,
            recovery: mac,
            body,
        } = self;
        reseal(
            dir,
            Old {
                backend: &old,
                body: &body,
                keys: &|_| Some(recovery),
            },
            backend,
            root,
            mac,
            recipients,
            now,
            rng,
            committed,
        )
    }
}

fn open_indexed<B: Backend, D: Dir>(
    dir: &D,
    backend: &B,
    body: &Body,
    name: &SecretName,
    key: &RootKey,
) -> Result<(Secret, Generation), Error> {
    let entry = body.secrets.get(name).ok_or_else(|| Error::Missing(name.clone()))?;
    let expected = meta(name, entry);
    let sealed = dir
        .read(&file_name(name, entry.generation), SEALED_LIMIT)?
        .map(Sealed)
        .ok_or_else(|| Error::Missing(name.clone()))?;
    // Header first, for a precise error on a swapped or restored file; the
    // digest then pins the exact bytes, and the backend authenticates them.
    expected.expect(&backend.inspect(&sealed)?)?;
    if digest(&sealed) != entry.sha256 {
        return Err(Error::NotIndexed(name.clone()));
    }
    Ok((backend.open(key, &expected, &sealed)?, entry.generation))
}

/// The vault being resealed: its backend, index and a key per tier (`None`
/// where the caller has none, e.g. guarded without a presence confirmation).
struct Old<'a, 'k, B> {
    backend: &'a B,
    body: &'a Body,
    keys: &'a dyn Fn(Tier) -> Option<&'k RootKey>,
}

/// What happens to one secret in a reseal.
enum Step<'k> {
    /// Opened with its tier's key and sealed afresh.
    Reseal(&'k RootKey),
    /// Sealed to the recovery key alone (no node key for its tier existed),
    /// so nothing in it depends on the node key: kept as it is.
    Keep,
}

/// What `entry` needs: a key for its tier if the old node had one.
fn step<'k, B>(old: &Old<'_, 'k, B>, entry: &Entry) -> Result<Step<'k>, Error> {
    let node_had_key = old.body.recipients.iter().any(|r| r.role == Role::Node(entry.tier));
    match ((old.keys)(entry.tier), node_had_key) {
        (Some(key), _) => Ok(Step::Reseal(key)),
        (None, false) => Ok(Step::Keep),
        (None, true) => Err(match entry.tier {
            Tier::Guarded => Error::PresenceRequired,
            Tier::Everyday | Tier::Standard => Error::Locked,
        }),
    }
}

/// Reseals every secret for `backend` (fresh data keys, next generation) and
/// authenticates the new index with `root` (the recovery MAC key carried
/// over). The new index is the commit point: until it is written the old
/// vault is intact and `committed` is not called; right after it, `committed`
/// puts the new key in place (from then on only the new key opens the
/// index), then the old files are removed and nothing the old key opens remains.
#[allow(clippy::too_many_arguments)]
fn reseal<B1: Backend, B2: Backend, D: DirMut, R: CryptoRng + ?Sized>(
    dir: D,
    old: Old<'_, '_, B1>,
    backend: B2,
    root: &RootKey,
    recovery: IndexKey,
    recipients: Vec<RecipientEntry>,
    now: UnixSeconds,
    rng: &mut R,
    committed: impl FnOnce() -> Result<(), Error>,
) -> Result<Vault<B2, D>, Error> {
    let steps = old
        .body
        .secrets
        .iter()
        .map(|(name, entry)| step(&old, entry).map(|step| (name, entry, step)))
        .collect::<Result<Vec<_>, Error>>()?;
    let secrets = steps
        .iter()
        .map(|(name, entry, step)| match step {
            Step::Keep => Ok(((*name).clone(), (*entry).clone())),
            Step::Reseal(key) => {
                let (value, _) = open_indexed(&dir, old.backend, old.body, name, key)?;
                let next = Metadata {
                    generation: Generation(entry.generation.0 + 1),
                    ..meta(name, entry)
                };
                let sealed = backend.seal(&next, &value, rng)?;
                Ok(((*name).clone(), write(&dir, &next, &sealed, now)?))
            }
        })
        .collect::<Result<BTreeMap<_, _>, Error>>()?;
    let body = Body {
        format: FORMAT,
        epoch: Epoch(old.body.epoch.0 + 1),
        recipients,
        recovery_mac_key: wrap_recovery(root, &recovery, rng),
        secrets,
    };
    let keys = MacKeys {
        root: IndexKey::derive(root),
        recovery,
    };
    dir.replace(INDEX, &encode_index(&body, &keys)?)?;
    committed()?;
    steps
        .iter()
        .filter(|(_, _, step)| matches!(step, Step::Reseal(_)))
        .try_for_each(|(name, entry, _)| dir.remove(&file_name(name, entry.generation)))?;
    Ok(Vault {
        dir,
        backend,
        keys,
        body,
    })
}

fn write<D: DirMut>(dir: &D, meta: &Metadata, sealed: &Sealed, now: UnixSeconds) -> Result<Entry, Error> {
    // Replace, not create: a file left by an interrupted write is unindexed
    // and safe to overwrite.
    dir.replace(&file_name(&meta.name, meta.generation), &sealed.0)?;
    Ok(Entry {
        tier: meta.tier,
        generation: meta.generation,
        created: meta.created,
        updated: now,
        sha256: digest(sealed),
    })
}

fn meta(name: &SecretName, entry: &Entry) -> Metadata {
    Metadata {
        name: name.clone(),
        generation: entry.generation,
        created: entry.created,
        tier: entry.tier,
    }
}
