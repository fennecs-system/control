//! The X-Wing envelope backend: post-quantum hybrid (X25519 + ML-KEM-768)
//! recipients wrapping a fresh data key per seal, the value under
//! XChaCha20-Poly1305 with its metadata as associated data.
//!
//! File layout (all lengths fixed except the name and the value):
//!
//! ```text
//! MAGIC (16)                         ┐
//! name length (1) | name             │ header: authenticated as associated
//! generation (8, BE) | created (8)   │ data of every wrap and of the value
//! tier (1) | stanza count (1)        ┘
//! per recipient: fingerprint (32) | X-Wing ciphertext (1120)
//!                | wrap nonce (24) | wrapped data key (32 + 16)
//! value nonce (24) | value ciphertext + tag (16)
//! ```
//!
//! The value's associated data is everything before its nonce, so no byte of
//! the header or stanzas can change without the open failing. Pure: bytes,
//! keys and an RNG in, bytes out.
use chacha20poly1305::aead::{AeadInOut, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand_core::CryptoRng;
use sha2::{Digest, Sha256};
use x_wing::{Decapsulate, Decapsulator, Encapsulate, KeyExport};
use zeroize::{Zeroize, Zeroizing};

use crate::vault::Role;
use crate::{Backend, Error, Generation, Metadata, RootKey, Sealed, Secret, SecretName, Tier, UnixSeconds};

const MAGIC: &[u8; 16] = b"control-secret\x00\x02";
const KEM_CIPHERTEXT: usize = x_wing::CIPHERTEXT_SIZE;
const PUBLIC_KEY: usize = x_wing::ENCAPSULATION_KEY_SIZE;
const NONCE: usize = 24;
const TAG: usize = 16;
const DATA_KEY: usize = 32;
const STANZA: usize = 32 + KEM_CIPHERTEXT + NONCE + DATA_KEY + TAG;
const MAX_RECIPIENTS: usize = 16;

/// A recipient's public key, shareable and safe to store in the index.
#[derive(Clone, PartialEq, Eq)]
pub struct Recipient {
    key: x_wing::EncapsulationKey,
    fingerprint: [u8; 32],
}

impl Recipient {
    /// Parses a recipient from [`Recipient::encode`]'s form.
    pub fn decode(text: &str) -> Result<Self, Error> {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(text.strip_prefix("xwing1:").ok_or(Error::BadRecipient)?)
            .map_err(|_| Error::BadRecipient)?;
        Self::from_bytes(&bytes)
    }

    /// `xwing1:` followed by the base64 public key.
    pub fn encode(&self) -> String {
        use base64::Engine;
        format!(
            "xwing1:{}",
            base64::engine::general_purpose::STANDARD.encode(self.key.to_bytes())
        )
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        (bytes.len() == PUBLIC_KEY)
            .then_some(())
            .and_then(|()| x_wing::EncapsulationKey::try_from(bytes).ok())
            .map(|key| Self {
                key,
                fingerprint: Sha256::digest(bytes).into(),
            })
            .ok_or(Error::BadRecipient)
    }
}

impl std::fmt::Debug for Recipient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Recipient({:02x?})", &self.fingerprint[..6])
    }
}

/// A decapsulation key derived from a root key. Never leaves the process.
pub struct Identity {
    key: x_wing::DecapsulationKey,
    public: Recipient,
}

impl Identity {
    /// The X-Wing seed is derived, not the root key itself, so the root key
    /// also yields independent keys for other purposes (the index MAC).
    pub fn derive(root: &RootKey) -> Self {
        let mut seed = Zeroizing::new([0; 32]);
        crate::derive(&root.0, b"control-secrets v1 x-wing identity", &mut seed[..]);
        Self::from_seed(*seed)
    }

    fn from_seed(seed: [u8; 32]) -> Self {
        let key = x_wing::DecapsulationKey::from(seed);
        let public = Recipient::from_bytes(&key.encapsulation_key().to_bytes())
            .expect("an X-Wing key's own public key always parses");
        Self { key, public }
    }

    pub fn recipient(&self) -> &Recipient {
        &self.public
    }
}

/// The backend: seals each value to its tier's recipient and the recovery
/// recipient, and opens with whichever key it is handed. Holds public keys only.
pub struct XWing {
    recipients: Vec<(Role, Recipient)>,
}

impl XWing {
    /// One recipient per role, exactly one of them the recovery key.
    pub fn new(recipients: Vec<(Role, Recipient)>) -> Result<Self, Error> {
        let count = |role: Role| recipients.iter().filter(|(found, _)| *found == role).count();
        let valid = recipients.len() <= MAX_RECIPIENTS
            && count(Role::Recovery) == 1
            && recipients.iter().all(|(role, _)| count(*role) == 1);
        valid.then_some(Self { recipients }).ok_or(Error::BadRecipient)
    }

    /// Who can open a value of `tier`: that tier's key, if this node has
    /// one, and the recovery key. A guarded value on a node without a
    /// presence factor has only the recovery key.
    pub fn recipients_for(&self, tier: Tier) -> Vec<Recipient> {
        self.recipients
            .iter()
            .filter(|(role, _)| *role == Role::Recovery || *role == Role::Node(tier))
            .map(|(_, recipient)| recipient.clone())
            .collect()
    }
}

