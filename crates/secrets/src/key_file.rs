//! Where the root key comes from.
//!
//! [`KeyFile`] is the only source built so far: an owner-only file outside
//! the vault directory. On Linux, systemd `LoadCredentialEncrypted=` seals
//! that same file to the TPM2 and hands it to the service as a private file
//! under `$CREDENTIALS_DIRECTORY`, so a TPM-bound key needs a unit, not code.
//!
//! Hardware sources, still to build, each implement [`KeySource`] and return
//! the same 32-byte [`RootKey`], so vault files never change with them:
//!
//! - **Secure Enclave (macOS)**: a P-256 key created in the enclave with an
//!   access control (`.privateKeyUsage`, plus `.biometryAny` or
//!   `.userPresence` for Touch ID) wraps the root key: ECDH with an
//!   ephemeral key, HKDF, XChaCha20-Poly1305. The enclave key's opaque token
//!   data (not a key; useless off this device) is stored beside the wrapped
//!   root key. Probed with an ad-hoc-signed binary: creating such a key and
//!   recreating it from saved token data in a new process works without
//!   entitlements, while a keychain-stored enclave key is refused (-34018).
//!   Recreation uses the undocumented `toid` attribute; Touch ID use and a
//!   launchd-run server are untested.
//! - **FIDO2 `hmac-secret` / PRF (YubiKey and others)**: the token's HMAC of
//!   a stored salt, with touch, is the wrapping key (as systemd-cryptenroll
//!   does). Symmetric, so the wrap stays post-quantum.
//! - **YubiKey PIV**: P-256 ECDH on the token, as for the Secure Enclave.
//!
//! The P-256 wraps are not post-quantum. A combined source that requires the
//! key file *and* the hardware factor (root key = HKDF over both) keeps a
//! quantum attacker who holds only copied files and public keys out; a
//! hardware-only wrap is acceptable where the wrapped key never leaves the
//! device. Any-of (a lost device) is covered by the vault's recipients: the
//! offline recovery key opens every file. Desktops can unlock with a touch
//! once per process; a headless server needs an unattended source (this key
//! file, or the TPM credential) and must refuse, not wait, for a touch.
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use crate::{Error, RootKey};

const PREFIX: &str = "control-secrets-key-v1:";

/// Yields the vault's root key.
pub trait KeySource {
    fn unlock(&self) -> Result<RootKey, Error>;
}

/// A root key in a file the current user alone can read (mode 0400 or 0600).
pub struct KeyFile(PathBuf);

impl KeyFile {
    pub fn new(path: PathBuf) -> Self {
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Writes `key` to a new file, mode 0400; refuses to overwrite.
    pub fn create(&self, key: &RootKey) -> Result<(), Error> {
        write_key(&self.0, key)
    }

    /// Writes `key` beside the current file as `<path>.next`, to be put in
    /// place by [`Staged::commit`] once the vault has been resealed for it.
    /// An existing `.next` means an earlier rekey was interrupted after or
    /// before its commit; it is refused so neither key is lost.
    pub fn stage(&self, key: &RootKey) -> Result<Staged<'_>, Error> {
        let next = self.next_path();
        write_key(&next, key)?;
        Ok(Staged { file: self, next })
    }

    fn next_path(&self) -> PathBuf {
        let mut next = self.0.clone().into_os_string();
        next.push(".next");
        PathBuf::from(next)
    }
}

/// A staged replacement key file.
pub struct Staged<'a> {
    file: &'a KeyFile,
    next: PathBuf,
}

impl Staged<'_> {
    /// Moves the staged key over the current one.
    pub fn commit(self) -> Result<(), Error> {
        std::fs::rename(&self.next, &self.file.0).map_err(|error| Error::Io {
            action: "replace the key file",
            kind: error.kind(),
        })
    }

    /// Removes the staged key when the reseal failed and the old key still opens the vault.
    pub fn abandon(self) -> Result<(), Error> {
        std::fs::remove_file(&self.next).map_err(|error| Error::Io {
            action: "remove the staged key",
            kind: error.kind(),
        })
    }
}

fn write_key(path: &Path, key: &RootKey) -> Result<(), Error> {
    use base64::Engine;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o400)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::AlreadyExists => Error::AlreadyInitialized,
            kind => Error::Io {
                action: "create the key file",
                kind,
            },
        })?;
    let mut text = Zeroizing::new(String::with_capacity(PREFIX.len() + 45));
    text.push_str(PREFIX);
    base64::engine::general_purpose::STANDARD.encode_string(key.0, &mut text);
    text.push('\n');
    file.write_all(text.as_bytes()).map_err(|error| Error::Io {
        action: "write the key file",
        kind: error.kind(),
    })?;
    file.sync_all().map_err(|error| Error::Io {
        action: "sync the key file",
        kind: error.kind(),
    })
}

impl KeySource for KeyFile {
    fn unlock(&self) -> Result<RootKey, Error> {
        use base64::Engine;
        // O_NOFOLLOW refuses a symlink; the checks run on the opened file, so
        // the file cannot be swapped between check and read.
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&self.0)
            .map_err(|error| match error.raw_os_error() {
                Some(libc::ELOOP) => Error::UnsafeKeyFile("it is a symbolic link"),
                _ => Error::Io {
                    action: "open the key file",
                    kind: error.kind(),
                },
            })?;
        let metadata = file.metadata().map_err(|error| Error::Io {
            action: "inspect the key file",
            kind: error.kind(),
        })?;
        check_metadata(metadata.is_file(), metadata.uid(), metadata.permissions().mode())?;
        let mut text = Zeroizing::new(Vec::with_capacity(128));
        file.take(127).read_to_end(&mut text).map_err(|error| Error::Io {
            action: "read the key file",
            kind: error.kind(),
        })?;
        let encoded = std::str::from_utf8(&text)
            .ok()
            .and_then(|text| text.trim_end().strip_prefix(PREFIX))
            .ok_or(Error::UnsafeKeyFile("it is not a vault key file"))?;
        let mut key = RootKey([0; 32]);
        let decoded = Zeroizing::new(
            base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .map_err(|_| Error::UnsafeKeyFile("it is not a vault key file"))?,
        );
        if decoded.len() != key.0.len() {
            return Err(Error::UnsafeKeyFile("it is not a vault key file"));
        }
        key.0.copy_from_slice(&decoded);
        Ok(key)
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
