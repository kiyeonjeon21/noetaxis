//! The TLS side of the remote listener: the rustls server configuration of
//! the daemon's identity and the handshake of each accepted connection.
//!
//! [`server_config`] builds the only configuration the remote listener can
//! be served with: rustls with the `aws-lc-rs` provider, its safe default
//! protocol versions, no client certificate, and the self-signed
//! certificate and key of the state directory's [`TlsIdentity`].
//!
//! [`handshake`] runs one connection's TLS handshake within
//! [`HANDSHAKE_TIMEOUT`], in the task of that connection, so a peer that
//! stalls, sends plain text or fails the handshake ends its own connection
//! only: it never holds back the accept loop, and nothing of what it sent
//! reaches a route.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use rustls::ServerConfig;
use rustls::crypto::aws_lc_rs;
use tokio::net::TcpStream;
use tokio::time;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

use super::TransportError;
use crate::service::Service;
use crate::tls_identity::TlsIdentity;

/// How long a new connection of the remote listener has to finish its TLS
/// handshake before it is dropped.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// The rustls server configuration of the remote listener for `identity`;
/// see the module documentation.
pub fn server_config(identity: &TlsIdentity) -> Result<Arc<ServerConfig>, TransportError> {
    let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(TransportError::Tls)?
        .with_no_client_auth()
        .with_single_cert(vec![identity.certificate().clone()], identity.key())
        .map_err(TransportError::Tls)?;
    Ok(Arc::new(config))
}

/// The TLS stream of `stream` once its handshake completed, or `None` when
/// it failed, took longer than [`HANDSHAKE_TIMEOUT`] or the service stopped
/// serving first.
pub(super) async fn handshake(
    acceptor: &TlsAcceptor,
    stream: TcpStream,
    peer: SocketAddr,
    service: &Service,
) -> Option<TlsStream<TcpStream>> {
    let accepted = tokio::select! {
        biased;
        () = service.stopping() => return None,
        accepted = time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)) => accepted,
    };
    match accepted {
        Ok(Ok(stream)) => Some(stream),
        Ok(Err(error)) => {
            tracing::debug!(peer = %peer, error = %error, "TLS handshake failed");
            None
        }
        Err(_) => {
            tracing::debug!(peer = %peer, "TLS handshake timed out");
            None
        }
    }
}