impl Backend for XWing {
    fn seal<R: CryptoRng + ?Sized>(&self, meta: &Metadata, value: &Secret, rng: &mut R) -> Result<Sealed, Error> {
        seal(meta, value, &self.recipients_for(meta.tier), rng)
    }

    fn open(&self, key: &RootKey, expected: &Metadata, sealed: &Sealed) -> Result<Secret, Error> {
        let (found, secret) = open(sealed, &Identity::derive(key))?;
        expected.expect(&found)?;
        Ok(secret)
    }

    fn forget(&self, _: &Metadata) -> Result<(), Error> {
        // Nothing outside the file holds this secret; removing the file is enough.
        Ok(())
    }

    fn inspect(&self, sealed: &Sealed) -> Result<Metadata, Error> {
        parse(&sealed.0).map(|parsed| parsed.meta)
    }
}

fn header(meta: &Metadata, stanzas: u8) -> Vec<u8> {
    let name = meta.name.as_str().as_bytes();
    let mut header = Vec::with_capacity(MAGIC.len() + 1 + name.len() + 18);
    header.extend_from_slice(MAGIC);
    header.push(u8::try_from(name.len()).expect("names are at most 64 bytes"));
    header.extend_from_slice(name);
    header.extend_from_slice(&meta.generation.0.to_be_bytes());
    header.extend_from_slice(&meta.created.0.to_be_bytes());
    header.push(meta.tier.byte());
    header.push(stanzas);
    header
}

fn aead(key: &[u8]) -> XChaCha20Poly1305 {
    XChaCha20Poly1305::new_from_slice(key).expect("keys here are always 32 bytes")
}

fn wrap_key(shared: &[u8], fingerprint: &[u8; 32]) -> Zeroizing<[u8; 32]> {
    let mut key = Zeroizing::new([0; 32]);
    let label = [&b"control-secrets v1 wrap "[..], fingerprint].concat();
    crate::derive(shared, &label, &mut key[..]);
    key
}

/// Seals `value` with a fresh data key wrapped to each recipient.
pub fn seal<R: CryptoRng + ?Sized>(
    meta: &Metadata,
    value: &Secret,
    recipients: &[Recipient],
    rng: &mut R,
) -> Result<Sealed, Error> {
    if recipients.is_empty() || recipients.len() > MAX_RECIPIENTS {
        return Err(Error::BadRecipient);
    }
    let count = u8::try_from(recipients.len()).expect("bounded above");
    let mut out = header(meta, count);
    let header_len = out.len();
    let mut data_key = Zeroizing::new([0; DATA_KEY]);
    rng.fill_bytes(&mut data_key[..]);
    for recipient in recipients {
        let (ciphertext, mut shared) = recipient.key.encapsulate_with_rng(rng);
        let kek = wrap_key(&shared, &recipient.fingerprint);
        shared.zeroize();
        let mut nonce = [0; NONCE];
        rng.fill_bytes(&mut nonce);
        let mut wrapped = Vec::with_capacity(DATA_KEY + TAG);
        wrapped.extend_from_slice(&data_key[..]);
        aead(&kek[..])
            .encrypt_in_place(&XNonce::from(nonce), &out[..header_len], &mut wrapped)
            .map_err(|_| Error::Tampered)?;
        out.extend_from_slice(&recipient.fingerprint);
        out.extend_from_slice(&ciphertext);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&wrapped);
    }
    let mut nonce = [0; NONCE];
    rng.fill_bytes(&mut nonce);
    let associated = out.clone();
    out.extend_from_slice(&nonce);
    let mut body = Vec::with_capacity(value.expose().len() + TAG);
    body.extend_from_slice(value.expose());
    let sealed = aead(&data_key[..]).encrypt_in_place(&XNonce::from(nonce), &associated, &mut body);
    // The plaintext was copied into `body`; on failure it must not linger.
    if sealed.is_err() {
        body.zeroize();
        return Err(Error::Tampered);
    }
    out.extend_from_slice(&body);
    Ok(Sealed(out))
}

struct Parsed<'a> {
    meta: Metadata,
    header: &'a [u8],
    stanzas: &'a [u8],
    nonce: [u8; NONCE],
    body: &'a [u8],
}

