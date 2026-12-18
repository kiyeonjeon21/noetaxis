//! The remote listener of a real `noetaxisd run`, for the tests of remote
//! access: a daemon started with `--remote-listen 127.0.0.1:0`, enrollment
//! tokens issued by `noetaxisd device token`, enrolled devices, and clients
//! that speak TLS and pin the daemon's certificate by its fingerprint.
//!
//! [`RemoteDaemon::start_with`] starts the daemon through
//! [`Daemon::start_with`] and reads the line it prints before its readiness
//! line, `noetaxisd remote listen=<HOST:PORT> fingerprint=<SHA256>`, for the
//! remote address and the fingerprint, checking the address against the
//! state directory's remote-address file.
//! Every TLS client of this module trusts the server only when its
//! certificate's SHA-256 fingerprint is the pinned one ([`PinnedFingerprint`]),
//! and checks the handshake signatures with the rustls provider's own
//! functions.
//! [`TlsClient`] is one HTTP/1.1 connection over TLS, like the harness's
//! [`Client`](super::Client) over TCP; [`RemoteDaemon::handshake`] attempts
//! the WebSocket upgrade of a path over TLS; [`Follower`] is one event
//! stream of a workspace, over TLS as a device or over TCP with the local
//! token, whose reads wait at most [`DEADLINE`].
//!
//! It is not part of `daemon_support/mod.rs`, which every daemon protocol
//! test includes and uses whole: a test binary of the remote listener
//! includes it with `#[path = "daemon_support/remote.rs"] mod
//! remote_support;` beside `mod daemon_support;` at its root, and uses all
//! of it.

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper::body::Bytes;
use hyper::client::conn::http1::{self, SendRequest};
use hyper_util::rt::TokioIo;
use noetaxis_protocol::local::{self, AUTHORIZATION_HEADER, IDEMPOTENCY_KEY_HEADER, bearer};
use noetaxis_protocol::remote::{
    ENROLL_PATH, EnrollmentPayload, REMOTE_ADDRESS_FILE, device_authorization,
};
use noetaxis_protocol::{EnrollResponse, Event, ServerMessage, Subscribed};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, aws_lc_rs};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::runtime::{self, Runtime};
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::HandshakeError;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::{self, Message, WebSocket};

use crate::daemon_support::{DEADLINE, Daemon, Reply};

/// The server name every TLS client sends; the daemon's certificate is
/// trusted by its fingerprint, not by a name.
const SERVER_NAME: &str = "noetaxisd";

/// A `noetaxisd run` with a remote listener.
pub struct RemoteDaemon {
    /// The daemon, with its local listener.
    pub daemon: Daemon,
    /// The remote listener's address.
    pub address: SocketAddr,
    /// The fingerprint of the daemon's certificate, as its remote line
    /// prints it.
    pub fingerprint: String,
    state_dir: PathBuf,
}

impl RemoteDaemon {
    /// Starts `noetaxisd run` on `state_dir` with `--remote-listen
    /// 127.0.0.1:0` and the arguments and environment variables
    /// `configure` adds, and reads its remote line.
    pub fn start_with(state_dir: &Path, configure: impl FnOnce(&mut Command)) -> Self {
        let daemon = Daemon::start_with(state_dir, |command| {
            command.args(["--remote-listen", "127.0.0.1:0"]);
            configure(command);
        });
        let [line] = daemon.preamble.as_slice() else {
            panic!("expected one remote line, got {:?}", daemon.preamble);
        };
        let (address, fingerprint) = line
            .strip_prefix("noetaxisd remote listen=")
            .and_then(|rest| rest.split_once(" fingerprint="))
            .unwrap_or_else(|| panic!("not a remote line: {line}"));
        let address: SocketAddr = address.parse().unwrap();
        let fingerprint = fingerprint.to_owned();
        assert!(address.ip().is_loopback(), "{line}");
        assert_ne!(address, daemon.address(), "{line}");
        assert_eq!(fingerprint.len(), 64, "{line}");
        assert_eq!(
            fs::read_to_string(state_dir.join(REMOTE_ADDRESS_FILE)).unwrap(),
            format!("{address}\n")
        );
        Self {
            daemon,
            address,
            fingerprint,
            state_dir: state_dir.to_path_buf(),
        }
    }

