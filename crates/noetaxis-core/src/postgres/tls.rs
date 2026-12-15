//! The TLS configuration of each `sslmode`, on rustls with its `aws-lc-rs`
//! crypto provider.
//!
//! The rules this code follows are documented on the [`postgres`](super) module.
//! The provider is passed to every configuration explicitly rather than taken
//! from the process default, so building a configuration never depends on
//! which rustls features other crates of the program enable, and never panics.
//! rustls 0.23.48 deprecated its `ring` provider, so `aws-lc-rs` is the
//! provider that builds without a warning; it compiles with a C compiler and
//! needs no CMake on the usual targets.

use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::WebPkiSupportedAlgorithms;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use tokio_postgres_rustls::MakeRustlsConnect;

use super::url::SslMode;
use crate::error::{BoxError, Error, Result};

/// How the driver connects: in plain text, or over TLS with this configuration.
#[derive(Clone)]
pub(super) enum Tls {
    /// `sslmode=disable`.
    Disabled,
    /// `sslmode=require` or `sslmode=verify-full`.
    Enabled(MakeRustlsConnect),
}

/// The TLS setup of `mode`, reading `root_cert` (a PEM file) for `verify-full`.
///
/// A file that cannot be read or holds no usable certificate is
/// [`Error::Connection`] on `target`.
pub(super) fn configure(mode: SslMode, root_cert: Option<&str>, target: &str) -> Result<Tls> {
    let error = |message: String, source: Option<BoxError>| Error::Connection {
        target: target.to_string(),
        message,
        source,
    };
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = match mode {
        SslMode::Disable => return Ok(Tls::Disabled),
        SslMode::Require | SslMode::VerifyFull => {
            ClientConfig::builder_with_provider(provider.clone())
                .with_safe_default_protocol_versions()
                .map_err(|cause| {
                    error(format!("cannot set up TLS: {cause}"), Some(Box::new(cause)))
                })?
        }
    };
    let config = match mode {
        SslMode::Require => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyCertificate {
                algorithms: provider.signature_verification_algorithms,
            }))
            .with_no_client_auth(),
        _ => {
            let roots = match root_cert {
                Some(path) => roots_from_file(path).map_err(|(message, source)| {
                    error(
                        format!("cannot use the sslrootcert file {path}: {message}"),
                        source,
                    )
                })?,
                None => RootCertStore {
                    roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
                },
            };
            builder.with_root_certificates(roots).with_no_client_auth()
        }
    };
    Ok(Tls::Enabled(MakeRustlsConnect::new(config)))
}

/// The certificate authorities of a PEM file.
fn roots_from_file(path: &str) -> std::result::Result<RootCertStore, (String, Option<BoxError>)> {
    let mut roots = RootCertStore::empty();
    let certificates = CertificateDer::pem_file_iter(path)
        .map_err(|cause| (cause.to_string(), Some(Box::new(cause) as BoxError)))?;
    for certificate in certificates {
        let certificate =
            certificate.map_err(|cause| (cause.to_string(), Some(Box::new(cause) as BoxError)))?;
        roots
            .add(certificate)
            .map_err(|cause| (cause.to_string(), Some(Box::new(cause) as BoxError)))?;
    }
    if roots.is_empty() {
        return Err(("the file holds no PEM certificate".to_string(), None));
    }
    Ok(roots)
}

/// The verifier of `sslmode=require`: it accepts any server certificate, as libpq
/// does in that mode, but still checks that the server holds the certificate's
/// private key, so the session is encrypted to whoever presented it.
#[derive(Debug)]
struct AnyCertificate {
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, certificate, signature, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, certificate, signature, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_root_certificate_file_is_a_connection_error() {
        let result = configure(
            SslMode::VerifyFull,
            Some("/nonexistent/noetaxis/ca.crt"),
            "db:5432/app",
        );
        match result {
            Err(Error::Connection {
                target, message, ..
            }) => {
                assert_eq!(target, "db:5432/app");
                assert!(message.contains("sslrootcert"), "{message}");
            }
            Err(other) => panic!("not a connection error: {other}"),
            Ok(_) => panic!("a missing file was accepted"),
        }
    }

    #[test]
    fn every_mode_configures() {
        assert!(matches!(
            configure(SslMode::Disable, None, "t"),
            Ok(Tls::Disabled)
        ));
        assert!(matches!(
            configure(SslMode::Require, None, "t"),
            Ok(Tls::Enabled(_))
        ));
        assert!(matches!(
            configure(SslMode::VerifyFull, None, "t"),
            Ok(Tls::Enabled(_))
        ));
    }
}
