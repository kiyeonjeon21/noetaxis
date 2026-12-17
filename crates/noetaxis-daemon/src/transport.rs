//! The local transport: the daemon's loopback listener and the session
//! protocol on it, HTTP requests and the WebSocket event stream.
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
//! - `auth` refuses every request, the negotiation and every upgrade
//!   included, that does not carry the local token, before any route runs.
//! - `http` maps the paths of [`noetaxis_protocol::local`] to the service;
//!   each mutating request holds an admission of the service while it runs,
//!   and is refused with `shutting_down` once the service stops serving.
//! - `ws` upgrades the event stream path to a WebSocket and carries one
//!   subscription of the service on it, in a task of its own.

mod auth;
mod http;
mod ws;

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::middleware;
use hyper::server::conn::http1;
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use tokio::net::TcpListener;

use crate::local_auth::LocalToken;
use crate::service::{ClientConnection, Service};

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

/// The state of one connection's requests: the service and the connection.
#[derive(Debug, Clone)]
struct Connection {
    service: Arc<Service>,
    client: Arc<ClientConnection>,
}

/// Accepts and serves connections on `listener` until the service stops
/// serving, admitting only requests that carry `token`.
pub async fn serve(listener: Listener, service: Arc<Service>, token: Arc<LocalToken>) {
    let router = http::router().layer(middleware::from_fn_with_state(token, auth::require_token));
    loop {
        let accepted = tokio::select! {
            biased;
            () = service.stopping() => return,
            accepted = listener.listener.accept() => accepted,
        };
        let stream = match accepted {
            Ok((stream, _)) => stream,
            Err(error) => {
                // A connection that failed before it was accepted concerns
                // that client only; any other failure, such as running out of
                // file descriptors, passes with time.
                if !is_connection_error(&error) {
                    tokio::time::sleep(ACCEPT_RETRY).await;
                }
                continue;
            }
        };
        // Small responses go out at once instead of waiting to be merged.
        let _ = stream.set_nodelay(true);
        let connection = Connection {
            service: Arc::clone(&service),
            client: Arc::new(service.connect()),
        };
        let app = TowerToHyperService::new(router.clone().with_state(connection));
        let service = Arc::clone(&service);
        tokio::spawn(async move {
            let served = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), app)
                .with_upgrades();
            tokio::pin!(served);
            // A connection that fails ends; its error concerns its client
            // only, and the client sees the connection close.
            tokio::select! {
                _ = served.as_mut() => return,
                () = service.stopping() => served.as_mut().graceful_shutdown(),
            }
            let _ = served.await;
        });
    }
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
