//! An encrypted, post-quantum local vault for values that must never reach
//! an agent or a model: one sealed file per secret, an authenticated index,
//! and per-tier keys from a key file and an optional [`HardwareFactor`].
//!
//! Every secret has a [`Tier`], chosen when it is added and bound into its
//! sealed file, which sets what a use of it costs:
//!
//! - [`Tier::Everyday`]: low-threat values (dev API keys). Readable for as
//!   long as the [`Store`] is unlocked, which reads the key file and never
//!   prompts.
//! - [`Tier::Standard`]: OAuth refresh tokens, production API keys. Each use
//!   needs a [`Session`]. Without a hardware factor a session is a key-file
//!   read for that use; with one it costs a touch and lasts until its
//!   auto-lock. Only code holding the factor can ask for a touch.
//! - [`Tier::Guarded`]: payment cards and the like. Each use consumes a
//!   [`Presence`], which only the hardware factor mints, one touch each. A
//!   node with no hardware factor cannot open guarded secrets at all; they
//!   open only with the offline recovery key.
//!
//! Each tier has its own X-Wing key (see [`key_file`]); a lower tier's key
//! yields nothing about a higher one. The recovery key opens every tier.
//!
//! Depends on no other Control crate. Sealing and opening are pure (bytes,
//! keys and an RNG in, bytes out); the vault logic reaches the directory only
//! through [`Dir`]/[`DirMut`]. [`Store`] is the edge the rest of Control
//! calls: it takes locks, reads the key file and keeps the rollback anchor.
//!
//! There is deliberately no way to format a [`Secret`]: the only reader is
//! [`Secret::expose`], for code that uses the value at the point of use.
use std::fmt;

#[cfg(all(target_os = "macos", feature = "secure-enclave"))]
pub mod enclave;
pub mod fs;
pub mod key_file;
mod secret;
mod store;
mod vault;
pub mod xwing;

pub use key_file::{Fresh, HardwareFactor, KeyFile, NodeKey, Staged};
pub use secret::{RootKey, Secret, SecretName, VALUE_LIMIT};
pub use store::{Held, Keys, Paths, Presence, Session, Store, Unlock};
pub use vault::{
    Dir, DirMut, Entry, Epoch, Expect, IndexKey, RecipientEntry, Recovered, Role, Vault, check_anchor, encode_anchor,
};

/// The operating system's CSPRNG; panics only if the OS cannot supply randomness.
pub fn system_rng() -> impl rand_core::CryptoRng {
    rand_core::UnwrapErr(getrandom::SysRng)
}

/// How many times a secret has been written; bound into the sealed file so an
/// older copy cannot pass for the current one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct Generation(pub u64);

/// Seconds since the Unix epoch, supplied by the caller's clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct UnixSeconds(pub u64);

/// How sensitive a secret is, lowest first; see the crate documentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    Everyday,
    Standard,
    Guarded,
}

impl Tier {
    pub const ALL: [Tier; 3] = [Tier::Everyday, Tier::Standard, Tier::Guarded];

    pub fn as_str(self) -> &'static str {
        match self {
            Tier::Everyday => "everyday",
            Tier::Standard => "standard",
            Tier::Guarded => "guarded",
        }
    }

    /// The byte that stands for the tier in a sealed file's header.
    pub(crate) fn byte(self) -> u8 {
        match self {
            Tier::Everyday => 1,
            Tier::Standard => 2,
            Tier::Guarded => 3,
        }
    }

    pub(crate) fn from_byte(byte: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|tier| tier.byte() == byte)
    }
}

impl TryFrom<&str> for Tier {
    type Error = Error;

    fn try_from(text: &str) -> Result<Self, Error> {
        Self::ALL
            .into_iter()
            .find(|tier| tier.as_str() == text)
            .ok_or(Error::BadTier)
    }
}

impl fmt::Display for Tier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a sealed file says about itself; authenticated, never secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Metadata {
    pub name: SecretName,
    pub generation: Generation,
    pub created: UnixSeconds,
    pub tier: Tier,
}