    /// The payload of a new enrollment token valid for `ttl`, printed by
    /// `noetaxisd device token --ttl <ttl>` beside the daemon; it names the
    /// daemon's fingerprint and remote address.
    pub fn token(&self, ttl: &str) -> EnrollmentPayload {
        let output = Command::new(env!("CARGO_BIN_EXE_noetaxisd"))
            .arg("--state-dir")
            .arg(&self.state_dir)
            .args(["device", "token", "--ttl", ttl])
            .env_remove("NOETAXIS_STATE_DIR")
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let payload = EnrollmentPayload::parse(&stdout).unwrap();
        assert_eq!(payload.fingerprint(), self.fingerprint);
        assert_eq!(payload.address(), Some(self.address.to_string().as_str()));
        payload
    }

    /// A new TLS connection to the remote listener, pinned to the daemon's
    /// fingerprint, whose requests carry the `Authorization` value
    /// `authorization`, or none.
    pub fn connect(&self, authorization: Option<&str>) -> TlsClient {
        TlsClient::connect(self.address, &self.fingerprint, authorization)
    }

    /// Enrolls a device named `name` with the enrollment token `token`, on
    /// a new connection without a credential.
    pub fn enroll(&self, token: &str, name: &str) -> Reply {
        self.connect(None).post(
            ENROLL_PATH,
            None,
            &json!({ "token": token, "name": name }).to_string(),
        )
    }

    /// A new device named `name`, enrolled with a fresh token.
    pub fn enrolled(&self, name: &str) -> Device {
        let payload = self.token("10m");
        let enrolled: EnrollResponse = self.enroll(payload.token(), name).json();
        assert!(enrolled.device_id.starts_with("dev_"), "{enrolled:?}");
        Device {
            id: enrolled.device_id,
            secret: enrolled.device_secret,
        }
    }

    /// Attempts the WebSocket handshake of `path` over TLS with the
    /// `Authorization` value `authorization`, or none, and returns the
    /// daemon's answer: status 101 and an empty body when it accepted the
    /// upgrade, whose WebSocket is then closed, or the status and the body
    /// of a refusal.
    pub fn handshake(&self, path: &str, authorization: Option<&str>) -> Reply {
        let mut request = format!("wss://{}{path}", self.address)
            .into_client_request()
            .unwrap();
        if let Some(authorization) = authorization {
            request.headers_mut().insert(
                AUTHORIZATION_HEADER,
                HeaderValue::from_str(authorization).unwrap(),
            );
        }
        match tungstenite::client(request, tls_stream(self.address, &self.fingerprint)) {
            Ok((mut socket, response)) => {
                let _ = socket.close(None);
                Reply {
                    status: response.status().as_u16(),
                    body: String::new(),
                }
            }
            Err(HandshakeError::Failure(tungstenite::Error::Http(response))) => Reply {
                status: response.status().as_u16(),
                body: String::from_utf8(response.body().clone().unwrap_or_default()).unwrap(),
            },
            Err(error) => panic!("the WebSocket handshake of {path} failed: {error}"),
        }
    }

    /// Subscribes to the event stream of `workspace_id` on the remote
    /// listener as `device`, after the cursor `after`.
    pub fn follow(
        &self,
        device: &Device,
        workspace_id: &str,
        after: u64,
    ) -> (Follower, Subscribed) {
        let url = format!("wss://{}{}", self.address, local::events_path(workspace_id));
        let stream = tls_stream(self.address, &self.fingerprint);
        Follower::subscribe(&url, stream, &device.authorization(), after)
    }
}

/// An enrolled device's credential.
#[derive(Debug, Clone)]
pub struct Device {
    /// Its `dev_` ID.
    pub id: String,
    /// Its secret.
    pub secret: String,
}

impl Device {
    /// The `Authorization` value of the device.
    pub fn authorization(&self) -> String {
        device_authorization(&self.id, &self.secret)
    }
}

