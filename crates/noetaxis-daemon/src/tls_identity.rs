//! The TLS identity of the remote listener: the daemon's self-signed
//! certificate and its private key, kept in the state directory.
//!
//! [`TlsIdentity::load_or_create`] reads the identity from the state
//! directory, or creates it there the first time it is needed: an ECDSA
//! P-256 key pair and a self-signed certificate for it, both generated with
//! `rcgen` through `aws-lc-rs`.
//! Every later call, in this process or another, reads the same pair back,
//! so the certificate's fingerprint stays the same across restarts and an
//! enrolled client keeps its pin.
//!
//! The key is kept in [`KEY_FILE`] and the certificate in
//! [`CERTIFICATE_FILE`], both PEM and owner-only (0600) like every file of
//! the state directory.
//! Each is written in full to a staged file, synced and renamed into place,
//! the key first: the certificate file exists only once both are complete,
//! so a creation that was cut short is started again, while a certificate
//! whose key is gone is an error rather than a silent new identity.
//! The whole load or creation holds an exclusive lock on [`LOCK_FILE`], so of
//! two processes that need the identity first, one creates it and the other
//! reads it: both end with the same certificate.
//!
//! The certificate's fingerprint ([`TlsIdentity::fingerprint`],
//! [`fingerprint`]) is the SHA-256 digest of its DER encoding in lowercase
//! hexadecimal, the form a client pins.
//! No error of this module quotes the content of either file, and the
//! `Debug` of a [`TlsIdentity`] shows only the fingerprint, so the private
//! key reaches no output, log line or error.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use rcgen::{CertificateParams, KeyPair, PKCS_ECDSA_P256_SHA256};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use sha2::{Digest, Sha256};

use crate::state_dir::{self, StateDirError};

/// The file in the state directory that holds the remote listener's private
/// key, PEM-encoded PKCS #8, mode 0600.
pub const KEY_FILE: &str = "tls-key.pem";

/// The file in the state directory that holds the remote listener's
/// self-signed certificate, PEM-encoded.
pub const CERTIFICATE_FILE: &str = "tls-certificate.pem";

/// The file in the state directory whose exclusive lock is held while the
/// identity is loaded or created.
pub const LOCK_FILE: &str = "tls.lock";

/// The DNS name the certificate is issued for.
///
/// A client trusts the certificate by its fingerprint, not by a name, so the
/// name only fills the certificate's subject.
pub const CERTIFICATE_NAME: &str = "noetaxisd";

/// The suffix of the file a key or certificate is written to before it is
/// renamed into place.
const STAGED_SUFFIX: &str = ".new";

/// Everything that can go wrong with the TLS identity; no variant holds
/// any part of the key or the certificate.
#[derive(Debug, thiserror::Error)]
pub enum TlsIdentityError {
    /// The state directory or one of its files could not be created or
    /// given its mode.
    #[error(transparent)]
    StateDir(#[from] StateDirError),

    /// A file of the identity could not be locked, read, written or moved
    /// into place.
    #[error("cannot {action} {}: {source}", path.display())]
    Io {
        /// What was being done.
        action: &'static str,
        /// The file at fault.
        path: PathBuf,
        /// The underlying cause.
        #[source]
        source: io::Error,
    },

    /// A file of the identity does not hold what this module writes.
    #[error("{} does not hold {what}; remove {} and {} to create a new identity, which every enrolled device has to enroll again to trust", path.display(), KEY_FILE, CERTIFICATE_FILE)]
    Invalid {
        /// The file at fault.
        path: PathBuf,
        /// What it should hold.
        what: &'static str,
    },

    /// The certificate exists but its key does not.
    #[error("{} exists but its key file {} is missing; remove the certificate to create a new identity, which every enrolled device has to enroll again to trust", certificate.display(), key.display())]
    MissingKey {
        /// The certificate file.
        certificate: PathBuf,
        /// The missing key file.
        key: PathBuf,
    },

    /// The key pair or the certificate could not be generated.
    #[error("cannot generate the TLS certificate: {0}")]
    Generate(#[from] rcgen::Error),
}

/// The remote listener's certificate and private key, as kept in the state
/// directory, and the certificate's fingerprint.
pub struct TlsIdentity {
    certificate: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
    fingerprint: String,
}

impl TlsIdentity {
    /// The identity kept in `state_dir`, created there first when it has
    /// none; see the module documentation.
    ///
    /// The state directory is created when it does not exist.
    pub fn load_or_create(state_dir: &Path) -> Result<Self, TlsIdentityError> {
        state_dir::create(state_dir)?;
        let lock_path = state_dir.join(LOCK_FILE);
        let lock = state_dir::create_private_file(&lock_path)?;
        lock.lock().map_err(io_error("lock", &lock_path))?;
        let key_path = state_dir.join(KEY_FILE);
        let certificate_path = state_dir.join(CERTIFICATE_FILE);
        let identity = match read_optional(&certificate_path)? {
            Some(certificate) => {
                let Some(key) = read_optional(&key_path)? else {
                    return Err(TlsIdentityError::MissingKey {
                        certificate: certificate_path,
                        key: key_path,
                    });
                };
                Self::from_pem(&certificate, &certificate_path, &key, &key_path)?
            }
            None => Self::create(&certificate_path, &key_path)?,
        };
        // The key file keeps its mode even if something widened it.
        state_dir::restrict(&key_path)?;
        drop(lock);
        Ok(identity)
    }

    /// The certificate, DER-encoded.
    pub fn certificate(&self) -> &CertificateDer<'static> {
        &self.certificate
    }

    /// The private key, DER-encoded; its `Debug` hides it.
    pub fn key(&self) -> PrivateKeyDer<'static> {
        self.key.clone_key()
    }