impl Metadata {
    /// Refuses `found` unless it is this: another name means files were
    /// swapped, another generation that an older copy was restored, another
    /// tier or creation time that the file or the index was altered.
    pub fn expect(&self, found: &Metadata) -> Result<(), Error> {
        if found.name != self.name {
            return Err(Error::Swapped {
                expected: self.name.clone(),
                found: found.name.clone(),
            });
        }
        if found.generation != self.generation {
            return Err(Error::Stale {
                name: self.name.clone(),
                expected: self.generation,
                found: found.generation,
            });
        }
        if found.created != self.created || found.tier != self.tier {
            return Err(Error::Tampered);
        }
        Ok(())
    }
}

/// HKDF-SHA-256 with a distinct label per derived key.
pub(crate) fn derive(input: &[u8], label: &[u8], out: &mut [u8]) {
    hkdf::Hkdf::<sha2::Sha256>::new(None, input)
        .expand(label, out)
        .expect("output lengths here are far below HKDF's limit");
}

/// A sealed value as stored: ciphertext, not secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sealed(pub Vec<u8>);

/// An encryption backend. The vault owns names, versions and files; a backend
/// only turns values into sealed bytes and back, so another scheme (a later
/// age backend, libcrux, a hardware store) is a new implementation, not a
/// change to the vault.
pub trait Backend {
    /// Seals `value` so that only the key of `meta.tier` and the recovery key
    /// can open it, binding `meta` so it cannot be altered or moved to
    /// another name or tier. Needs no private key.
    fn seal<R: rand_core::CryptoRng + ?Sized>(
        &self,
        meta: &Metadata,
        value: &Secret,
        rng: &mut R,
    ) -> Result<Sealed, Error>;
    /// Opens `sealed` with `key` (a tier's key or the recovery key),
    /// refusing unless its authenticated metadata is `expected`.
    fn open(&self, key: &RootKey, expected: &Metadata, sealed: &Sealed) -> Result<Secret, Error>;
    /// Releases anything the backend holds for this secret outside its file.
    fn forget(&self, meta: &Metadata) -> Result<(), Error>;
    /// Reads the metadata without decrypting (unauthenticated until `open`).
    fn inspect(&self, sealed: &Sealed) -> Result<Metadata, Error>;
}