fn parse(bytes: &[u8]) -> Result<Parsed<'_>, Error> {
    let rest = bytes.strip_prefix(MAGIC).ok_or(Error::Malformed)?;
    let (&name_len, rest) = rest.split_first().ok_or(Error::Malformed)?;
    let (name, rest) = rest.split_at_checked(usize::from(name_len)).ok_or(Error::Malformed)?;
    let name = std::str::from_utf8(name).map_err(|_| Error::Malformed)?;
    let name = SecretName::try_from(name).map_err(|_| Error::Malformed)?;
    let (generation, rest) = rest.split_first_chunk::<8>().ok_or(Error::Malformed)?;
    let (created, rest) = rest.split_first_chunk::<8>().ok_or(Error::Malformed)?;
    let (&tier, rest) = rest.split_first().ok_or(Error::Malformed)?;
    let tier = Tier::from_byte(tier).ok_or(Error::Malformed)?;
    let (&count, rest) = rest.split_first().ok_or(Error::Malformed)?;
    if count == 0 || usize::from(count) > MAX_RECIPIENTS {
        return Err(Error::Malformed);
    }
    let header = &bytes[..bytes.len() - rest.len()];
    let (stanzas, rest) = rest
        .split_at_checked(usize::from(count) * STANZA)
        .ok_or(Error::Malformed)?;
    let (nonce, body) = rest.split_first_chunk::<NONCE>().ok_or(Error::Malformed)?;
    if body.len() <= TAG {
        return Err(Error::Malformed);
    }
    let meta = Metadata {
        name,
        generation: Generation(u64::from_be_bytes(*generation)),
        created: UnixSeconds(u64::from_be_bytes(*created)),
        tier,
    };
    Ok(Parsed {
        meta,
        header,
        stanzas,
        nonce: *nonce,
        body,
    })
}

/// Opens with `identity`, returning the authenticated metadata and value.
pub fn open(sealed: &Sealed, identity: &Identity) -> Result<(Metadata, Secret), Error> {
    let parsed = parse(&sealed.0)?;
    let stanza = parsed
        .stanzas
        .as_chunks::<STANZA>()
        .0
        .iter()
        .find(|stanza| stanza[..32] == identity.public.fingerprint)
        .ok_or(Error::NotARecipient)?;
    let (ciphertext, rest) = stanza[32..].split_at(KEM_CIPHERTEXT);
    let (nonce, wrapped) = rest.split_first_chunk::<NONCE>().expect("stanza length is fixed");
    let mut shared = identity
        .key
        .decapsulate_slice(ciphertext)
        .map_err(|_| Error::Malformed)?;
    let kek = wrap_key(&shared, &identity.public.fingerprint);
    shared.zeroize();
    let mut data_key = Zeroizing::new(Vec::with_capacity(DATA_KEY + TAG));
    data_key.extend_from_slice(wrapped);
    aead(&kek[..])
        .decrypt_in_place(&XNonce::from(*nonce), parsed.header, &mut *data_key)
        .map_err(|_| Error::Tampered)?;
    let associated_len = parsed.header.len() + parsed.stanzas.len();
    let mut secret = Secret::with_capacity(parsed.body.len());
    secret.buffer().extend_from_slice(parsed.body);
    aead(&data_key)
        .decrypt_in_place(
            &XNonce::from(parsed.nonce),
            &sealed.0[..associated_len],
            secret.buffer(),
        )
        .map_err(|_| Error::Tampered)?;
    Ok((parsed.meta, secret))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    /// draft-connolly-cfrg-xwing-kem-06, Appendix C, first vector (the same
    /// values ship in the x-wing crate's `tests/test-vectors.json`).
    #[test]
    fn x_wing_known_answer() {
        let seed: [u8; 32] = hex("7f9c2ba4e88f827d616045507605853ed73b8093f6efbc88eb1a6eacfa66ef26")
            .try_into()
            .unwrap();
        let eseed: [u8; 64] = hex(concat!(
            "3cb1eea988004b93103cfb0aeefd2a686e01fa4a58e8a3639ca8a1e3f9ae57e2",
            "35b8cc873c23dc62b8d260169afa2f75ab916a58d974918835d25e6a435085b2"
        ))
        .try_into()
        .unwrap();
        let expected = hex("d2df0522128f09dd8e2c92b1e905c793d8f57a54c3da25861f10bf4ca613e384");
        let identity = Identity::from_seed(seed);
        let (ciphertext, shared) = identity.recipient().key.encapsulate_deterministic(&eseed.into());
        assert_eq!(shared.as_slice(), expected);
        assert_eq!(identity.key.decapsulate(&ciphertext).as_slice(), expected);
    }

    /// draft-irtf-cfrg-xchacha-03, A.3.1: the AEAD exactly as this module calls it.
    #[test]
    fn xchacha20_poly1305_known_answer() {
        let key = hex("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f");
        let nonce: [u8; 24] = hex("404142434445464748494a4b4c4d4e4f5051525354555657")
            .try_into()
            .unwrap();
        let aad = hex("50515253c0c1c2c3c4c5c6c7");
        let mut buffer = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.".to_vec();
        aead(&key)
            .encrypt_in_place(&XNonce::from(nonce), &aad, &mut buffer)
            .unwrap();
        let expected = hex(concat!(
            "bd6d179d3e83d43b9576579493c0e939572a1700252bfaccbed2902c21396cbb",
            "731c7f1b0b4aa6440bf3a82f4eda7e39ae64c6708c54c216cb96b72e1213b452",
            "2f8c9ba40db5d945b11b69b982c1bb9e3f3fac2bc369488f76b2383565d3fff9",
            "21f9664c97637da9768812f615c68b13b52e",
            "c0875924c1c7987947deafd8780acf49"
        ));
        assert_eq!(buffer, expected);
    }
}
