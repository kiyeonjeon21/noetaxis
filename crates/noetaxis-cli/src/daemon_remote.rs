//! The remote side of `noetaxis daemon`: the device credential file, the TLS
//! client that trusts the daemon's certificate only by its pinned
//! fingerprint, and the stream both transports of the client run over.
//!
//! A device enrolls once with the payload `noetaxisd device token` prints
//! and keeps what the daemon answers in a credential file ([`DeviceFile`]):
//! JSON with the device ID, the secret, the remote listener's `host:port` and
//! the fingerprint of the daemon's certificate.
//! The file is created new with mode 0600, never overwritten, and refused
//! when another user may read or write it; no output of the client ever
//! shows the secret.
//!
//! Every connection to a remote listener speaks TLS with [`PinnedCertificate`]
//! as its only certificate verifier: the end-entity certificate is accepted
//! when the SHA-256 digest of its DER encoding equals the pinned fingerprint,
//! all 32 bytes compared in constant time, and nothing else about it counts,
//! neither its names nor its validity period nor any certificate authority.
//! The handshake signatures are still checked, by the rustls crypto
//! provider's own functions.
//! A certificate with another fingerprint fails the handshake, before the
//! client sends any request or credential, with an error that names the
//! certificate fingerprint mismatch; there is no fallback to the web PKI or
//! to plain text.
//!
//! [`DaemonStream`] is a TCP connection or a TLS connection over one, so the
//! HTTP requests and the WebSocket event stream run the same code over
//! either.

use std::error::Error as StdError;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use hyper::header::HeaderValue;
use noetaxis_protocol::remote::{
    DeviceCredential, FINGERPRINT_HEX_LEN, device_authorization, device_credential, is_fingerprint,
};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, aws_lc_rs};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, OtherError, SignatureScheme};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use crate::daemon_client::ClientError;

/// The environment variable that names the device credential file when
/// `--device` is absent.
pub const DEVICE_VAR: &str = "NOETAXIS_DEVICE";

/// The server name the client sends in its TLS handshake; the daemon's
/// certificate is trusted by its fingerprint, never by a name.
const SERVER_NAME: &str = "noetaxisd";

/// The length of a SHA-256 digest, in bytes.
const DIGEST_LEN: usize = FINGERPRINT_HEX_LEN / 2;

/// What an enrolled device keeps in its credential file.
///
/// Its [`Debug`](fmt::Debug) never shows the secret.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceFile {
    /// The device's `dev_` ID.
    pub device_id: String,
    /// The device's secret, which the daemon keeps only as a hash.
    pub secret: String,
    /// The remote listener's `host:port`.
    pub address: String,
    /// The SHA-256 fingerprint of the daemon's certificate, lowercase
    /// hexadecimal, which the client pins.
    pub fingerprint: String,
}

impl fmt::Debug for DeviceFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceFile")
            .field("device_id", &self.device_id)
            .field("secret", &format_args!("[REDACTED]"))
            .field("address", &self.address)
            .field("fingerprint", &self.fingerprint)
            .finish()
    }
}

impl DeviceFile {
    /// The credential file written in `text`, if it holds a valid device ID
    /// and secret, a `host:port` address and a fingerprint.
    ///
    /// No error quotes the text, which holds the secret.
    pub fn parse(text: &str) -> Result<Self, String> {
        let file: Self = serde_json::from_str(text).map_err(|error| {
            let what = if error.is_data() {
                "does not hold a device_id, secret, address and fingerprint"
            } else {
                "is not JSON"
            };
            format!("{what} (line {}, column {})", error.line(), error.column())
        })?;
        let presented = device_authorization(&file.device_id, &file.secret);
        let expected = DeviceCredential {
            device_id: &file.device_id,
            secret: &file.secret,
        };
        if device_credential(&presented) != Some(expected) {
            return Err(
                "its device_id and secret are not printable ASCII without spaces, or the \
                 device_id holds a dot"
                    .to_owned(),
            );
        }
        if !is_fingerprint(&file.fingerprint) {
            return Err(format!(
                "its fingerprint is not {FINGERPRINT_HEX_LEN} lowercase hexadecimal characters"
            ));
        }
        parse_address(&file.address).map_err(|error| format!("its address {error}"))?;
        Ok(file)
    }

