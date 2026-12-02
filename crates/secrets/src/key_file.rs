//! Where each tier's key comes from.
//!
//! [`KeyFile`]: a 32-byte secret in an owner-only file outside the vault
//! directory, and, when a [`HardwareFactor`] was enrolled, one device record
//! for the standard tier and a *separate* one for the guarded tier (for the
//! Secure Enclave: two enclave keys, each needing the user's presence; their
//! records are opaque token data and public keys, useless off this device).
//! Records sit in the same file, so replacing everything is one rename.
//!
//! Each tier's key is HKDF over the file secret, plus that tier's device
//! output where one is enrolled, under a label naming the tier:
//!
//! ```text
//! everyday = HKDF(file secret,                    "… tier everyday")
//! standard = HKDF(file secret ‖ standard device,  "… tier standard all-of <factor>")
//! guarded  = HKDF(file secret ‖ guarded device,   "… tier guarded all-of <factor>")
//! ```
//!
//! HKDF outputs under distinct labels are independent, so holding one tier's
//! key reveals nothing about another's; and the guarded key needs its own
//! device output, so neither the file nor an unlocked standard session gives
//! it. Without a factor, standard is derived from the file alone (a read per
//! use) and there is no guarded key at all: guarded secrets are sealed to
//! the recovery key only.
//!
//! Why all-of rather than the hardware alone: the Secure Enclave and YubiKey
//! PIV derive through P-256, which a quantum computer breaks from public
//! values. Requiring the file secret too means copies of the vault alone stay
//! post-quantum. Any-of (a lost device) is the offline recovery key, a
//! recipient of every file.
//!
//! On Linux, systemd `LoadCredentialEncrypted=` seals the key file to the
//! TPM2 and hands it to the service under `$CREDENTIALS_DIRECTORY`, so a
//! TPM-bound key needs a unit, not code.
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use crate::{Error, RootKey, Tier};

const PREFIX: &str = "control-secrets-key-v2:";
const OLD_PREFIX: &str = "control-secrets-key-v1:";
const KEY_FILE_LIMIT: usize = 16 * 1024;
const NOT_A_KEY: Error = Error::UnsafeKeyFile("it is not a vault key file");

/// A second factor that must be present to unlock: a device that derives
/// the same 32 bytes from a stored record and nothing else can.
pub trait HardwareFactor {
    /// Stable name recorded in the key file, e.g. `secure-enclave`.
    fn name(&self) -> &'static str;
    /// Creates a device key; returns its record and the bytes it derives.
    fn enroll(&self) -> Result<(Vec<u8>, Zeroizing<[u8; 32]>), Error>;
    /// Derives the bytes from a record `enroll` returned, failing closed.
    /// For a presence factor every call is one confirmation.
    fn derive(&self, record: &[u8]) -> Result<Zeroizing<[u8; 32]>, Error>;
}

/// A key file, with the hardware factor to enrol when one is created.
pub struct KeyFile<'a> {
    path: PathBuf,
    factor: Option<&'a dyn HardwareFactor>,
}

/// One tier's device record. Not secret: it only works on its device.
#[derive(Clone)]
struct Enrolment {
    factor: String,
    record: Vec<u8>,
}

impl Enrolment {
    /// The device output, through `offered` if it is the enrolled factor.
    fn derive(&self, offered: Option<&dyn HardwareFactor>) -> Result<(&'static str, Zeroizing<[u8; 32]>), Error> {
        let factor = offered.filter(|factor| factor.name() == self.factor).ok_or_else(|| {
            Error::FactorRequired(if self.factor == "secure-enclave" {
                "secure-enclave"
            } else {
                "an unknown factor"
            })
        })?;
        Ok((factor.name(), factor.derive(&self.record)?))
    }
}

/// A key file's contents: the file secret and the tiers' device records.
/// Short-lived: a [`crate::Store`] keeps only the everyday key it derives.
pub struct NodeKey {
    secret: RootKey,
    standard: Option<Enrolment>,
    guarded: Option<Enrolment>,
}

impl NodeKey {
    /// The everyday tier's key; never needs a device.
    pub fn everyday(&self) -> RootKey {
        tier_key(&self.secret, Tier::Everyday, None)
    }

