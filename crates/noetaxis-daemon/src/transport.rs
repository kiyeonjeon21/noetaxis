//! The transports of the daemon: the loopback listener of local clients,
//! the TLS listener of remote devices, and the session protocol on both,
//! HTTP requests, the WebSocket event stream and the WebSocket output
//! stream of a terminal.
//!
//! This module and its children are the only code that knows axum, hyper or
//! tungstenite; they carry the protocol types between the socket and the
//! transport-free [`Service`], which does the work.
//!
//! - [`Listener::bind`] listens on a loopback TCP address only and refuses
//!   any other ([`check_loopback`]).
//! - [`serve`] accepts connections until the service stops serving and
//!   serves each one as HTTP/1.1 with upgrades, through one axum router whose
//!   state is the connection: the [`Service`] and the connection's own
//!   [`ClientConnection`], which is dropped, releasing its attachments, when
//!   the connection ends.
//!   Once the service stops serving ([`Service::stopping`]), it drops the
//!   listener, so a new connection finds none, and asks every open HTTP
//!   connection to close once the request it is answering, if any, is
//!   answered.
//! - [`RemoteListener::bind`] listens on any TCP address, and
//!   [`serve_remote`], the only way to serve it, takes the rustls
//!   [`ServerConfig`] of [`server_config`]: each accepted connection runs
//!   its TLS handshake in a task of its own (`tls`), and only a completed
//!   handshake reaches the same HTTP/1.1 serving, through the remote router
//!   behind the device credential check (`device`).
//!   Each connection's state names its caller, a device on the remote
//!   listener and a local client on the local one, so a route that treats
//!   them apart, such as the source registration, never takes a device for
//!   a local client.
//!   There is no plain-text path and no way to turn the device check off.
//!   Beside the accept loop it runs the service's revocation watch
//!   ([`Service::follow_revocations`]), which ends the event streams of a
//!   revoked device.
//! - `auth` refuses every request of the local listener, the negotiation and
//!   every upgrade included, that does not carry the local token, before
//!   any route runs.
//! - `device` refuses every request of the remote listener but the
//!   negotiation and the enrollment that does not carry the credential of
//!   an enrolled, unrevoked device, whatever the client's address; the
//!   local token is never accepted there.
//! - `http` maps the paths of [`noetaxis_protocol::local`] and
//!   [`noetaxis_protocol::remote`] to the service: the device list and
//!   revoke on the local listener only, the enrollment on the remote one
//!   only; each mutating request holds an admission of the service while it
//!   runs, and is refused with `shutting_down` once the service stops
//!   serving.
//! - `ws` upgrades the event stream path to a WebSocket and carries one
//!   subscription of the service on it, in a task of its own; on the remote
//!   listener it also closes the stream when its device is revoked.
//! - `terminal_ws` upgrades a terminal's output path to a WebSocket and
//!   carries one output stream of the service on it the same way, the
//!   output in binary frames.

mod auth;
mod device;
mod http;
mod terminal_ws;
mod tls;
mod ws;

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::{Router, middleware};
use hyper::server::conn::http1;
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use rustls::ServerConfig;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

use crate::local_auth::LocalToken;
use crate::service::sources::Caller;
use crate::service::{ClientConnection, Service};

pub use tls::{HANDSHAKE_TIMEOUT, server_config};

/// How long [`serve`] waits before it accepts again after an accept failed
/// for want of a resource, such as file descriptors.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

/// Everything that can go wrong with the listener.
#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    /// The address is not a loopback address.
    #[error(
        "noetaxisd listens on a loopback address only, such as 127.0.0.1:<PORT>, not on {address}"
    )]
    NotLoopback {
        /// The address that was asked for.
        address: SocketAddr,
    },

    /// The listener could not be bound or read back.
    #[error("cannot listen on {address}: {source}")]
    Bind {
        /// The address that was asked for.
        address: SocketAddr,
        /// The underlying cause.
        #[source]
        source: io::Error,
    },

    /// The TLS configuration of the remote listener could not be built from
    /// its certificate and key; the error never holds the key.
    #[error("cannot configure TLS for the remote listener: {0}")]
    Tls(#[source] rustls::Error),
}

/// Refuses an address that is not a loopback address.
pub fn check_loopback(address: SocketAddr) -> Result<(), TransportError> {
    if address.ip().is_loopback() {
        Ok(())
    } else {
        Err(TransportError::NotLoopback { address })
    }
}

/// A bound loopback listener.
#[derive(Debug)]
pub struct Listener {
    listener: TcpListener,
    address: SocketAddr,
}

impl Listener {
    /// Binds a listener to the loopback address `address`; port 0 lets the
    /// operating system choose a free port.
    pub async fn bind(address: SocketAddr) -> Result<Self, TransportError> {
        check_loopback(address)?;
        let bind_error = |source| TransportError::Bind { address, source };
        let listener = TcpListener::bind(address).await.map_err(bind_error)?;
        let bound = listener.local_addr().map_err(bind_error)?;
        Ok(Self {
            listener,
            address: bound,
        })
    }

    /// The address the listener is bound to, with the port the operating
    /// system chose.
    pub fn address(&self) -> SocketAddr {
        self.address
    }
}

