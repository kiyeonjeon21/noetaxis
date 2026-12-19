//! A real `noetaxisd run` for the protocol tests, and a client of its local
//! transport.
//!
//! [`Daemon::start`] spawns `env!("CARGO_BIN_EXE_noetaxisd")` on a state
//! directory with `--listen 127.0.0.1:0`, so the operating system gives each
//! daemon a free port of its own, waits with a generous deadline for its
//! readiness line, parses the listening address from it and reads the local
//! token from the token file of the state directory.
//! [`Daemon::start_with`] does the same with the flags and environment
//! variables a test adds, such as `--event-retention`; the settings of `run`
//! are removed from the inherited environment, so only a test sets them.
//! Every daemon it spawns uses the file secret backend
//! (`NOETAXIS_SECRET_BACKEND=file`), so no test that uses it touches an OS
//! keyring; a test can still select another backend with the flag.
//! No fixed sleep gates an assertion: every wait is for a line, a response or
//! an exit.
//! A daemon is killed and waited for when it is dropped.
//!
//! [`Client`] is one HTTP/1.1 connection to the daemon, kept open across its
//! requests until it is dropped, which drops the connection; its
//! [`Client::send_raw`] answers the body as bytes, for the pages of an
//! artifact, which are Arrow IPC and not text.
//! [`websocket_handshake`] attempts the WebSocket upgrade of the event
//! stream, with the headers a client chooses.
//!
//! Every test binary that includes this module uses all of it.
//! A test that records every protocol message it exchanges, both ways, also
//! includes `capture.rs` beside this file, which sends its requests through
//! a [`Client`]; it is a module of its own so that the binaries that do not
//! capture need not use it.
//! A test of queries and artifacts likewise includes `queries.rs` beside this
//! file, the helpers that create blocks, run queries, wait for their states,
//! follow events and decode pages.
//! A test that stops a daemon with a signal includes `signals.rs` beside this
//! file, which sends a signal to the daemon's process and waits for its exit
//! status; it reaches the daemon's process through the crate-visible fields
//! of [`Daemon`].
//! A test of the remote listener includes `remote.rs` beside this file,
//! which starts the daemon with `--remote-listen` and reads the remote line
//! the daemon prints before its readiness line from [`Daemon`]'s preamble.
//! A test of approvals includes `approvals.rs` beside this file, a client
//! with a discovered source that proposes corrections, reads approvals and
//! reads the state of the source's graph a decision may change.
//! A test of terminals includes `terminals.rs` beside this file, which
//! creates terminals, follows their output streams and waits for their
//! states and persisted screens.
//! A test of Agent blocks includes `agents.rs` beside this file, which runs
//! the daemon with the fake Claude Code of `examples/fake_claude.rs`,
//! creates Agent blocks, sends them messages and follows their turns'
//! events.
//! A test of terminal leaks includes `processes.rs` beside this file, which
//! counts a daemon's open descriptors and reads the state, parent and
//! children of processes from outside the daemon.

use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper::body::Bytes;
use hyper::client::conn::http1::{self, SendRequest};
use hyper_util::rt::TokioIo;
use noetaxis_protocol::ErrorBody;
use noetaxis_protocol::local::{
    ADDRESS_FILE, AUTHORIZATION_HEADER, IDEMPOTENCY_KEY_HEADER, TOKEN_FILE, bearer,
};
use serde::de::DeserializeOwned;
use tokio::net::TcpStream;
use tokio::runtime::{self, Runtime};
use tokio_tungstenite::tungstenite::Error as WsError;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

/// How long a test waits for a line, a response or an exit before it fails.
pub const DEADLINE: Duration = Duration::from_secs(120);

/// A `noetaxisd run` child, killed and waited for when dropped.
pub struct Daemon {
    pub(crate) child: Child,
    pub(crate) stdout: Receiver<String>,
    pub(crate) stderr: Receiver<String>,
    /// The lines before the readiness line: the remote line of a daemon
    /// with a remote listener, else none.
    pub(crate) preamble: Vec<String>,
    pub(crate) readiness: String,
    address: SocketAddr,
    token: String,
}

/// What a stopped daemon wrote.
pub struct Stopped {
    /// Its whole stdout, the remote and readiness lines included.
    pub stdout: String,
    /// Its whole stderr.
    pub stderr: String,
}

impl Daemon {
    /// Spawns `noetaxisd run` on `state_dir` with an ephemeral loopback port
    /// and waits for its readiness line.
    pub fn start(state_dir: &Path) -> Self {
        Self::start_with(state_dir, |_| {})
    }

