//! Values that must never be printed, copied or serialized.
use std::fmt;
use std::io::Read;
use zeroize::Zeroize;

use crate::Error;

/// Largest value the vault stores: a card, a key or a recovery code, not a file.
pub const VALUE_LIMIT: usize = 64 * 1024;

/// A secret value: zeroed on drop, locked in memory where the OS allows, and
/// deliberately without `Clone`, `Debug`, `Display`, `Serialize`, `AsRef`,
/// `Deref` or conversions to strings, so it reaches a log, a page, MCP output
/// or a container spec only through an explicit [`Secret::expose`].
///
/// ```compile_fail
/// fn needs<T: Clone>() {}
/// needs::<control_secrets::Secret>();
/// ```
/// ```compile_fail
/// fn needs<T: std::fmt::Debug>() {}
/// needs::<control_secrets::Secret>();
/// ```
/// ```compile_fail
/// fn needs<T: std::fmt::Display>() {}
/// needs::<control_secrets::Secret>();
/// ```
/// ```compile_fail
/// fn needs<T: serde::Serialize>() {}
/// needs::<control_secrets::Secret>();
/// ```
/// ```compile_fail
/// fn needs<T: AsRef<[u8]>>() {}
/// needs::<control_secrets::Secret>();
/// ```
/// ```compile_fail
/// fn needs<T: std::ops::Deref>() {}
/// needs::<control_secrets::Secret>();
/// ```
/// ```compile_fail
/// fn needs<T: Into<String>>() {}
/// needs::<control_secrets::Secret>();
/// ```
pub struct Secret(Locked);

impl Secret {
    /// Reads at most [`VALUE_LIMIT`] bytes until end of input, into memory
    /// allocated once so no unzeroed copy is left behind by a reallocation.
    /// One trailing newline (`\n` or `\r\n`) is dropped: it comes from the
    /// terminal or `echo`, not from the value.
    pub fn read_from(mut input: impl Read) -> Result<Self, Error> {
        let mut locked = Locked::with_capacity(VALUE_LIMIT + 1);
        let buffer = &mut locked.0;
        buffer.resize(VALUE_LIMIT + 1, 0);
        let mut filled = 0;
        while filled < buffer.len() {
            match input.read(&mut buffer[filled..]) {
                Ok(0) => break,
                Ok(read) => filled += read,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => {
                    return Err(Error::Io {
                        action: "read the value",
                        kind: error.kind(),
                    });
                }
            }
        }
        if filled > VALUE_LIMIT {
            return Err(Error::TooLarge);
        }
        let without_newline = buffer[..filled]
            .strip_suffix(b"\r\n")
            .or_else(|| buffer[..filled].strip_suffix(b"\n"))
            .map_or(filled, <[u8]>::len);
        buffer[without_newline..].zeroize();
        buffer.truncate(without_newline);
        if buffer.is_empty() {
            return Err(Error::Empty);
        }
        Ok(Self(locked))
    }

    /// Moves `source` into a locked buffer and zeroes `source`, for a value
    /// that arrives in memory (a rotated OAuth token from a response body).
    pub fn take(source: &mut [u8]) -> Result<Self, Error> {
        if source.is_empty() {
            return Err(Error::Empty);
        }
        if source.len() > VALUE_LIMIT {
            source.zeroize();
            return Err(Error::TooLarge);
        }
        let mut secret = Self::with_capacity(source.len());
        secret.buffer().extend_from_slice(source);
        source.zeroize();
        Ok(secret)
    }

    /// The value. Callers use it within a scope and never store or log it.
    pub fn expose(&self) -> &[u8] {
        &self.0.0
    }

    /// An empty value whose locked buffer can grow to `capacity` without moving.
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self(Locked::with_capacity(capacity))
    }

    /// The buffer for in-place decryption; it must not grow past its capacity.
    pub(crate) fn buffer(&mut self) -> &mut Vec<u8> {
        &mut self.0.0
    }
}

/// A heap buffer that is `mlock`ed for its life (best effort: a failed lock,
/// for example under a low `RLIMIT_MEMLOCK`, still zeroes on drop) and zeroed,
/// spare capacity included, before it is freed.
struct Locked(Vec<u8>);

impl Locked {
    fn with_capacity(capacity: usize) -> Self {
        let buffer = Vec::with_capacity(capacity);
        memory_lock(&buffer, true);
        Self(buffer)
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        self.0.zeroize();
        memory_lock(&self.0, false);
    }
}