/// A bound listener for remote devices, on any address.
///
/// It is served only by [`serve_remote`], which speaks TLS on every
/// connection and checks the device credential of every request.
#[derive(Debug)]
pub struct RemoteListener {
    listener: TcpListener,
    address: SocketAddr,
}

impl RemoteListener {
    /// Binds a listener to `address`, which may be any address; port 0 lets
    /// the operating system choose a free port.
    pub async fn bind(address: SocketAddr) -> Result<Self, TransportError> {
        let bind_error = |source| TransportError::Bind { address, source };
        let listener = TcpListener::bind(address).await.map_err(bind_error)?;
        let bound = listener.local_addr().map_err(bind_error)?;
        Ok(Self {
            listener,
            address: bound,
        })
    }

    /// The address the listener is bound to, with the port the operating
    /// system chose.
    pub fn address(&self) -> SocketAddr {
        self.address
    }
}

/// The state of one connection's requests: the service, the connection,
/// and who is on the other end, which the listener decides: a local client
/// on the local listener, an enrolled device on the remote one.
#[derive(Debug, Clone)]
struct Connection {
    service: Arc<Service>,
    client: Arc<ClientConnection>,
    caller: Caller,
}

/// Accepts and serves connections on `listener` until the service stops
/// serving, admitting only requests that carry `token`.
pub async fn serve(listener: Listener, service: Arc<Service>, token: Arc<LocalToken>) {
    let router =
        http::local_router().layer(middleware::from_fn_with_state(token, auth::require_token));
    while let Some((stream, _)) = accept(&listener.listener, &service).await {
        let app = app(&router, &service, Caller::Local);
        tokio::spawn(serve_http(stream, app, Arc::clone(&service)));
    }
}

/// Accepts connections on `listener` until the service stops serving, and
/// serves each one, once its TLS handshake with `config` completed, through
/// the remote router behind the device credential check; meanwhile it runs
/// the service's revocation watch.
pub async fn serve_remote(
    listener: RemoteListener,
    service: Arc<Service>,
    config: Arc<ServerConfig>,
) {
    let router = http::remote_router().layer(middleware::from_fn_with_state(
        Arc::clone(&service),
        device::require_device,
    ));
    let acceptor = TlsAcceptor::from(config);
    let accepting = async {
        while let Some((stream, peer)) = accept(&listener.listener, &service).await {
            let (acceptor, router, service) =
                (acceptor.clone(), router.clone(), Arc::clone(&service));
            // The handshake runs in the connection's own task, so a peer
            // that stalls holds back no other.
            tokio::spawn(async move {
                if let Some(stream) = tls::handshake(&acceptor, stream, peer, &service).await {
                    let app = app(&router, &service, Caller::Device);
                    serve_http(stream, app, service).await;
                }
            });
        }
    };
    tokio::join!(accepting, service.follow_revocations());
}

/// The next accepted connection and its peer's address, or `None` once the
/// service stopped serving.
async fn accept(listener: &TcpListener, service: &Service) -> Option<(TcpStream, SocketAddr)> {
    loop {
        let accepted = tokio::select! {
            biased;
            () = service.stopping() => return None,
            accepted = listener.accept() => accepted,
        };
        match accepted {
            Ok((stream, peer)) => {
                // Small responses go out at once instead of waiting to be
                // merged.
                let _ = stream.set_nodelay(true);
                return Some((stream, peer));
            }
            Err(error) => {
                // A connection that failed before it was accepted concerns
                // that client only; any other failure, such as running out of
                // file descriptors, passes with time.
                if !is_connection_error(&error) {
                    tokio::time::sleep(ACCEPT_RETRY).await;
                }
            }
        }
    }
}

/// The router of one new connection of `caller`, with its own
/// [`ClientConnection`].
fn app(
    router: &Router<Connection>,
    service: &Arc<Service>,
    caller: Caller,
) -> TowerToHyperService<Router> {
    let connection = Connection {
        service: Arc::clone(service),
        client: Arc::new(service.connect()),
        caller,
    };
    TowerToHyperService::new(router.clone().with_state(connection))
}

/// Serves `io` as HTTP/1.1 with upgrades through `app` until the connection
/// ends, or, once the service stops serving, until the request it is
/// answering, if any, is answered.
async fn serve_http<I>(io: I, app: TowerToHyperService<Router>, service: Arc<Service>)
where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let served = http1::Builder::new()
        .serve_connection(TokioIo::new(io), app)
        .with_upgrades();
    tokio::pin!(served);
    // A connection that fails ends; its error concerns its client only, and
    // the client sees the connection close.
    tokio::select! {
        _ = served.as_mut() => return,
        () = service.stopping() => served.as_mut().graceful_shutdown(),
    }
    let _ = served.await;
}

fn is_connection_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_addresses_are_accepted() {
        for address in ["127.0.0.1:0", "127.0.0.1:4100", "[::1]:0"] {
            assert!(
                check_loopback(address.parse().unwrap()).is_ok(),
                "{address}"
            );
        }
        for address in ["0.0.0.0:0", "192.168.1.2:4100", "[::]:0"] {
            let error = check_loopback(address.parse().unwrap()).unwrap_err();
            assert!(
                matches!(error, TransportError::NotLoopback { .. }),
                "{address}"
            );
            assert!(error.to_string().contains(address), "{error}");
        }
    }
}