    /// [`Daemon::start`] with the arguments after `run --listen
    /// 127.0.0.1:0` and the environment variables `configure` adds.
    pub fn start_with(state_dir: &Path, configure: impl FnOnce(&mut Command)) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_noetaxisd"));
        command
            .arg("--state-dir")
            .arg(state_dir)
            .args(["run", "--listen", "127.0.0.1:0"])
            .env_remove("NOETAXIS_STATE_DIR")
            .env_remove("NOETAXIS_EVENT_RETENTION")
            .env_remove("NOETAXIS_EVENT_BUFFER")
            .env_remove("NOETAXIS_LOG_LEVEL")
            .env_remove("NOETAXIS_ARTIFACT_MAX_ROWS")
            .env_remove("NOETAXIS_ARTIFACT_MAX_BYTES")
            .env_remove("NOETAXIS_WORKSPACE_QUOTA_BYTES")
            .env_remove("NOETAXIS_TERMINAL_SCROLLBACK_BYTES")
            .env_remove("NOETAXIS_CLAUDE_CODE")
            .env_remove("NOETAXIS_EXECUTABLE")
            .env("NOETAXIS_SECRET_BACKEND", "file")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure(&mut command);
        let mut child = command.spawn().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (line_sender, stdout_lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if line_sender.send(line).is_err() {
                    break;
                }
            }
        });
        let mut stderr = child.stderr.take().unwrap();
        let (text_sender, stderr_text) = mpsc::channel();
        thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            let _ = text_sender.send(text);
        });

        let mut preamble = Vec::new();
        let readiness = loop {
            let line = match stdout_lines.recv_timeout(DEADLINE) {
                Ok(line) => line,
                Err(RecvTimeoutError::Timeout) => panic!("no readiness line within {DEADLINE:?}"),
                Err(RecvTimeoutError::Disconnected) => panic!(
                    "noetaxisd closed its stdout before its readiness line; stderr: {}",
                    stderr_text.recv_timeout(DEADLINE).unwrap_or_default()
                ),
            };
            // Only the remote line may come before the readiness line.
            if line.starts_with("noetaxisd remote ") {
                preamble.push(line);
            } else {
                break line;
            }
        };
        let (address, named_state_dir) = parse_readiness(&readiness);
        assert_eq!(named_state_dir, state_dir, "{readiness}");
        assert_eq!(
            fs::read_to_string(state_dir.join(ADDRESS_FILE)).unwrap(),
            format!("{address}\n")
        );
        let token = fs::read_to_string(state_dir.join(TOKEN_FILE)).unwrap();
        let token = token
            .strip_suffix('\n')
            .unwrap_or_else(|| panic!("the token file holds no line"))
            .to_owned();
        Self {
            child,
            stdout: stdout_lines,
            stderr: stderr_text,
            preamble,
            readiness,
            address,
            token,
        }
    }

    /// The readiness line.
    pub fn readiness(&self) -> &str {
        &self.readiness
    }

    /// The listening address the readiness line names.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// The local token of the token file.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// A new connection that sends the daemon's local token.
    pub fn client(&self) -> Client {
        Client::connect(self.address, Some(&bearer(&self.token)))
    }

    /// Kills the daemon, waits for it and returns what it wrote.
    pub fn stop(mut self) -> Stopped {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
        let mut stdout: String = self
            .preamble
            .iter()
            .map(|line| format!("{line}\n"))
            .collect();
        stdout.push_str(&self.readiness);
        stdout.push('\n');
        loop {
            match self.stdout.recv_timeout(DEADLINE) {
                Ok(line) => {
                    stdout.push_str(&line);
                    stdout.push('\n');
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    panic!("the stdout of noetaxisd did not end within {DEADLINE:?}")
                }
            }
        }
        let stderr = self.stderr.recv_timeout(DEADLINE).unwrap();
        Stopped { stdout, stderr }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The address and the state directory of the readiness line
/// `noetaxisd ready listen=<ADDRESS> state-dir=<DIR>`.
pub fn parse_readiness(line: &str) -> (SocketAddr, PathBuf) {
    let (address, state_dir) = line
        .strip_prefix("noetaxisd ready listen=")
        .and_then(|rest| rest.split_once(" state-dir="))
        .unwrap_or_else(|| panic!("not a readiness line: {line}"));
    let address = address
        .parse()
        .unwrap_or_else(|error| panic!("no address in {line}: {error}"));
    (address, PathBuf::from(state_dir))
}

/// A current-thread runtime for one client.
fn client_runtime() -> Runtime {
    runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// The status and the body of a response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    /// The HTTP status.
    pub status: u16,
    /// The body, as text.
    pub body: String,
}

impl Reply {
    /// The body of a success, which must be status 200, as `T`.
    pub fn json<T: DeserializeOwned>(&self) -> T {
        assert_eq!(self.status, 200, "{}", self.body);
        serde_json::from_str(&self.body).unwrap_or_else(|error| panic!("{error}: {}", self.body))
    }

    /// The error body of a refusal, which must have `status`.
    pub fn error(&self, status: u16) -> ErrorBody {
        assert_eq!(self.status, status, "{}", self.body);
        serde_json::from_str(&self.body).unwrap_or_else(|error| panic!("{error}: {}", self.body))
    }
}

/// The status, the content type and the body of a response, as bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawReply {
    /// The HTTP status.
    pub status: u16,
    /// The `Content-Type` header, if any.
    pub content_type: Option<String>,
    /// The body.
    pub body: Vec<u8>,
}

