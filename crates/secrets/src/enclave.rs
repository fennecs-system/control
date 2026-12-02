//! The Secure Enclave factor (macOS, feature `secure-enclave`).
//!
//! Enrolment creates a P-256 key inside the enclave with an access control
//! that requires the user's presence (Touch ID, or the login password as
//! fallback) for every use. The key is *not* stored in the keychain: a
//! keychain-stored enclave key needs a signed binary with a keychain access
//! group (`-34018` otherwise), which a Nix-built `control` is not. Instead its
//! opaque token data, which only this Mac's enclave can use, goes into the
//! key file, and the key is recreated from it at each unlock.
//!
//! **Undocumented dependence.** Reading that token data (the `toid` key
//! attribute) and recreating a key from it (`SecKeyCreateWithData` with
//! `toid` and the enclave token id) are not documented by Apple; CryptoKit's
//! `SecureEnclave.P256…dataRepresentation` is the documented equivalent and
//! presumably uses the same mechanism. Every unlock therefore checks that the
//! recreated key has the enrolled public key and fails closed with a message
//! pointing at `control secrets recover` if an OS update changes this.
//!
//! The derived bytes are ECDH(enclave key, a stored ephemeral public key),
//! through HKDF. This is classical (P-256): see `key_file.rs` for why it is
//! combined with the key file rather than used alone.
//!
//! Each `derive` is one presence check. Two enclave keys are enrolled, one
//! for the standard tier (one check opens a session until its auto-lock) and
//! one for the guarded tier (one check per use); see `key_file.rs`.
//! Without a desktop session nobody can answer the prompt, so unlock refuses
//! at once; with one, an unanswered prompt is abandoned after
//! [`PRESENCE_WAIT`].
use std::time::Duration;

use core_foundation::base::{CFType, TCFType};
use core_foundation::data::CFData;
use core_foundation::dictionary::CFMutableDictionary;
use core_foundation::string::CFString;
use security_framework::access_control::{ProtectionMode, SecAccessControl};
use security_framework::key::{Algorithm, GenerateKeyOptions, KeyType, SecKey, Token};
use security_framework_sys::access_control::{kSecAccessControlPrivateKeyUsage, kSecAccessControlUserPresence};
use security_framework_sys::item::{
    kSecAttrKeyClass, kSecAttrKeyClassPrivate, kSecAttrKeyClassPublic, kSecAttrKeyType,
    kSecAttrKeyTypeECSECPrimeRandom, kSecAttrTokenID, kSecAttrTokenIDSecureEnclave,
};
use security_framework_sys::key::SecKeyCreateWithData;
use zeroize::{Zeroize, Zeroizing};

use crate::{Error, HardwareFactor};

/// How long an unlock waits for a touch before refusing.
pub const PRESENCE_WAIT: Duration = Duration::from_secs(60);
const PUBLIC: usize = 65;
const TOKEN_DATA: &str = "toid";
const RELOAD_FAILED: &str = "the enclave key could not be recreated from its saved token data (macOS may have \
     changed this undocumented mechanism); nothing was decrypted. Unlock with the recovery key: control secrets recover";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Presence {
    Required,
    /// Tests only: lets the enclave be exercised without a touch.
    #[cfg(test)]
    NotRequired,
}

/// The Secure Enclave as a [`HardwareFactor`].
/// Starts a job beside the caller, or says why it could not. The caller's
/// runtime supplies it, so this crate starts no threads of its own.
pub type Start = Box<dyn Fn(Box<dyn FnOnce() + Send>) -> std::io::Result<()> + Send + Sync>;

pub struct SecureEnclave {
    presence: Presence,
    /// Runs the Touch ID wait, which blocks inside Security.framework.
    start: Start,
}

impl SecureEnclave {
    pub fn new(start: Start) -> Self {
        Self {
            presence: Presence::Required,
            start,
        }
    }
}

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SessionGetInfo(session: u32, session_id: *mut u32, attributes: *mut u32) -> i32;
}

/// Whether this process runs in a session with a display, where a Touch ID
/// or password prompt can appear and be answered.
fn has_desktop_session() -> bool {
    const CALLER_SECURITY_SESSION: u32 = u32::MAX;
    const SESSION_HAS_GRAPHIC_ACCESS: u32 = 0x0010;
    let (mut id, mut attributes) = (0, 0);
    // SAFETY: both out-pointers are valid for the call.
    let status = unsafe { SessionGetInfo(CALLER_SECURITY_SESSION, &mut id, &mut attributes) };
    status == 0 && attributes & SESSION_HAS_GRAPHIC_ACCESS != 0
}