    /// Whether the standard key needs a device (and so a person) to derive.
    pub fn standard_needs_factor(&self) -> bool {
        self.standard.is_some()
    }

    /// The standard tier's key: from the file alone when no device is
    /// enrolled for it, otherwise one confirmation on `factor`.
    pub fn standard(&self, factor: Option<&dyn HardwareFactor>) -> Result<RootKey, Error> {
        match &self.standard {
            None => Ok(tier_key(&self.secret, Tier::Standard, None)),
            Some(enrolment) => {
                let (name, output) = enrolment.derive(factor)?;
                Ok(tier_key(&self.secret, Tier::Standard, Some((name, &*output))))
            }
        }
    }

    /// Whether a guarded key exists at all on this node.
    pub fn has_guarded(&self) -> bool {
        self.guarded.is_some()
    }

    /// The guarded tier's key: one confirmation on `factor`. A node with no
    /// enrolled device has none.
    pub fn guarded(&self, factor: &dyn HardwareFactor) -> Result<RootKey, Error> {
        let enrolment = self.guarded.as_ref().ok_or(Error::NoPresenceFactor)?;
        let (name, output) = enrolment.derive(Some(factor))?;
        Ok(tier_key(&self.secret, Tier::Guarded, Some((name, &*output))))
    }

    /// The enrolled factor's name, if any.
    pub fn factor(&self) -> Option<&str> {
        self.standard
            .as_ref()
            .or(self.guarded.as_ref())
            .map(|enrolment| enrolment.factor.as_str())
    }

    /// A recovery key file holds a plain secret, used as the key itself.
    pub fn into_recovery(self) -> Result<RootKey, Error> {
        match (&self.standard, &self.guarded) {
            (None, None) => Ok(self.secret),
            _ => Err(Error::UnsafeKeyFile("it is a node key file, not a recovery key")),
        }
    }
}

/// A key file just written, with the gated tiers' keys from enrolment, so
/// the new public keys are known without asking the device again.
pub struct Fresh {
    pub node: NodeKey,
    pub standard: RootKey,
    /// `None` when no factor was enrolled: the node has no guarded key.
    pub guarded: Option<RootKey>,
}

/// HKDF(file secret ‖ device output, label naming the tier and the factor).
fn tier_key(secret: &RootKey, tier: Tier, device: Option<(&str, &[u8; 32])>) -> RootKey {
    let mut input = Zeroizing::new(Vec::with_capacity(64));
    input.extend_from_slice(&secret.0);
    let mut label = format!("control-secrets v2 tier {tier}");
    if let Some((factor, output)) = device {
        input.extend_from_slice(output);
        label.push_str(" all-of ");
        label.push_str(factor);
    }
    let mut key = RootKey([0; 32]);
    crate::derive(&input, label.as_bytes(), &mut key.0);
    key
}

