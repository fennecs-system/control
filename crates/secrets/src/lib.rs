//! An encrypted, post-quantum local vault for values that must never reach
//! an agent or a model: one sealed file per secret, an authenticated index,
//! and a root key from a pluggable [`KeySource`].
//!
//! Depends on no other Control crate. Sealing and opening are pure (bytes,
//! keys and an RNG in, bytes out); the directory and key file are reached
//! only through [`Dir`] and [`KeySource`], which the caller passes in.
//!
//! There is deliberately no way to format a [`Secret`]: the only reader is
//! [`Secret::expose`], for code that uses the value at the point of use.
use std::fmt;

mod key_file;
mod secret;
mod vault;
pub mod xwing;

pub use key_file::{KeyFile, KeySource, Staged};
pub use secret::{RootKey, Secret, SecretName, VALUE_LIMIT};
pub use vault::{Dir, Entry, FsDir, IndexKey, RecipientEntry, Role, Vault};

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

/// What a sealed file says about itself; authenticated, never secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Metadata {
    pub name: SecretName,
    pub generation: Generation,
    pub created: UnixSeconds,
}

impl Metadata {
    /// Refuses `found` unless it is this: another name means files were
    /// swapped, another generation that an older copy was restored.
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
        if found.created != self.created {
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
    /// Seals `value` so that only this backend's recipients can open it,
    /// binding `meta` so it cannot be altered or moved to another name.
    fn seal<R: rand_core::CryptoRng + ?Sized>(
        &self,
        meta: &Metadata,
        value: &Secret,
        rng: &mut R,
    ) -> Result<Sealed, Error>;
    /// Opens `sealed`, refusing unless its authenticated metadata is `expected`.
    fn open(&self, expected: &Metadata, sealed: &Sealed) -> Result<Secret, Error>;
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
    NoVault,
    AlreadyInitialized,
    /// The key file is a symlink, not a regular file, not ours, or readable by others.
    UnsafeKeyFile(&'static str),
    Io {
        action: &'static str,
        kind: std::io::ErrorKind,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadName => f.write_str("a secret name is 1 to 64 of a-z, 0-9 and -, not starting with -"),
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
            Self::NoVault => f.write_str("no vault here; run control secrets init"),
            Self::AlreadyInitialized => f.write_str("a vault or key already exists here"),
            Self::UnsafeKeyFile(reason) => write!(f, "refusing the key file: {reason}"),
            Self::Io { action, kind } => write!(f, "could not {action}: {kind}"),
        }
    }
}

impl std::error::Error for Error {}