/// One HTTP/1.1 connection to a daemon.
pub struct Client {
    runtime: Runtime,
    sender: SendRequest<Full<Bytes>>,
    authorization: Option<String>,
}

impl Client {
    /// Opens a connection to `address` whose requests carry the
    /// `Authorization` value `authorization`, or none.
    pub fn connect(address: SocketAddr, authorization: Option<&str>) -> Self {
        let runtime = client_runtime();
        let sender = runtime.block_on(async {
            let stream = TcpStream::connect(address).await.unwrap();
            stream.set_nodelay(true).unwrap();
            let (sender, connection) = http1::handshake(TokioIo::new(stream)).await.unwrap();
            tokio::spawn(async move {
                let _ = connection.await;
            });
            sender
        });
        Self {
            runtime,
            sender,
            authorization: authorization.map(str::to_owned),
        }
    }

    /// `GET path`.
    pub fn get(&mut self, path: &str) -> Reply {
        self.send("GET", path, &[], None)
    }

    /// `POST path` with the JSON body `body` and, when given, the
    /// idempotency key `key`.
    pub fn post(&mut self, path: &str, key: Option<&str>, body: &str) -> Reply {
        let headers: Vec<(&str, &str)> = key
            .map(|key| (IDEMPOTENCY_KEY_HEADER, key))
            .into_iter()
            .collect();
        self.send("POST", path, &headers, Some(body))
    }

    /// The WebSocket upgrade request of `path` sent as a plain request, so
    /// the whole body of a refusal is read.
    pub fn upgrade(&mut self, path: &str) -> Reply {
        self.send(
            "GET",
            path,
            &[
                ("connection", "upgrade"),
                ("upgrade", "websocket"),
                ("sec-websocket-version", "13"),
                ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
            ],
            None,
        )
    }

    /// `method path` with the extra headers `headers` and the JSON body
    /// `body`, if any, whose response body must be text.
    pub fn send(
        &mut self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> Reply {
        let RawReply {
            status,
            content_type,
            body,
        } = self.send_raw(method, path, headers, body);
        let body = String::from_utf8(body).unwrap_or_else(|_| {
            panic!("the {content_type:?} body of {method} {path} is not text; use send_raw")
        });
        Reply { status, body }
    }

    /// `method path` with the extra headers `headers` and the JSON body
    /// `body`, if any, answered with the body as bytes.
    pub fn send_raw(
        &mut self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> RawReply {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "localhost");
        if let Some(authorization) = &self.authorization {
            request = request.header(AUTHORIZATION_HEADER, authorization);
        }
        for (name, value) in headers {
            request = request.header(*name, *value);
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
                let content_type = response
                    .headers()
                    .get("content-type")
                    .map(|value| value.to_str().unwrap().to_owned());
                let body = response.into_body().collect().await.unwrap().to_bytes();
                RawReply {
                    status,
                    content_type,
                    body: body.to_vec(),
                }
            })
            .await
            .unwrap_or_else(|_| panic!("no response to {method} {path} within {DEADLINE:?}"))
        })
    }
}

/// Attempts the WebSocket handshake of `path` on `address` with the
/// `Authorization` value `authorization`, or none, and returns the daemon's
/// answer: status 101 and an empty body when it accepted the upgrade, whose
/// WebSocket is then closed, or the status and whatever of the body arrived
/// with the head of a refusal.
pub fn websocket_handshake(address: SocketAddr, path: &str, authorization: Option<&str>) -> Reply {
    client_runtime().block_on(async {
        tokio::time::timeout(DEADLINE, async {
            let mut request = format!("ws://{address}{path}")
                .into_client_request()
                .unwrap();
            if let Some(authorization) = authorization {
                request.headers_mut().insert(
                    AUTHORIZATION_HEADER,
                    HeaderValue::from_str(authorization).unwrap(),
                );
            }
            let stream = TcpStream::connect(address).await.unwrap();
            match tokio_tungstenite::client_async(request, stream).await {
                Ok((mut socket, response)) => {
                    let _ = socket.close(None).await;
                    Reply {
                        status: response.status().as_u16(),
                        body: String::new(),
                    }
                }
                Err(WsError::Http(response)) => Reply {
                    status: response.status().as_u16(),
                    body: String::from_utf8(response.body().clone().unwrap_or_default()).unwrap(),
                },
                Err(error) => panic!("the WebSocket handshake of {path} failed: {error}"),
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no handshake answer for {path} within {DEADLINE:?}"))
    })
}