fn public_bytes(key: &SecKey) -> Option<Vec<u8>> {
    key.public_key()?
        .external_representation()
        .map(|data| data.bytes().to_vec())
}

fn key_from(data: &[u8], class: core_foundation::string::CFStringRef, token: Option<&CFData>) -> Option<SecKey> {
    let mut attributes = CFMutableDictionary::<CFType, CFType>::new();
    // SAFETY: the constants are valid CFStrings for the program's life; the
    // created key is owned by the returned SecKey.
    unsafe {
        attributes.set(
            CFString::wrap_under_get_rule(kSecAttrKeyType).as_CFType(),
            CFString::wrap_under_get_rule(kSecAttrKeyTypeECSECPrimeRandom).as_CFType(),
        );
        attributes.set(
            CFString::wrap_under_get_rule(kSecAttrKeyClass).as_CFType(),
            CFString::wrap_under_get_rule(class).as_CFType(),
        );
        if let Some(token) = token {
            attributes.set(
                CFString::wrap_under_get_rule(kSecAttrTokenID).as_CFType(),
                CFString::wrap_under_get_rule(kSecAttrTokenIDSecureEnclave).as_CFType(),
            );
            attributes.set(CFString::from_static_string(TOKEN_DATA).as_CFType(), token.as_CFType());
        }
        let mut error = std::ptr::null_mut();
        let key = SecKeyCreateWithData(
            CFData::from_buffer(data).as_concrete_TypeRef(),
            attributes.as_concrete_TypeRef() as _,
            &mut error,
        );
        if key.is_null() {
            if !error.is_null() {
                drop(core_foundation::error::CFError::wrap_under_create_rule(error));
            }
            return None;
        }
        Some(SecKey::wrap_under_create_rule(key))
    }
}

/// Record: token data length (2, BE) | token data | enclave public key | ephemeral public key.
struct Record {
    token: Vec<u8>,
    enclave: Vec<u8>,
    ephemeral: Vec<u8>,
}

impl Record {
    fn encode(&self) -> Vec<u8> {
        let length = u16::try_from(self.token.len()).expect("token data is a few hundred bytes");
        [&length.to_be_bytes()[..], &self.token, &self.enclave, &self.ephemeral].concat()
    }

    fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let malformed = Error::Enclave("the key file's enclave record is malformed");
        let (length, rest) = bytes
            .split_first_chunk::<2>()
            .ok_or(Error::Enclave("the key file's enclave record is malformed"))?;
        let (token, rest) = rest
            .split_at_checked(usize::from(u16::from_be_bytes(*length)))
            .ok_or(Error::Enclave("the key file's enclave record is malformed"))?;
        let (enclave, ephemeral) = rest
            .split_at_checked(PUBLIC)
            .ok_or(Error::Enclave("the key file's enclave record is malformed"))?;
        (ephemeral.len() == PUBLIC)
            .then(|| Self {
                token: token.to_vec(),
                enclave: enclave.to_vec(),
                ephemeral: ephemeral.to_vec(),
            })
            .ok_or(malformed)
    }
}

fn output(shared: &mut [u8], record: &Record) -> Zeroizing<[u8; 32]> {
    let mut out = Zeroizing::new([0; 32]);
    let label = [
        &b"control-secrets v1 secure-enclave "[..],
        &record.enclave,
        &record.ephemeral,
    ]
    .concat();
    crate::derive(shared, &label, &mut out[..]);
    shared.zeroize();
    out
}

impl SecureEnclave {
    fn flags(&self) -> core_foundation::base::CFOptionFlags {
        match self.presence {
            Presence::Required => kSecAccessControlPrivateKeyUsage | kSecAccessControlUserPresence,
            #[cfg(test)]
            Presence::NotRequired => kSecAccessControlPrivateKeyUsage,
        }
    }

    /// Recreates the enclave key from its token data and checks it is the
    /// enrolled one; any failure is [`RELOAD_FAILED`], never a fallback.
    fn reload(record: &Record) -> Result<SecKey, Error> {
        let key = key_from(
            &[],
            unsafe { kSecAttrKeyClassPrivate },
            Some(&CFData::from_buffer(&record.token)),
        )
        .ok_or(Error::Enclave(RELOAD_FAILED))?;
        (public_bytes(&key).as_deref() == Some(&record.enclave[..]))
            .then_some(key)
            .ok_or(Error::Enclave(RELOAD_FAILED))
    }
}