#[cfg(unix)]
fn memory_lock(buffer: &Vec<u8>, lock: bool) {
    if buffer.capacity() == 0 {
        return;
    }
    let (address, length) = (buffer.as_ptr().cast::<libc::c_void>(), buffer.capacity());
    // SAFETY: the range is this Vec's own allocation, which outlives the call.
    unsafe {
        if lock {
            libc::mlock(address, length);
        } else {
            libc::munlock(address, length);
        }
    }
}

#[cfg(not(unix))]
fn memory_lock(_: &Vec<u8>, _: bool) {}

/// The vault's root key: 32 random bytes from a [`crate::KeySource`]. Every
/// other key is derived from it. Zeroed on drop; no `Clone` or `Debug`.
///
/// ```compile_fail
/// fn needs<T: std::fmt::Debug>() {}
/// needs::<control_secrets::RootKey>();
/// ```
pub struct RootKey(pub(crate) [u8; 32]);

impl RootKey {
    /// A fresh key from `rng`.
    pub fn generate<R: rand_core::CryptoRng + ?Sized>(rng: &mut R) -> Self {
        let mut key = [0; 32];
        rng.fill_bytes(&mut key);
        Self(key)
    }
}

impl Drop for RootKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// A secret's name: 1 to 64 of `a-z`, `0-9`, `-`, starting with a letter or
/// digit, so it is always a safe file-name stem and never a path.
///
/// A name that says it holds a card security code (a `-`-separated word
/// `cvc`, `cvv`, `cvc2`, `cvv2`, `cid`, `csc`, or `security-code`) is
/// refused: issuers and card networks require that the code is not kept
/// after authorization, so the vault has no way to hold one by name. A
/// value cannot be checked; a card's code must never be put in its value.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SecretName(String);

impl SecretName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Words that name a card security code.
const SECURITY_CODE: [&str; 6] = ["cvc", "cvv", "cvc2", "cvv2", "cid", "csc"];

fn names_security_code(name: &str) -> bool {
    let words: Vec<&str> = name.split('-').collect();
    words.iter().any(|word| SECURITY_CODE.contains(word)) || words.windows(2).any(|pair| pair == ["security", "code"])
}

impl TryFrom<&str> for SecretName {
    type Error = Error;

    fn try_from(name: &str) -> Result<Self, Error> {
        let valid = (1..=64).contains(&name.len())
            && !name.starts_with('-')
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if valid && names_security_code(name) {
            return Err(Error::SecurityCode);
        }
        valid.then(|| Self(name.to_owned())).ok_or(Error::BadName)
    }
}

impl fmt::Display for SecretName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_one_value_and_drops_the_terminal_newline() {
        let secret = Secret::read_from(&b"4111 1111 1111 1111\n"[..]).unwrap();
        assert_eq!(secret.expose(), b"4111 1111 1111 1111");
        let secret = Secret::read_from(&b"a\r\n"[..]).unwrap();
        assert_eq!(secret.expose(), b"a");
        assert!(matches!(Secret::read_from(&b"\n"[..]), Err(Error::Empty)));
        assert!(matches!(
            Secret::read_from(&vec![b'x'; VALUE_LIMIT + 1][..]),
            Err(Error::TooLarge)
        ));
        assert_eq!(
            Secret::read_from(&vec![b'x'; VALUE_LIMIT][..]).unwrap().expose().len(),
            VALUE_LIMIT
        );
    }

    #[test]
    fn names_are_file_stems_never_paths() {
        assert!(SecretName::try_from("visa-2031").is_ok());
        for bad in ["", "-x", "../x", "a/b", "A", "a.b", "a b", &"x".repeat(65)] {
            assert!(SecretName::try_from(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_card_security_code_cannot_be_named() {
        for code in [
            "cvc",
            "visa-cvv",
            "amex-cid",
            "card-cvv2",
            "visa-security-code",
            "csc-2031",
        ] {
            assert_eq!(SecretName::try_from(code), Err(Error::SecurityCode), "{code}");
        }
        for fine in ["visa", "cvcx", "security", "code", "client-id", "accid"] {
            assert!(SecretName::try_from(fine).is_ok(), "{fine}");
        }
    }

    /// Dropping a key zeroes its bytes in place.
    #[test]
    fn a_dropped_root_key_is_zeroed() {
        let mut key = std::mem::ManuallyDrop::new(RootKey([0x5a; 32]));
        // SAFETY: dropped once, then only its plain bytes are read; the
        // ManuallyDrop keeps the storage alive and `[u8; 32]` has no invalid values.
        unsafe { std::mem::ManuallyDrop::drop(&mut key) };
        assert_eq!(key.0, [0; 32]);
    }
}