/// The TLS client configuration that trusts only a certificate with the
/// SHA-256 fingerprint `fingerprint`.
fn client_config(fingerprint: &str) -> Arc<ClientConfig> {
    let provider = Arc::new(aws_lc_rs::default_provider());
    let verifier = PinnedFingerprint {
        fingerprint: fingerprint.to_owned(),
        provider: Arc::clone(&provider),
    };
    Arc::new(
        ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth(),
    )
}

/// A blocking TLS stream to `address`, pinned to `fingerprint`, whose
/// reads and writes wait at most [`DEADLINE`]; the handshake runs on the
/// first read or write.
pub fn tls_stream(
    address: SocketAddr,
    fingerprint: &str,
) -> StreamOwned<ClientConnection, TcpStream> {
    let socket = TcpStream::connect(address).unwrap();
    socket.set_read_timeout(Some(DEADLINE)).unwrap();
    socket.set_write_timeout(Some(DEADLINE)).unwrap();
    let name = ServerName::try_from(SERVER_NAME).unwrap();
    let connection = ClientConnection::new(client_config(fingerprint), name).unwrap();
    StreamOwned::new(connection, socket)
}

/// Trusts a server certificate only when its SHA-256 fingerprint is the
/// pinned one, and checks the handshake signatures with the provider.
#[derive(Debug)]
struct PinnedFingerprint {
    fingerprint: String,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedFingerprint {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let digest = Sha256::digest(end_entity.as_ref());
        let presented: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        if presented == self.fingerprint {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(format!(
                "the certificate fingerprint {presented} is not the pinned {}",
                self.fingerprint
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

/// One HTTP/1.1 connection over TLS to the remote listener.
pub struct TlsClient {
    runtime: Runtime,
    sender: SendRequest<Full<Bytes>>,
    authorization: Option<String>,
}

impl TlsClient {
    /// Opens a TLS connection to `address`, pinned to `fingerprint`, whose
    /// requests carry the `Authorization` value `authorization`, or none.
    pub fn connect(address: SocketAddr, fingerprint: &str, authorization: Option<&str>) -> Self {
        let runtime = runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let connector = TlsConnector::from(client_config(fingerprint));
        let sender = runtime.block_on(async {
            tokio::time::timeout(DEADLINE, async {
                let stream = tokio::net::TcpStream::connect(address).await.unwrap();
                stream.set_nodelay(true).unwrap();
                let name = ServerName::try_from(SERVER_NAME).unwrap();
                let stream = connector.connect(name, stream).await.unwrap();
                let (sender, connection) = http1::handshake(TokioIo::new(stream)).await.unwrap();
                tokio::spawn(async move {
                    let _ = connection.await;
                });
                sender
            })
            .await
            .unwrap_or_else(|_| panic!("no TLS connection to {address} within {DEADLINE:?}"))
        });
        Self {
            runtime,
            sender,
            authorization: authorization.map(str::to_owned),
        }
    }

    /// `GET path`.
    pub fn get(&mut self, path: &str) -> Reply {
        self.send("GET", path, None, None)
    }

    /// `POST path` with the JSON body `body` and, when given, the
    /// idempotency key `key`.
    pub fn post(&mut self, path: &str, key: Option<&str>, body: &str) -> Reply {
        self.send("POST", path, key, Some(body))
    }

    fn send(&mut self, method: &str, path: &str, key: Option<&str>, body: Option<&str>) -> Reply {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("host", SERVER_NAME);
        if let Some(authorization) = &self.authorization {
            request = request.header(AUTHORIZATION_HEADER, authorization);
        }
        if let Some(key) = key {
            request = request.header(IDEMPOTENCY_KEY_HEADER, key);
        }
        if body.is_some() {
            request = request.header("content-type", "application/json");
        }
        let request = request
            .body(Full::new(Bytes::from(body.unwrap_or_default().to_owned())))
            .unwrap();
        let sender = &mut self.sender;
        self.runtime.block_on(async {
            tokio::time::timeout(DEADLINE, async {
                sender.ready().await.unwrap();
                let response = sender.send_request(request).await.unwrap();
                let status = response.status().as_u16();
                let body = response.into_body().collect().await.unwrap().to_bytes();
                Reply {
                    status,
                    body: String::from_utf8(body.to_vec()).unwrap(),
                }
            })
            .await
            .unwrap_or_else(|_| panic!("no response to {method} {path} within {DEADLINE:?}"))
        })
    }
}

/// What a [`Follower`] received.
#[derive(Debug)]
pub enum Received {
    /// The next event.
    Event(Event),
    /// The daemon closed the stream with this code and reason.
    Closed(u16, String),
}

/// One event stream of a workspace, over any blocking stream.
pub struct Follower {
    socket: WebSocket<Box<dyn ReadWrite>>,
}

/// A blocking stream a [`Follower`] reads and writes.
pub trait ReadWrite: Read + Write + Send {}

impl<T: Read + Write + Send> ReadWrite for T {}

impl Follower {
    /// Subscribes to the event stream of `workspace_id` on `daemon`'s local
    /// listener with its local token, after the cursor `after`.
    pub fn local(daemon: &Daemon, workspace_id: &str, after: u64) -> (Self, Subscribed) {
        let url = format!(
            "ws://{}{}",
            daemon.address(),
            local::events_path(workspace_id)
        );
        let stream = TcpStream::connect(daemon.address()).unwrap();
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        stream.set_write_timeout(Some(DEADLINE)).unwrap();
        Self::subscribe(&url, stream, &bearer(daemon.token()), after)
    }

    fn subscribe(
        url: &str,
        stream: impl ReadWrite + 'static,
        authorization: &str,
        after: u64,
    ) -> (Self, Subscribed) {
        let mut request = url.into_client_request().unwrap();
        request.headers_mut().insert(
            AUTHORIZATION_HEADER,
            HeaderValue::from_str(authorization).unwrap(),
        );
        let stream: Box<dyn ReadWrite> = Box::new(stream);
        let (socket, response) = tungstenite::client(request, stream)
            .unwrap_or_else(|error| panic!("the WebSocket handshake of {url} failed: {error}"));
        assert_eq!(response.status().as_u16(), 101);
        let mut follower = Self { socket };
        follower
            .socket
            .send(Message::text(
                json!({ "type": "subscribe", "versions": [1], "after": after }).to_string(),
            ))
            .unwrap();
        match follower.message() {
            ServerMessage::Subscribed(subscribed) => (follower, subscribed),
            other => panic!("expected subscribed, got {other:?}"),
        }
    }

    /// The next server message of a stream that must stay open.
    fn message(&mut self) -> ServerMessage {
        self.next()
            .unwrap_or_else(|close| panic!("the stream closed: {close:?}"))
    }

    /// The next server message, or the close frame that ended the stream.
    fn next(&mut self) -> Result<ServerMessage, Option<CloseFrame>> {
        loop {
            match self.socket.read() {
                Ok(Message::Text(text)) => {
                    return Ok(serde_json::from_str(text.as_str())
                        .unwrap_or_else(|error| panic!("{error}: {}", text.as_str())));
                }
                Ok(Message::Close(frame)) => return Err(frame),
                Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => {}
                Ok(other) => panic!("expected a text message, got {other:?}"),
                Err(error) => panic!("no message within {DEADLINE:?}: {error}"),
            }
        }
    }

    /// The next event, or the code and reason the daemon closed the stream
    /// with.
    pub fn receive(&mut self) -> Received {
        match self.next() {
            Ok(ServerMessage::Event(frame)) => Received::Event(frame.event),
            Ok(other) => panic!("expected an event, got {other:?}"),
            Err(frame) => {
                let frame = frame.unwrap_or_else(|| panic!("a close frame without a code"));
                Received::Closed(u16::from(frame.code), frame.reason.as_str().to_owned())
            }
        }
    }

    /// The next event of the stream.
    pub fn event(&mut self) -> Event {
        match self.receive() {
            Received::Event(event) => event,
            Received::Closed(code, reason) => panic!("the stream closed: {code} {reason}"),
        }
    }
}