/// Every failure names what went wrong and, at most, a secret's name; no
/// variant can carry a value or key bytes.
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    BadName,
    BadTier,
    /// Card security codes are never stored (see [`SecretName`]).
    SecurityCode,
    Empty,
    TooLarge,
    Malformed,
    /// Authentication failed: the file, a wrap or the index was altered.
    Tampered,
    NotARecipient,
    BadRecipient,
    Swapped {
        expected: SecretName,
        found: SecretName,
    },
    Stale {
        name: SecretName,
        expected: Generation,
        found: Generation,
    },
    /// The file's digest is not the one the authenticated index recorded.
    NotIndexed(SecretName),
    Missing(SecretName),
    Exists(SecretName),
    /// A use presented the unlock of another tier than the secret's.
    WrongTier {
        name: SecretName,
        tier: Tier,
    },
    /// A write would change a secret's tier; only `retier` does that.
    TierChange {
        name: SecretName,
        tier: Tier,
    },
    /// Standard secrets need an unlock first, and only an operator gives one.
    Locked,
    /// Guarded secrets need a hardware presence factor this node does not have.
    NoPresenceFactor,
    /// Resealing guarded secrets needs one presence confirmation.
    PresenceRequired,
    NoVault,
    /// The vault or key file was written by an earlier format.
    OldFormat,
    AlreadyInitialized,
    /// The key file is a symlink, not a regular file, not ours, or readable by others.
    UnsafeKeyFile(&'static str),
    Io {
        action: &'static str,
        kind: std::io::ErrorKind,
    },
    /// Another process holds the write lock.
    Busy,
    /// A write expected another generation: someone else wrote first.
    Conflict {
        name: SecretName,
        expected: Generation,
        found: Option<Generation>,
    },
    AnchorMissing,
    /// The index is older than the last commit this node recorded.
    RolledBack {
        index: u64,
        anchor: u64,
    },
    /// The write committed but the anchor could not be advanced.
    AnchorNotAdvanced,
    /// The key file needs a hardware factor this process did not offer.
    FactorRequired(&'static str),
    /// A `<key>.next` from an interrupted rekey is in the way.
    InterruptedRekey,
    /// The Secure Enclave factor failed; the reason is fixed text.
    Enclave(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadName => f.write_str("a secret name is 1 to 64 of a-z, 0-9 and -, not starting with -"),
            Self::BadTier => f.write_str("a tier is one of everyday, standard or guarded"),
            Self::SecurityCode => f.write_str(
                "card security codes (CVC, CVV, CID) are never stored; they are entered at the point of payment",
            ),
            Self::Empty => f.write_str("the value is empty"),
            Self::TooLarge => write!(f, "the value is larger than {VALUE_LIMIT} bytes"),
            Self::Malformed => f.write_str("the sealed file is not in the vault format"),
            Self::Tampered => f.write_str("authentication failed: the file was altered or the key is wrong"),
            Self::NotARecipient => f.write_str("this key is not a recipient of the file"),
            Self::BadRecipient => f.write_str("invalid recipient list or recipient key"),
            Self::Swapped { expected, found } => write!(f, "the file for {expected} holds {found}: files were swapped"),
            Self::Stale { name, expected, found } => write!(
                f,
                "{name} is generation {} but the index expects {}: an older copy was restored",
                found.0, expected.0
            ),
            Self::NotIndexed(name) => write!(f, "{name} does not match the index: the file was replaced"),
            Self::Missing(name) => write!(f, "no secret named {name}"),
            Self::Exists(name) => write!(f, "{name} already exists; use --replace to write a new generation"),
            Self::WrongTier { name, tier } => write!(f, "{name} is a {tier} secret and needs a {tier} unlock"),
            Self::TierChange { name, tier } => {
                write!(f, "{name} is a {tier} secret; change its tier with control secrets retier")
            }
            Self::Locked => f.write_str("standard secrets are locked; unlock them from the page or the command line"),
            Self::NoPresenceFactor => f.write_str(
                "guarded secrets need a hardware presence factor (control secrets init --secure-enclave); this node has none, so it cannot use them and only the recovery key opens them",
            ),
            Self::PresenceRequired => f.write_str("this needs one presence confirmation for the guarded secrets"),
            Self::NoVault => f.write_str("no vault here; run control secrets init"),
            Self::OldFormat => f.write_str(
                "this vault or key file is from the earlier format without tiers; move the vault directory, key file and anchor aside and run control secrets init again",
            ),
            Self::AlreadyInitialized => f.write_str("a vault or key already exists here"),
            Self::UnsafeKeyFile(reason) => write!(f, "refusing the key file: {reason}"),
            Self::Io { action, kind } => write!(f, "could not {action}: {kind}"),
            Self::Busy => f.write_str("another process is writing the vault; try again"),
            Self::Conflict { name, expected, found } => match found {
                Some(found) => write!(f, "{name} is at generation {} but generation {} was expected: another writer rotated it first", found.0, expected.0),
                None => write!(f, "{name} was removed while generation {} was expected", expected.0),
            },
            Self::AnchorMissing => f.write_str("the rollback anchor is missing; if the node state was lost, run control secrets recover"),
            Self::RolledBack { index, anchor } => write!(f, "the vault index is at epoch {index} but this node last committed epoch {anchor}: the vault directory was restored from an older copy"),
            Self::AnchorNotAdvanced => f.write_str("the write committed, but the rollback anchor could not be updated"),
            Self::FactorRequired(factor) => write!(f, "this key file also needs {factor}, which this build or process cannot offer"),
            Self::InterruptedRekey => f.write_str("a <key>.next file from an interrupted rekey exists; if the vault opens with it, move it over the key file, otherwise remove it"),
            Self::Enclave(reason) => write!(f, "Secure Enclave: {reason}"),
        }
    }
}

impl std::error::Error for Error {}
