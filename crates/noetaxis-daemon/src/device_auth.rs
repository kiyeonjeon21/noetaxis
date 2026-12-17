//! The secrets of remote devices, enrollment tokens and device secrets, and
//! the hashes the store keeps of them.
//!
//! Each secret is [`SECRET_BYTES`] random bytes from the operating system's
//! generator in lowercase hexadecimal ([`random_hex`]), like the local token.
//! An [`EnrollmentToken`]'s text is its `enr_` ID, [`TOKEN_ID_SEPARATOR`]
//! and that hexadecimal, so the store finds a presented token by its ID; a
//! [`DeviceSecret`]'s text is the hexadecimal alone, which the device
//! presents after its `dev_` ID.
//!
//! The store keeps only the SHA-256 digest of each text ([`hash`]), never
//! the text.
//! A presented text is hashed and its digest compared with the stored one in
//! constant time ([`hash_matches`]); a lookup that finds no stored digest
//! compares against a fixed dummy digest instead, so an unknown ID costs the
//! same work as a wrong secret and never matches.
//!
//! Neither secret type has `Display`, and the `Debug` of each is redacted,
//! so a secret reaches no output, log line, event or error by formatting;
//! [`EnrollmentToken::as_str`] and [`DeviceSecret::as_str`] are the only ways
//! to its text, for the one answer that hands it out.

use std::fmt;

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::id::EnrollmentTokenId;

/// The number of random bytes of an enrollment token and of a device
/// secret: 256 bits.
pub const SECRET_BYTES: usize = 32;

/// The number of bytes of a stored hash: a SHA-256 digest.
pub const HASH_BYTES: usize = 32;

/// The character between the `enr_` ID and the random part of an
/// enrollment token's text; an ID never contains it.
pub const TOKEN_ID_SEPARATOR: char = '.';

/// The SHA-256 digest of a secret's text, the only form the store keeps.
pub type SecretHash = [u8; HASH_BYTES];

/// The digest compared against when a lookup finds no stored one.
///
/// No text is known to hash to it, and a match against it is refused
/// anyway, so it only spends the comparison.
const DUMMY_HASH: SecretHash = [0x5a; HASH_BYTES];

/// The SHA-256 digest of `text`.
pub fn hash(text: &str) -> SecretHash {
    Sha256::digest(text.as_bytes()).into()
}

/// Whether `presented`, the digest of a presented text, equals `stored`,
/// compared in constant time.
///
/// A missing `stored` digest, or one that is not [`HASH_BYTES`] long, is
/// compared against a dummy digest instead and never matches.
pub fn hash_matches(stored: Option<&[u8]>, presented: &SecretHash) -> bool {
    let (expected, known) = match stored {
        Some(stored) if stored.len() == HASH_BYTES => (stored, true),
        _ => (&DUMMY_HASH[..], false),
    };
    let equal = bool::from(expected.ct_eq(&presented[..]));
    equal && known
}

/// [`SECRET_BYTES`] fresh random bytes from the operating system's
/// generator, in lowercase hexadecimal.
///
/// The text is a secret: the caller keeps it out of every output but the
/// one that hands it out.
pub fn random_hex() -> Result<String, getrandom::Error> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut bytes = [0_u8; SECRET_BYTES];
    getrandom::fill(&mut bytes)?;
    let mut text = String::with_capacity(SECRET_BYTES * 2);
    for byte in bytes {
        text.push(char::from(HEX[usize::from(byte >> 4)]));
        text.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    Ok(text)
}

/// A single-use enrollment token, `<enr_id>.<random hexadecimal>`.
pub struct EnrollmentToken(String);

impl EnrollmentToken {
    /// Draws a new token for the enrollment token `id`.
    pub fn draw(id: &EnrollmentTokenId) -> Result<Self, getrandom::Error> {
        Ok(Self(format!("{id}{TOKEN_ID_SEPARATOR}{}", random_hex()?)))
    }

