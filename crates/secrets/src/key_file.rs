//! Where the root key comes from.
//!
//! [`KeyFile`]: a 32-byte secret in an owner-only file outside the vault
//! directory, optionally combined with a [`HardwareFactor`] that must also be
//! present (all-of): root key = HKDF(file secret ‖ factor output). The
//! factor's record (for the Secure Enclave: the enclave key's opaque token
//! data and public keys, useless off this device) sits in the same file, so
//! replacing both is one atomic rename.
//!
//! Why all-of rather than the hardware alone: the Secure Enclave and YubiKey
//! PIV derive through P-256, which a quantum computer breaks from public
//! values. Requiring the file secret too means copies of the vault alone stay
//! post-quantum; someone who copies the key file *and* has a quantum computer
//! is left facing only a classical factor. Any-of (a lost device) is the
//! offline recovery key, a recipient of every file.
//!
//! On Linux, systemd `LoadCredentialEncrypted=` seals the key file to the
//! TPM2 and hands it to the service under `$CREDENTIALS_DIRECTORY`, so a
//! TPM-bound key needs a unit, not code. Still to build behind
//! [`HardwareFactor`]: FIDO2 `hmac-secret` (symmetric, so post-quantum) and
//! YubiKey PIV.
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use crate::{Error, RootKey};

const PREFIX: &str = "control-secrets-key-v1:";
const FACTOR: &str = "factor-v1:";
const KEY_FILE_LIMIT: usize = 16 * 1024;

/// Yields the vault's root key.
pub trait KeySource {
    fn unlock(&self) -> Result<RootKey, Error>;
}

/// A second factor that must be present to unlock: a device that derives
/// the same 32 bytes from a stored record and nothing else can.
pub trait HardwareFactor {
    /// Stable name recorded in the key file, e.g. `secure-enclave`.
    fn name(&self) -> &'static str;
    /// Creates a device key; returns its record and the bytes it derives.
    fn enroll(&self) -> Result<(Vec<u8>, Zeroizing<[u8; 32]>), Error>;
    /// Derives the bytes from a record `enroll` returned, failing closed.
    fn derive(&self, record: &[u8]) -> Result<Zeroizing<[u8; 32]>, Error>;
}

/// A root key file, with the hardware factor this process can offer.
pub struct KeyFile<'a> {
    path: PathBuf,
    factor: Option<&'a dyn HardwareFactor>,
}

impl<'a> KeyFile<'a> {
    pub fn new(path: PathBuf, factor: Option<&'a dyn HardwareFactor>) -> Self {
        Self { path, factor }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Generates a secret (enrolling the factor, if any), writes a new file
    /// (mode 0400, never overwriting), and returns the root key it yields.
    pub fn create<R: rand_core::CryptoRng + ?Sized>(&self, rng: &mut R) -> Result<RootKey, Error> {
        let (root, text) = self.generate(rng)?;
        crate::fs::write_new(&self.path, text.as_bytes(), 0o400)?;
        Ok(root)
    }

    /// As [`KeyFile::create`], but written beside the current file as
    /// `<path>.next`, to be put in place by [`Staged::commit`] once the vault
    /// has been resealed for it. An existing `.next` means an earlier rekey
    /// was interrupted; it is refused so neither key is lost.
    pub fn stage<R: rand_core::CryptoRng + ?Sized>(&self, rng: &mut R) -> Result<(RootKey, Staged), Error> {
        let next = self.next_path();
        let (root, text) = self.generate(rng)?;
        crate::fs::write_new(&next, text.as_bytes(), 0o400)?;
        Ok((
            root,
            Staged {
                path: self.path.clone(),
                next,
            },
        ))
    }

    fn generate<R: rand_core::CryptoRng + ?Sized>(&self, rng: &mut R) -> Result<(RootKey, Zeroizing<String>), Error> {
        use base64::Engine;
        let secret = RootKey::generate(rng);
        let mut text = Zeroizing::new(String::with_capacity(256));
        text.push_str(PREFIX);
        base64::engine::general_purpose::STANDARD.encode_string(secret.0, &mut text);
        text.push('\n');
        let root = match self.factor {
            None => secret,
            Some(factor) => {
                let (record, output) = factor.enroll()?;
                text.push_str(&format!(
                    "{FACTOR}{}:{}\n",
                    factor.name(),
                    base64::engine::general_purpose::STANDARD.encode(record)
                ));
                combine(&secret, factor.name(), &output)
            }
        };
        Ok((root, text))
    }

    fn next_path(&self) -> PathBuf {
        let mut next = self.path.clone().into_os_string();
        next.push(".next");
        PathBuf::from(next)
    }
}

/// Root key = HKDF(file secret ‖ factor output), labelled by factor.
fn combine(secret: &RootKey, factor: &str, output: &[u8; 32]) -> RootKey {
    let mut input = Zeroizing::new([0; 64]);
    input[..32].copy_from_slice(&secret.0);
    input[32..].copy_from_slice(output);
    let mut root = RootKey([0; 32]);
    crate::derive(
        &input[..],
        format!("control-secrets v1 all-of {factor}").as_bytes(),
        &mut root.0,
    );
    root
}

/// A staged replacement key file.
pub struct Staged {
    path: PathBuf,
    next: PathBuf,
}

impl Staged {
    /// Moves the staged key over the current one.
    pub fn commit(self) -> Result<(), Error> {
        std::fs::rename(&self.next, &self.path).map_err(crate::fs::io("replace the key file"))
    }