    /// Reads the credential file at `path`, which no other user may read or
    /// write.
    pub fn read(path: &Path) -> Result<Self, ClientError> {
        let invalid = |reason: &dyn fmt::Display| {
            ClientError::Local(format!(
                "the device credential file {} {reason}",
                path.display()
            ))
        };
        let metadata = fs::metadata(path).map_err(|error| {
            ClientError::Local(format!(
                "cannot read the device credential file {}: {error}",
                path.display()
            ))
        })?;
        check_owner_only(&metadata).map_err(|reason| invalid(&reason))?;
        let text = fs::read_to_string(path).map_err(|error| {
            ClientError::Local(format!(
                "cannot read the device credential file {}: {error}",
                path.display()
            ))
        })?;
        Self::parse(&text).map_err(|reason| invalid(&reason))
    }

    /// The `Authorization` value of the device, marked sensitive.
    pub fn authorization(&self) -> Result<HeaderValue, ClientError> {
        let mut value = HeaderValue::from_str(&device_authorization(&self.device_id, &self.secret))
            .map_err(|_| {
                ClientError::Local("the device credential is not a valid header value".to_owned())
            })?;
        value.set_sensitive(true);
        Ok(value)
    }
}

/// A credential file created new and still empty; it is removed when it is
/// dropped before [`PendingDeviceFile::persist`] wrote it.
#[derive(Debug)]
pub struct PendingDeviceFile {
    path: PathBuf,
    file: Option<File>,
}

impl PendingDeviceFile {
    /// Creates the file `path`, which must not exist, with mode 0600.
    pub fn create(path: &Path) -> Result<Self, ClientError> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options.open(path).map_err(|error| {
            let reason = if error.kind() == io::ErrorKind::AlreadyExists {
                "already exists; enroll into a new file, or remove this one first".to_owned()
            } else {
                format!("cannot be created: {error}")
            };
            ClientError::Local(format!(
                "the device credential file {} {reason}",
                path.display()
            ))
        })?;
        Ok(Self {
            path: path.to_path_buf(),
            file: Some(file),
        })
    }

    /// Writes `credential` to the file and syncs it to disk.
    pub fn persist(mut self, credential: &DeviceFile) -> Result<(), ClientError> {
        let failed = |error: &dyn fmt::Display| {
            ClientError::Local(format!(
                "cannot write the device credential file {}: {error}",
                self.path.display()
            ))
        };
        let mut text = serde_json::to_vec_pretty(credential).map_err(|error| failed(&error))?;
        text.push(b'\n');
        let Some(mut file) = self.file.take() else {
            return Err(failed(&"it is already written"));
        };
        let written = file.write_all(&text).and_then(|()| file.sync_all());
        if let Err(error) = written {
            // The file is still removed when self drops.
            self.file = Some(file);
            return Err(failed(&error));
        }
        Ok(())
    }
}