    /// The certificate's fingerprint: the SHA-256 digest of its DER
    /// encoding in lowercase hexadecimal.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Generates a new key pair and certificate and writes them to
    /// `key_path` and then `certificate_path`.
    fn create(certificate_path: &Path, key_path: &Path) -> Result<Self, TlsIdentityError> {
        let key_pair = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
        let certificate =
            CertificateParams::new(vec![CERTIFICATE_NAME.to_owned()])?.self_signed(&key_pair)?;
        write_private(key_path, &key_pair.serialize_pem())?;
        write_private(certificate_path, &certificate.pem())?;
        let certificate = certificate.der().clone();
        Ok(Self {
            fingerprint: fingerprint(&certificate),
            certificate,
            key: PrivateKeyDer::Pkcs8(key_pair.serialize_der().into()),
        })
    }

    /// The identity of the PEM files read from `certificate_path` and
    /// `key_path`.
    fn from_pem(
        certificate: &[u8],
        certificate_path: &Path,
        key: &[u8],
        key_path: &Path,
    ) -> Result<Self, TlsIdentityError> {
        // The parse errors are dropped: they may quote a line of the file.
        let certificate =
            CertificateDer::from_pem_slice(certificate).map_err(|_| TlsIdentityError::Invalid {
                path: certificate_path.to_path_buf(),
                what: "a PEM certificate",
            })?;
        let key = PrivateKeyDer::from_pem_slice(key).map_err(|_| TlsIdentityError::Invalid {
            path: key_path.to_path_buf(),
            what: "a PEM private key",
        })?;
        Ok(Self {
            fingerprint: fingerprint(&certificate),
            certificate,
            key,
        })
    }
}

impl fmt::Debug for TlsIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsIdentity")
            .field("fingerprint", &self.fingerprint)
            .finish_non_exhaustive()
    }
}

/// The fingerprint of the DER-encoded certificate `der`: its SHA-256 digest
/// in lowercase hexadecimal.
pub fn fingerprint(der: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(der);
    let mut text = String::with_capacity(digest.len() * 2);
    for byte in digest {
        text.push(char::from(HEX[usize::from(byte >> 4)]));
        text.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    text
}

/// The bytes of the file at `path`, or `None` when it does not exist.
fn read_optional(path: &Path) -> Result<Option<Vec<u8>>, TlsIdentityError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(io_error("read", path)(source)),
    }
}

/// Writes `text` to the owner-only file `path` through a staged file, so
/// that `path` holds either nothing or all of it.
fn write_private(path: &Path, text: &str) -> Result<(), TlsIdentityError> {
    let mut staged = path.as_os_str().to_owned();
    staged.push(STAGED_SUFFIX);
    let staged = PathBuf::from(staged);
    // A staged file a creation that was cut short left behind is emptied
    // and reused.
    let mut file: File = state_dir::create_private_file(&staged)?;
    file.set_len(0)
        .map_err(io_error("empty the staged file", &staged))?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(io_error("write", &staged))?;
    drop(file);
    fs::rename(&staged, path).map_err(io_error("move into place", path))
}

fn io_error(action: &'static str, path: &Path) -> impl FnOnce(io::Error) -> TlsIdentityError {
    let path = path.to_path_buf();
    move |source| TlsIdentityError::Io {
        action,
        path,
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fingerprint_is_sha256_in_lowercase_hex() {
        // FIPS 180-2, appendix B.1.
        assert_eq!(
            fingerprint(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