    /// Removes the staged key when the reseal failed and the old key still opens the vault.
    pub fn abandon(self) -> Result<(), Error> {
        crate::fs::remove(&self.next)
    }
}

impl KeySource for KeyFile<'_> {
    fn unlock(&self) -> Result<RootKey, Error> {
        self.unlock_with_factor().map(|(root, _)| root)
    }
}

impl KeyFile<'_> {
    /// The root key, and the name of the factor the file required, if any.
    pub fn unlock_with_factor(&self) -> Result<(RootKey, Option<&'static str>), Error> {
        use base64::Engine;
        let not_a_key = Error::UnsafeKeyFile("it is not a vault key file");
        // O_NOFOLLOW refuses a symlink; the checks run on the opened file, so
        // the file cannot be swapped between check and read.
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&self.path)
            .map_err(|error| match error.raw_os_error() {
                Some(libc::ELOOP) => Error::UnsafeKeyFile("it is a symbolic link"),
                _ => Error::Io {
                    action: "open the key file",
                    kind: error.kind(),
                },
            })?;
        let metadata = file.metadata().map_err(crate::fs::io("inspect the key file"))?;
        check_metadata(metadata.is_file(), metadata.uid(), metadata.mode())?;
        let mut text = Zeroizing::new(Vec::with_capacity(KEY_FILE_LIMIT + 1));
        file.take(KEY_FILE_LIMIT as u64)
            .read_to_end(&mut text)
            .map_err(crate::fs::io("read the key file"))?;
        let text = std::str::from_utf8(&text).map_err(|_| Error::UnsafeKeyFile("it is not a vault key file"))?;
        let mut lines = text.lines();
        let encoded = lines
            .next()
            .and_then(|line| line.strip_prefix(PREFIX))
            .ok_or(not_a_key)?;
        let decoded = Zeroizing::new(
            base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .map_err(|_| Error::UnsafeKeyFile("it is not a vault key file"))?,
        );
        let mut secret = RootKey([0; 32]);
        if decoded.len() != secret.0.len() {
            return Err(Error::UnsafeKeyFile("it is not a vault key file"));
        }
        secret.0.copy_from_slice(&decoded);
        match lines.next().map(|line| line.strip_prefix(FACTOR)) {
            None => Ok((secret, None)),
            Some(None) => Err(Error::UnsafeKeyFile("it is not a vault key file")),
            Some(Some(line)) => {
                let (name, record) = line
                    .split_once(':')
                    .ok_or(Error::UnsafeKeyFile("it is not a vault key file"))?;
                let factor = self.factor.filter(|factor| factor.name() == name).ok_or_else(|| {
                    Error::FactorRequired(if name == "secure-enclave" {
                        "secure-enclave"
                    } else {
                        "an unknown factor"
                    })
                })?;
                let record = base64::engine::general_purpose::STANDARD
                    .decode(record)
                    .map_err(|_| Error::UnsafeKeyFile("it is not a vault key file"))?;
                Ok((
                    combine(&secret, factor.name(), &*factor.derive(&record)?),
                    Some(factor.name()),
                ))
            }
        }
    }
}

/// Owner-only regular file owned by the effective user.
fn check_metadata(regular: bool, owner: u32, mode: u32) -> Result<(), Error> {
    if !regular {
        return Err(Error::UnsafeKeyFile("it is not a regular file"));
    }
    // SAFETY: geteuid has no preconditions and cannot fail.
    if owner != unsafe { libc::geteuid() } {
        return Err(Error::UnsafeKeyFile("another user owns it"));
    }
    if mode & 0o077 != 0 {
        return Err(Error::UnsafeKeyFile("group or others can access it; use chmod 400"));
    }
    Ok(())
}