impl HardwareFactor for SecureEnclave {
    fn name(&self) -> &'static str {
        "secure-enclave"
    }

    fn enroll(&self) -> Result<(Vec<u8>, Zeroizing<[u8; 32]>), Error> {
        let access = SecAccessControl::create_with_protection(
            Some(ProtectionMode::AccessibleWhenUnlockedThisDeviceOnly),
            self.flags(),
        )
        .map_err(|_| Error::Enclave("could not create the access control"))?;
        let mut options = GenerateKeyOptions::default();
        options
            .set_key_type(KeyType::ec_sec_prime_random())
            .set_size_in_bits(256)
            .set_token(Token::SecureEnclave)
            .set_access_control(access);
        let enclave = SecKey::new(&options).map_err(|_| Error::Enclave("this Mac has no usable Secure Enclave"))?;
        let attributes = enclave.attributes();
        let token = attributes
            .find(CFString::from_static_string(TOKEN_DATA).as_CFTypeRef() as *const _)
            // SAFETY: a value from the key's own attribute dictionary.
            .map(|value| unsafe { CFType::wrap_under_get_rule(*value as _) })
            .and_then(|value| value.downcast::<CFData>())
            .ok_or(Error::Enclave(RELOAD_FAILED))?;
        let mut software = GenerateKeyOptions::default();
        software
            .set_key_type(KeyType::ec_sec_prime_random())
            .set_size_in_bits(256);
        let ephemeral = SecKey::new(&software).map_err(|_| Error::Enclave("could not create an ephemeral key"))?;
        let enclave_public = enclave
            .public_key()
            .ok_or(Error::Enclave("the enclave key has no public key"))?;
        let mut shared = ephemeral
            .key_exchange(Algorithm::ECDHKeyExchangeStandard, &enclave_public, 32, None)
            .map_err(|_| Error::Enclave("key agreement failed"))?;
        let record = Record {
            token: token.bytes().to_vec(),
            enclave: public_bytes(&enclave).ok_or(Error::Enclave("the enclave key has no public key"))?,
            ephemeral: public_bytes(&ephemeral).ok_or(Error::Enclave("could not create an ephemeral key"))?,
        };
        let expected = output(&mut shared, &record);
        // The ephemeral private key is dropped here and never stored. Prove
        // the saved record works (one presence check) before anything relies on it.
        drop(ephemeral);
        let derived = self.derive(&record.encode())?;
        (derived[..] == expected[..])
            .then(|| (record.encode(), expected))
            .ok_or(Error::Enclave("the reloaded enclave key derived different bytes"))
    }

    fn derive(&self, record: &[u8]) -> Result<Zeroizing<[u8; 32]>, Error> {
        let record = Record::decode(record)?;
        if self.presence == Presence::Required && !has_desktop_session() {
            return Err(Error::Enclave(
                "no desktop session, so nobody can confirm with Touch ID; unlock where someone is at this Mac",
            ));
        }
        let key = Self::reload(&record)?;
        let ephemeral = key_from(&record.ephemeral, unsafe { kSecAttrKeyClassPublic }, None)
            .ok_or(Error::Enclave("the key file's enclave record is malformed"))?;
        // The prompt blocks inside Security.framework; wait for it on a
        // started job so an unanswered prompt ends in a refusal, not a hang.
        let (send, receive) = std::sync::mpsc::channel();
        (self.start)(Box::new(move || {
            let _ = send.send(
                key.key_exchange(Algorithm::ECDHKeyExchangeStandard, &ephemeral, 32, None)
                    .map_err(drop),
            );
        }))
        .map_err(|_| Error::Enclave("the confirmation wait could not start"))?;
        let mut shared = receive
            .recv_timeout(PRESENCE_WAIT)
            .map_err(|_| Error::Enclave("no confirmation within 60 seconds"))?
            .map_err(|_| Error::Enclave("the confirmation was cancelled or failed"))?;
        Ok(output(&mut shared, &record))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests start the wait on a plain thread; Control passes its spawner.
    fn threads() -> SecureEnclave {
        SecureEnclave::new(Box::new(|job| std::thread::Builder::new().spawn(job).map(drop)))
    }

    /// Runs where an enclave exists, without a touch: enrolment, reload in
    /// the same way a new process does, and the fail-closed self-check.
    #[test]
    fn enrols_reloads_and_fails_closed() {
        let enclave = SecureEnclave {
            presence: Presence::NotRequired,
            ..threads()
        };
        let (record, output) = match enclave.enroll() {
            Ok(enrolled) => enrolled,
            Err(Error::Enclave("this Mac has no usable Secure Enclave")) => {
                eprintln!("skipped: this Mac has no usable Secure Enclave");
                return;
            }
            Err(error) => panic!("{error}"),
        };
        assert_eq!(enclave.derive(&record).unwrap()[..], output[..]);
        let mut wrong_key = Record::decode(&record).unwrap();
        wrong_key.enclave[10] ^= 1;
        assert_eq!(
            enclave.derive(&wrong_key.encode()).err(),
            Some(Error::Enclave(RELOAD_FAILED))
        );
        let mut bad_token = Record::decode(&record).unwrap();
        bad_token.token.iter_mut().for_each(|byte| *byte = 0);
        assert_eq!(
            enclave.derive(&bad_token.encode()).err(),
            Some(Error::Enclave(RELOAD_FAILED))
        );
        let mut other_ephemeral = Record::decode(&record).unwrap();
        other_ephemeral.ephemeral = Record::decode(&enclave.enroll().unwrap().0).unwrap().ephemeral;
        assert_ne!(enclave.derive(&other_ephemeral.encode()).unwrap()[..], output[..]);
    }

    /// Needs a person: run once on the Mac, touch the sensor twice (enrol,
    /// then unlock). See the PR for the exact command.
    #[test]
    #[ignore = "needs a Touch ID touch"]
    fn touch_id_round_trip() {
        let enclave = threads();
        eprintln!("Touch the sensor (enrolment check)…");
        let (record, output) = enclave.enroll().unwrap();
        eprintln!("Touch the sensor again (unlock)…");
        assert_eq!(enclave.derive(&record).unwrap()[..], output[..]);
        eprintln!("Now press Cancel on the prompt…");
        assert!(enclave.derive(&record).is_err());
    }

    /// Needs a person: the tiers on the real enclave, in a scratch vault.
    /// Touches: 2 at init (one per tier's device key), 1 to open the
    /// standard session, 1 per guarded use (2 uses), then Cancel once.
    #[test]
    #[ignore = "needs Touch ID touches"]
    fn touch_id_tiers() {
        use crate::{Expect, Paths, Secret, SecretName, Store, Tier, UnixSeconds, Unlock};
        let enclave = threads();
        let root = std::env::temp_dir().join(format!("control-secrets-touch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let paths = Paths {
            vault: root.join("vault"),
            key: root.join("vault.key"),
            anchor: root.join("vault.anchor"),
        };
        let now = UnixSeconds(1_800_000_000);
        let mut rng = crate::system_rng();
        eprintln!("Touch the sensor twice (enrolling the standard and guarded device keys)…");
        let store = Store::init(paths.clone(), &root.join("recovery.key"), Some(&enclave), &mut rng).unwrap();
        for tier in Tier::ALL {
            let value = Secret::read_from(&b"touch-test"[..]).unwrap();
            store
                .put(
                    SecretName::try_from(tier.as_str()).unwrap(),
                    tier,
                    &value,
                    Expect::Absent,
                    now,
                    &mut rng,
                )
                .unwrap();
        }
        let name = |text| SecretName::try_from(text).unwrap();
        let read = |name: &SecretName, unlock| store.with_secret(name, unlock, now, |v| v.expose().to_vec());
        assert!(
            read(&name("everyday"), Unlock::Everyday).is_ok(),
            "everyday needs no touch"
        );
        eprintln!("Touch once (standard session)…");
        let session = store
            .unlock_standard(Some(&enclave), now, std::time::Duration::from_secs(60))
            .unwrap();
        assert!(read(&name("standard"), Unlock::Standard(&session)).is_ok());
        assert!(
            read(&name("standard"), Unlock::Standard(&session)).is_ok(),
            "no second touch"
        );
        for use_number in 1..=2 {
            eprintln!("Touch once (guarded use {use_number})…");
            let presence = store.presence(&enclave).unwrap();
            assert!(read(&name("guarded"), Unlock::Guarded(presence)).is_ok());
        }
        eprintln!("Now press Cancel on the prompt…");
        assert!(store.presence(&enclave).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