    /// The ID a presented token text names, if it starts with a well-formed
    /// `enr_` ID followed by [`TOKEN_ID_SEPARATOR`] and a non-empty rest.
    ///
    /// Naming an ID proves nothing: the text's [`hash`] still has to match
    /// the one stored for that ID.
    pub fn id_of(text: &str) -> Option<EnrollmentTokenId> {
        let (id, rest) = text.split_once(TOKEN_ID_SEPARATOR)?;
        if rest.is_empty() {
            return None;
        }
        EnrollmentTokenId::parse(id).ok()
    }

    /// The token's text, for the one answer that hands it out.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The digest the store keeps of the token.
    pub fn hash(&self) -> SecretHash {
        hash(&self.0)
    }
}

impl fmt::Debug for EnrollmentToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EnrollmentToken(<redacted>)")
    }
}

/// The secret of an enrolled device, random hexadecimal.
pub struct DeviceSecret(String);

impl DeviceSecret {
    /// Draws a new device secret.
    pub fn draw() -> Result<Self, getrandom::Error> {
        random_hex().map(Self)
    }

    /// The secret's text, for the one answer that hands it out.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The digest the store keeps of the secret.
    pub fn hash(&self) -> SecretHash {
        hash(&self.0)
    }
}

impl fmt::Debug for DeviceSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DeviceSecret(<redacted>)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_lower_hex(text: &str) -> bool {
        text.bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    }

    #[test]
    fn random_hex_is_256_fresh_bits_in_lowercase_hex() {
        let first = random_hex().unwrap();
        assert_eq!(first.len(), SECRET_BYTES * 2);
        assert!(is_lower_hex(&first), "{first}");
        assert_ne!(first, random_hex().unwrap());
    }

    #[test]
    fn the_hash_is_sha256_of_the_text() {
        // FIPS 180-2, appendix B.1.
        assert_eq!(
            hash("abc"),
            [
                0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae,
                0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61,
                0xf2, 0x00, 0x15, 0xad,
            ]
        );
    }

    #[test]
    fn only_the_stored_hash_matches() {
        let secret = DeviceSecret::draw().unwrap();
        let stored = secret.hash();
        assert!(hash_matches(Some(&stored), &hash(secret.as_str())));
        assert!(!hash_matches(Some(&stored), &hash("other")));
        assert!(!hash_matches(Some(&stored[1..]), &hash(secret.as_str())));
        assert!(!hash_matches(None, &hash(secret.as_str())));
        // The dummy digest never matches, even when presented.
        assert!(!hash_matches(None, &DUMMY_HASH));
        assert!(!hash_matches(Some(&[]), &DUMMY_HASH));
    }

    #[test]
    fn a_token_names_its_id_and_hides_its_text() {
        let id = EnrollmentTokenId::mint().unwrap();
        let token = EnrollmentToken::draw(&id).unwrap();
        let (prefix, random) = token.as_str().split_once(TOKEN_ID_SEPARATOR).unwrap();
        assert_eq!(prefix, id.as_str());
        assert_eq!(random.len(), SECRET_BYTES * 2);
        assert!(is_lower_hex(random));
        assert_eq!(EnrollmentToken::id_of(token.as_str()), Some(id.clone()));
        assert_eq!(token.hash(), hash(token.as_str()));
        let debug = format!("{token:?}");
        assert_eq!(debug, "EnrollmentToken(<redacted>)");
        assert!(!debug.contains(random));

        for text in [
            "",
            "garbage",
            id.as_str(),
            &format!("{id}."),
            &format!("dev_{}.{random}", &id.as_str()[4..]),
            &format!("enr_short.{random}"),
        ] {
            assert_eq!(EnrollmentToken::id_of(text), None, "{text}");
        }
    }

    #[test]
    fn a_device_secret_hides_its_text() {
        let secret = DeviceSecret::draw().unwrap();
        assert_eq!(secret.as_str().len(), SECRET_BYTES * 2);
        assert!(is_lower_hex(secret.as_str()));
        let debug = format!("{secret:?}");
        assert_eq!(debug, "DeviceSecret(<redacted>)");
        assert!(!debug.contains(secret.as_str()));
        assert_ne!(secret.as_str(), DeviceSecret::draw().unwrap().as_str());
    }
}