impl Drop for PendingDeviceFile {
    fn drop(&mut self) {
        if self.file.take().is_some() {
            // A file that cannot be removed is empty, and enrolling into it
            // again names it.
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Refuses a credential file that its group or other users may read or
/// write.
#[cfg(unix)]
fn check_owner_only(metadata: &fs::Metadata) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;

    let mode = metadata.permissions().mode() & 0o777;
    if mode & 0o077 == 0 {
        Ok(())
    } else {
        Err(format!(
            "can be read or written by other users (mode {mode:04o}); restrict it with chmod 600"
        ))
    }
}

/// Every credential file passes where the platform has no Unix mode bits.
#[cfg(not(unix))]
fn check_owner_only(_metadata: &fs::Metadata) -> Result<(), String> {
    Ok(())
}

/// `text` if it is `host:port`: an IP socket address, or a name of ASCII
/// letters, digits, `-` and `.` and a port from 1 to 65535.
pub fn parse_address(text: &str) -> Result<String, String> {
    let invalid =
        || "is not HOST:PORT, such as 192.0.2.10:7443, studio.local:7443 or [::1]:7443".to_owned();
    if text.parse::<std::net::SocketAddr>().is_ok() {
        return Ok(text.to_owned());
    }
    let (host, port) = text.rsplit_once(':').ok_or_else(invalid)?;
    let host_valid = !host.is_empty()
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'.');
    let port_valid = !port.is_empty()
        && port.bytes().all(|byte| byte.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|port| port != 0);
    if host_valid && port_valid {
        Ok(text.to_owned())
    } else {
        Err(invalid())
    }
}

/// The client's TLS configuration for a daemon whose certificate has the
/// fingerprint `fingerprint`: the aws-lc-rs provider, its safe default
/// protocol versions, [`PinnedCertificate`] as the verifier and no client
/// certificate.
pub fn tls_config(fingerprint: &str) -> Result<Arc<ClientConfig>, ClientError> {
    let provider = Arc::new(aws_lc_rs::default_provider());
    let verifier = PinnedCertificate::new(fingerprint, Arc::clone(&provider))?;
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| ClientError::Local(format!("cannot configure TLS: {error}")))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// Trusts a server certificate only when its SHA-256 fingerprint is the
/// pinned one; see the module documentation.
#[derive(Debug)]
pub struct PinnedCertificate {
    fingerprint: [u8; DIGEST_LEN],
    provider: Arc<CryptoProvider>,
}

impl PinnedCertificate {
    /// The verifier pinned to `fingerprint`, which has to be
    /// [`FINGERPRINT_HEX_LEN`] lowercase hexadecimal characters.
    pub fn new(fingerprint: &str, provider: Arc<CryptoProvider>) -> Result<Self, ClientError> {
        let invalid = || {
            ClientError::Local(format!(
                "the pinned certificate fingerprint is not {FINGERPRINT_HEX_LEN} lowercase \
                 hexadecimal characters"
            ))
        };
        if !is_fingerprint(fingerprint) {
            return Err(invalid());
        }
        let mut bytes = [0_u8; DIGEST_LEN];
        for (byte, pair) in bytes.iter_mut().zip(fingerprint.as_bytes().chunks_exact(2)) {
            let pair = std::str::from_utf8(pair).map_err(|_| invalid())?;
            *byte = u8::from_str_radix(pair, 16).map_err(|_| invalid())?;
        }
        Ok(Self {
            fingerprint: bytes,
            provider,
        })
    }
}

impl ServerCertVerifier for PinnedCertificate {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let presented = Sha256::digest(end_entity.as_ref());
        if bool::from(presented.as_slice().ct_eq(&self.fingerprint)) {
            Ok(ServerCertVerified::assertion())
        } else {
            let mismatch = FingerprintMismatch {
                pinned: hex(&self.fingerprint),
                presented: hex(presented.as_slice()),
            };
            Err(rustls::Error::InvalidCertificate(CertificateError::Other(
                OtherError(Arc::new(mismatch)),
            )))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// The daemon presented a certificate whose fingerprint is not the pinned
/// one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FingerprintMismatch {
    /// The pinned fingerprint, lowercase hexadecimal.
    pub pinned: String,
    /// The fingerprint of the certificate the daemon presented.
    pub presented: String,
}

impl fmt::Display for FingerprintMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "certificate fingerprint mismatch: the server presented a certificate with \
             fingerprint {}, not the pinned {}",
            self.presented, self.pinned
        )
    }
}

impl StdError for FingerprintMismatch {}

/// The [`FingerprintMismatch`] that failed a TLS handshake with `error`, if
/// that is why it failed.
fn fingerprint_mismatch(error: &io::Error) -> Option<&FingerprintMismatch> {
    match error.get_ref()?.downcast_ref::<rustls::Error>()? {
        rustls::Error::InvalidCertificate(CertificateError::Other(OtherError(other))) => {
            other.downcast_ref::<FingerprintMismatch>()
        }
        _ => None,
    }
}

/// `bytes` as lowercase hexadecimal.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A connection to the daemon: plain TCP to the local listener, or TLS over
/// TCP to a remote listener.
#[derive(Debug)]
pub enum DaemonStream {
    /// A connection to the local listener.
    Plain(TcpStream),
    /// A connection to a remote listener whose TLS handshake completed with
    /// the pinned certificate.
    Tls(Box<TlsStream<TcpStream>>),
}