impl<'a> KeyFile<'a> {
    pub fn new(path: PathBuf, factor: Option<&'a dyn HardwareFactor>) -> Self {
        Self { path, factor }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Generates a secret (enrolling the factor twice, once per gated tier),
    /// writes a new file (mode 0400, never overwriting), and returns it.
    pub fn create<R: rand_core::CryptoRng + ?Sized>(&self, rng: &mut R) -> Result<Fresh, Error> {
        let (fresh, text) = self.generate(rng)?;
        crate::fs::write_new(&self.path, text.as_bytes(), 0o400)?;
        Ok(fresh)
    }

    /// As [`KeyFile::create`], but written beside the current file as
    /// `<path>.next`, to be put in place by [`Staged::commit`] once the vault
    /// has been resealed for it. An existing `.next` means an earlier rekey
    /// was interrupted; it is refused so neither key is lost.
    pub fn stage<R: rand_core::CryptoRng + ?Sized>(&self, rng: &mut R) -> Result<(Fresh, Staged), Error> {
        let next = self.next_path();
        let (fresh, text) = self.generate(rng)?;
        crate::fs::write_new(&next, text.as_bytes(), 0o400)?;
        Ok((
            fresh,
            Staged {
                path: self.path.clone(),
                next,
            },
        ))
    }

    fn generate<R: rand_core::CryptoRng + ?Sized>(&self, rng: &mut R) -> Result<(Fresh, Zeroizing<String>), Error> {
        use base64::Engine;
        let secret = RootKey::generate(rng);
        let mut text = Zeroizing::new(String::with_capacity(1024));
        text.push_str(PREFIX);
        base64::engine::general_purpose::STANDARD.encode_string(secret.0, &mut text);
        text.push('\n');
        // Two device keys, so the standard one's session never opens guarded.
        // Each tier's key is derived from enrolment's own output: no extra touch.
        let enrol = |tier: Tier| -> Result<Option<(Enrolment, RootKey)>, Error> {
            self.factor
                .map(|factor| {
                    let (record, output) = factor.enroll()?;
                    Ok((
                        Enrolment {
                            factor: factor.name().to_owned(),
                            record,
                        },
                        tier_key(&secret, tier, Some((factor.name(), &*output))),
                    ))
                })
                .transpose()
        };
        let (standard, guarded) = (enrol(Tier::Standard)?, enrol(Tier::Guarded)?);
        [(Tier::Standard, &standard), (Tier::Guarded, &guarded)]
            .iter()
            .filter_map(|(tier, enrolled)| enrolled.as_ref().map(|(enrolment, _)| (tier, enrolment)))
            .for_each(|(tier, enrolment)| {
                text.push_str(&format!(
                    "{tier}:{}:{}\n",
                    enrolment.factor,
                    base64::engine::general_purpose::STANDARD.encode(&enrolment.record)
                ));
            });
        let (standard_record, standard_key) = standard.map_or_else(
            || (None, tier_key(&secret, Tier::Standard, None)),
            |(enrolment, key)| (Some(enrolment), key),
        );
        let (guarded_record, guarded_key) =
            guarded.map_or((None, None), |(enrolment, key)| (Some(enrolment), Some(key)));
        Ok((
            Fresh {
                standard: standard_key,
                guarded: guarded_key,
                node: NodeKey {
                    secret,
                    standard: standard_record,
                    guarded: guarded_record,
                },
            },
            text,
        ))
    }

    fn next_path(&self) -> PathBuf {
        let mut next = self.path.clone().into_os_string();
        next.push(".next");
        PathBuf::from(next)
    }

    /// Reads the file. Never calls a factor: deriving a gated tier's key is
    /// a separate, explicit step on the returned [`NodeKey`].
    pub fn read(&self) -> Result<NodeKey, Error> {
        use base64::Engine;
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
        let text = std::str::from_utf8(&text).map_err(|_| NOT_A_KEY)?;
        if text.starts_with(OLD_PREFIX) {
            return Err(Error::OldFormat);
        }
        let mut lines = text.lines();
        let encoded = lines
            .next()
            .and_then(|line| line.strip_prefix(PREFIX))
            .ok_or(NOT_A_KEY)?;
        let decoded = Zeroizing::new(
            base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .map_err(|_| NOT_A_KEY)?,
        );
        let mut secret = RootKey([0; 32]);
        if decoded.len() != secret.0.len() {
            return Err(NOT_A_KEY);
        }
        secret.0.copy_from_slice(&decoded);
        let mut key = NodeKey {
            secret,
            standard: None,
            guarded: None,
        };
        lines.try_for_each(|line| {
            let mut fields = line.splitn(3, ':');
            let (tier, factor, record) = (fields.next(), fields.next(), fields.next());
            let enrolment = Enrolment {
                factor: factor.filter(|factor| !factor.is_empty()).ok_or(NOT_A_KEY)?.to_owned(),
                record: base64::engine::general_purpose::STANDARD
                    .decode(record.ok_or(NOT_A_KEY)?)
                    .map_err(|_| NOT_A_KEY)?,
            };
            let slot = match tier.map(Tier::try_from) {
                Some(Ok(Tier::Standard)) => &mut key.standard,
                Some(Ok(Tier::Guarded)) => &mut key.guarded,
                _ => return Err(NOT_A_KEY),
            };
            match slot.replace(enrolment) {
                None => Ok(()),
                Some(_) => Err(NOT_A_KEY),
            }
        })?;
        Ok(key)
    }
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