impl DaemonStream {
    /// Connects to `address`, then, when `tls` is given, completes the TLS
    /// handshake with it; nothing else is sent.
    pub async fn open(address: &str, tls: Option<&Arc<ClientConfig>>) -> Result<Self, ClientError> {
        let stream = TcpStream::connect(address).await.map_err(|error| {
            ClientError::Local(format!(
                "cannot connect to the daemon at {address}: {error}"
            ))
        })?;
        // Requests are small and each waits for its answer.
        let _ = stream.set_nodelay(true);
        let Some(config) = tls else {
            return Ok(Self::Plain(stream));
        };
        let name = ServerName::try_from(SERVER_NAME)
            .map_err(|error| ClientError::Local(format!("cannot name the server: {error}")))?;
        let stream = TlsConnector::from(Arc::clone(config))
            .connect(name, stream)
            .await
            .map_err(|error| match fingerprint_mismatch(&error) {
                Some(mismatch) => ClientError::Local(format!(
                    "{mismatch}; the daemon at {address} is not the one this device trusts, so \
                     no request was sent"
                )),
                None => ClientError::Local(format!(
                    "the TLS handshake with the daemon at {address} failed: {error}"
                )),
            })?;
        Ok(Self::Tls(Box::new(stream)))
    }
}

impl AsyncRead for DaemonStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_read(cx, buf),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for DaemonStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_write(cx, buf),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_flush(cx),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_shutdown(cx),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_shutdown(cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FINGERPRINT: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

    fn provider() -> Arc<CryptoProvider> {
        Arc::new(aws_lc_rs::default_provider())
    }

    fn verify(
        verifier: &PinnedCertificate,
        der: &[u8],
    ) -> Result<ServerCertVerified, rustls::Error> {
        verifier.verify_server_cert(
            &CertificateDer::from(der.to_vec()),
            &[],
            &ServerName::try_from("elsewhere.example").unwrap(),
            &[],
            UnixTime::now(),
        )
    }

    #[test]
    fn the_verifier_accepts_exactly_the_certificate_with_the_pinned_fingerprint() {
        let der = b"a certificate in DER".as_slice();
        let pinned = hex(Sha256::digest(der).as_slice());
        let verifier = PinnedCertificate::new(&pinned, provider()).unwrap();
        // Names and validity do not count: any server name passes.
        assert!(verify(&verifier, der).is_ok());

        let error = verify(&verifier, b"another certificate").unwrap_err();
        let rustls::Error::InvalidCertificate(CertificateError::Other(OtherError(other))) = &error
        else {
            panic!("not a certificate error: {error:?}");
        };
        let mismatch = other.downcast_ref::<FingerprintMismatch>().unwrap().clone();
        assert_eq!(mismatch.pinned, pinned);
        assert_eq!(
            mismatch.presented,
            hex(Sha256::digest(b"another certificate").as_slice())
        );
        assert!(
            mismatch
                .to_string()
                .starts_with("certificate fingerprint mismatch: "),
            "{mismatch}"
        );
        // One differing bit in the last byte is a mismatch too.
        let mut near = pinned.clone().into_bytes();
        let last = near.len() - 1;
        near[last] = if near[last] == b'0' { b'1' } else { b'0' };
        let near = PinnedCertificate::new(std::str::from_utf8(&near).unwrap(), provider()).unwrap();
        assert!(verify(&near, der).is_err());

        let handshake = io::Error::new(io::ErrorKind::InvalidData, error);
        assert_eq!(fingerprint_mismatch(&handshake), Some(&mismatch));
        let other = io::Error::new(
            io::ErrorKind::InvalidData,
            rustls::Error::InvalidCertificate(CertificateError::Expired),
        );
        assert_eq!(fingerprint_mismatch(&other), None);
    }

    #[test]
    fn the_verifier_refuses_a_fingerprint_of_the_wrong_length_or_case() {
        assert_eq!(
            PinnedCertificate::new(FINGERPRINT, provider())
                .unwrap()
                .fingerprint[0],
            0x9f
        );
        for wrong in [
            "",
            &FINGERPRINT[2..],
            &FINGERPRINT[..62],
            &format!("{FINGERPRINT}00"),
            &FINGERPRINT.to_uppercase(),
            &FINGERPRINT.replace('9', "g"),
        ] {
            let error = PinnedCertificate::new(wrong, provider()).unwrap_err();
            assert!(
                error.to_string().contains("64 lowercase hexadecimal"),
                "{error}"
            );
        }
    }

    #[test]
    fn the_verifier_reports_the_providers_schemes() {
        let verifier = PinnedCertificate::new(FINGERPRINT, provider()).unwrap();
        let schemes = verifier.supported_verify_schemes();
        assert!(schemes.contains(&SignatureScheme::ECDSA_NISTP256_SHA256));
        assert_eq!(
            schemes,
            provider()
                .signature_verification_algorithms
                .supported_schemes()
        );
    }

    fn credential_json() -> serde_json::Value {
        serde_json::json!({
            "device_id": "dev_01jfz8m7r1n5c2h3k4p5q6r7sf",
            "secret": "s3cr3t0123",
            "address": "studio.local:7443",
            "fingerprint": FINGERPRINT,
        })
    }

    #[test]
    fn a_credential_file_parses_and_its_debug_hides_the_secret() {
        let file = DeviceFile::parse(&credential_json().to_string()).unwrap();
        assert_eq!(file.device_id, "dev_01jfz8m7r1n5c2h3k4p5q6r7sf");
        assert_eq!(file.secret, "s3cr3t0123");
        assert_eq!(file.address, "studio.local:7443");
        assert_eq!(file.fingerprint, FINGERPRINT);
        let written = serde_json::to_string_pretty(&file).unwrap();
        assert_eq!(DeviceFile::parse(&written).unwrap(), file);
        assert_eq!(
            file.authorization().unwrap(),
            "Device dev_01jfz8m7r1n5c2h3k4p5q6r7sf.s3cr3t0123"
        );
        assert!(file.authorization().unwrap().is_sensitive());
        let shown = format!("{file:?} {file:#?}");
        assert!(!shown.contains("s3cr3t"), "{shown}");
        assert!(shown.contains("[REDACTED]") && shown.contains(FINGERPRINT));

        let mut extra = credential_json();
        extra["comment"] = serde_json::json!("ignored");
        assert_eq!(DeviceFile::parse(&extra.to_string()).unwrap(), file);
        let mut ipv6 = credential_json();
        ipv6["address"] = serde_json::json!("[::1]:7443");
        assert!(DeviceFile::parse(&ipv6.to_string()).is_ok());
    }

    #[test]
    fn an_invalid_credential_file_is_refused_without_quoting_the_secret() {
        let with = |field: &str, value: serde_json::Value| {
            let mut json = credential_json();
            json[field] = value;
            json.to_string()
        };
        let without = |field: &str| {
            let mut json = credential_json();
            json.as_object_mut().unwrap().remove(field);
            json.to_string()
        };
        for (text, expected) in [
            ("not json s3cr3t".to_owned(), "is not JSON"),
            ("{\"secret\": \"s3cr3t".to_owned(), "is not JSON"),
            (without("secret"), "does not hold"),
            (without("fingerprint"), "does not hold"),
            (with("secret", serde_json::json!(5)), "does not hold"),
            (with("secret", serde_json::json!("")), "printable ASCII"),
            (
                with("secret", serde_json::json!("s3cr3t x")),
                "printable ASCII",
            ),
            (with("device_id", serde_json::json!("dev.s3cr3t")), "dot"),
            (
                with("fingerprint", serde_json::json!(FINGERPRINT.to_uppercase())),
                "fingerprint",
            ),
            (
                with("fingerprint", serde_json::json!(&FINGERPRINT[1..])),
                "fingerprint",
            ),
            (
                with("address", serde_json::json!("studio.local")),
                "address",
            ),
            (
                with("address", serde_json::json!("studio.local:0")),
                "address",
            ),
            (with("address", serde_json::json!("user@host:1")), "address"),
        ] {
            let error = DeviceFile::parse(&text).unwrap_err();
            assert!(error.contains(expected), "{text}: {error}");
            assert!(!error.contains("s3cr3t"), "{error}");
        }
    }

    #[test]
    fn addresses_are_host_and_port() {
        for valid in [
            "127.0.0.1:7443",
            "[::1]:7443",
            "studio.local:7443",
            "studio:1",
            "host-a.example:65535",
        ] {
            assert_eq!(parse_address(valid), Ok(valid.to_owned()), "{valid}");
        }
        for invalid in [
            "",
            "studio.local",
            ":7443",
            "studio.local:",
            "studio.local:0",
            "studio.local:65536",
            "studio.local:+80",
            "::1:7443",
            "user@host:7443",
            "two words:1",
        ] {
            assert!(parse_address(invalid).is_err(), "{invalid}");
        }
    }
}
