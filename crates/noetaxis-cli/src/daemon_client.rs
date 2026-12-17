//! `noetaxis daemon`: the minimal client of a running `noetaxisd`, over
//! session protocol version 1 and its local transport.
//!
//! It depends on the `noetaxis-protocol` crate and on a client transport, a
//! current-thread tokio runtime with one hyper HTTP/1.1 connection and a
//! tokio-tungstenite WebSocket for the event stream, and never on the daemon
//! crate.
//!
//! The daemon is found as `docs/protocol/v1.md` ("Local transport") says: the
//! address and the local token come from the files `listen-address` and
//! `local-token` of the state directory, chosen by `--state-dir`, else
//! `NOETAXIS_STATE_DIR`, else the platform default, and `--address` and
//! `--token-file` override either file.
//! The token is read only from a file, is sent only in the `Authorization`
//! header and is never printed.
//!
//! Every invocation negotiates the version first and uses one connection for
//! its requests.
//! A mutating request carries the `--idempotency-key` given, or a fresh random
//! one, which is printed as `idempotency-key <KEY>` before the request is sent,
//! so a retry with that key returns the first result.
//! Lines on stdout are those of the daemon's administrative commands where
//! they print the same records: `ok <ID> seq=<N>`, `workspace <ID>
//! seq=<LAST_SEQ> name=<NAME>`, `session <ID> <open|closed>` and `event <SEQ>
//! <TYPE> <SUBJECT_ID>`.
//! Every failure is one `error:` line on stderr, starting with the protocol
//! error code when the daemon refused the request, and exit status 1.
//!
//! `follow` keeps the sequence number of the last event it applied and drops
//! any event whose number is not greater ([`Cursor`]); it skips an event or a
//! stream message of a type it does not know with a `note:` line on stderr and
//! keeps reading.

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{Args, Subcommand};
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::client::conn::http1::{self, SendRequest};
use hyper::header::{AUTHORIZATION, CONTENT_TYPE, HOST, HeaderValue};
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::TokioIo;
use noetaxis_protocol::local::{
    self, ADDRESS_FILE, IDEMPOTENCY_KEY_HEADER, NEGOTIATE_PATH, TOKEN_FILE, WORKSPACES_PATH,
};
use noetaxis_protocol::{
    AttachResponse, ClientMessage, CloseSessionResponse, CreateSessionRequest,
    CreateSessionResponse, CreateWorkspaceRequest, CreateWorkspaceResponse, DetachResponse,
    DisconnectReason, ErrorBody, Event, EventFrame, IdempotencyKey, InvalidIdempotencyKey,
    ListSessionsResponse, ListWorkspacesResponse, NegotiateRequest, NegotiateResponse,
    RenameWorkspaceRequest, RenameWorkspaceResponse, SUPPORTED_VERSIONS, ServerMessage, Session,
    SessionState, ShowWorkspaceResponse, Snapshot, Subscribe, Workspace,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;

use crate::Failure;

/// The environment variable that selects the state directory when
/// `--state-dir` is absent, the same as the daemon's.
const STATE_DIR_VAR: &str = "NOETAXIS_STATE_DIR";

/// The name of the state directory under the platform's base directory, the
/// same as the daemon's.
const STATE_DIR_NAME: &str = "noetaxis";

/// How long one request, its connection included, may take before the client
/// gives up; the event stream of `follow` has no such bound.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// The number of random bytes of a generated idempotency key, printed as
/// twice as many hexadecimal digits.
const GENERATED_KEY_BYTES: usize = 16;

/// The client's options and its command.
#[derive(Debug, Args)]
pub struct DaemonArgs {
    #[command(flatten)]
    target: Target,

    #[command(subcommand)]
    command: DaemonCommand,
}

/// Where the daemon is and how to authenticate to it.
#[derive(Debug, Args)]
struct Target {
    /// The daemon's state directory, which holds its address and local token
    /// files, listen-address and local-token.
    ///
    /// Without this flag, the NOETAXIS_STATE_DIR environment variable selects
    /// it; without either, the default is that of noetaxisd:
    /// $HOME/Library/Application Support/noetaxis on macOS, and
    /// $XDG_STATE_HOME/noetaxis, else $HOME/.local/state/noetaxis, on Linux.
    #[arg(long, global = true, value_name = "DIR")]
    state_dir: Option<PathBuf>,

    /// The daemon's address, instead of the one in the listen-address file.
    #[arg(long, global = true, value_name = "HOST:PORT")]
    address: Option<SocketAddr>,

    /// The file that holds the local token, instead of the local-token file of
    /// the state directory. The token itself is never taken as a flag value
    /// and never printed.
    #[arg(long, global = true, value_name = "FILE")]
    token_file: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum DaemonCommand {
    /// Lists, shows, creates and renames workspaces.
    #[command(subcommand)]
    Workspace(WorkspaceCommand),

    /// Lists, creates and closes the sessions of a workspace.
    #[command(subcommand)]
    Session(SessionCommand),

    /// Attaches to an open session, prints the snapshot of its workspace with
    /// the sequence number it reflects, and detaches.
    ///
    /// It prints `attached <SESSION_ID>`, the snapshot lines of `snapshot`
    /// and `detached <SESSION_ID>`. Attaching and detaching change no state
    /// and record no event.
    Attach {
        /// The session ID.
        session_id: String,
    },

    /// Prints the snapshot of a workspace with the sequence number it
    /// reflects.
    ///
    /// The first line is `snapshot <WORKSPACE_ID> seq=<N>`, then the
    /// workspace line, `session <ID> <open|closed>` for each session and
    /// `block <ID> <TYPE> <LIFECYCLE> version=<V>` for each block, as they
    /// stand at event N. Following the workspace with `--after N` continues
    /// from it with no gap.
    Snapshot {
        /// The workspace ID.
        workspace_id: String,
    },

    /// Follows the event stream of a workspace until the daemon closes it.
    ///
    /// It prints `following <WORKSPACE_ID> after=<SEQ> latest_seq=<N>` once
    /// subscribed, then `event <SEQ> <TYPE> <SUBJECT_ID>` for each event after
    /// the cursor: the retained ones up to N, then each new one as it
    /// commits. Each sequence number is printed at most once: an event whose
    /// number is not greater than the last one printed is dropped. An event
    /// or a message of a type this client does not know is skipped with a
    /// `note:` line on stderr. A cursor outside the retained events is
    /// refused with the error resnapshot_required: take a snapshot and follow
    /// from its sequence number. When the daemon closes the stream, the error
    /// line names the reason and the last sequence number printed, to follow
    /// again from.
    Follow {
        /// The workspace ID.
        workspace_id: String,
        /// The sequence number of the last event already applied; the stream
        /// starts after it. 0 replays every retained event.
        #[arg(long, value_name = "SEQ", default_value_t = 0)]
        after: u64,
    },
}

#[derive(Debug, Subcommand)]
enum WorkspaceCommand {
    /// Prints `workspace <ID> seq=<LAST_SEQ> name=<NAME>` for every
    /// workspace.
    List,
    /// Prints the workspace line, then `session <ID> <open|closed>` for each
    /// of its sessions.
    Show {
        /// The workspace ID.
        id: String,
    },
    /// Creates a workspace and prints `ok <ID> seq=<N>`.
    Create {
        /// Its name; several workspaces may share one.
        name: String,
        #[command(flatten)]
        key: KeyArg,
    },
    /// Renames a workspace, keeping its ID, and prints `ok <ID> seq=<N>`, or
    /// `ok <ID> unchanged` when it already has the name.
    Rename {
        /// The workspace ID.
        id: String,
        /// Its new name.
        name: String,
        #[command(flatten)]
        key: KeyArg,
    },
}

#[derive(Debug, Subcommand)]
enum SessionCommand {
    /// Prints `session <ID> <open|closed>` for every session of a workspace,
    /// closed ones included.
    List {
        /// The workspace ID.
        workspace_id: String,
    },
    /// Creates an open session in a workspace and prints `ok <ID> seq=<N>`.
    Create {
        /// The workspace ID.
        workspace_id: String,
        #[command(flatten)]
        key: KeyArg,
    },
    /// Closes an open session, which stays listed as closed, and prints
    /// `ok <ID> seq=<N>`.
    Close {
        /// The session ID.
        id: String,
        #[command(flatten)]
        key: KeyArg,
    },
}

/// The idempotency key of a mutating command.
#[derive(Debug, Args)]
struct KeyArg {
    /// The idempotency key of the change, 1 to 128 printable ASCII characters
    /// without spaces. Without it, a fresh random key is printed as
    /// `idempotency-key <KEY>` before the request; sending the same command
    /// again with that key returns the first result instead of changing
    /// anything again.
    #[arg(long, value_name = "KEY", value_parser = parse_key)]
    idempotency_key: Option<IdempotencyKey>,
}

fn parse_key(text: &str) -> Result<IdempotencyKey, InvalidIdempotencyKey> {
    IdempotencyKey::new(text)
}

/// Why a client command failed.
#[derive(Debug)]
pub enum ClientError {
    /// The daemon refused the request with this structured error.
    Refused(ErrorBody),
    /// The daemon closed the event stream; `last_seq` is the sequence number
    /// of the last event printed.
    Closed {
        /// The reason of the close code, if it is one of the protocol's.
        reason: Option<DisconnectReason>,
        /// The sequence number to follow again from.
        last_seq: u64,
    },
    /// The daemon could not be found, reached or understood.
    Local(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(body) => {
                write!(f, "{}: {}", body.code, escape(&body.message))?;
                if let Some(versions) = &body.supported_versions {
                    write!(f, " supported_versions={versions:?}")?;
                }
                if let Some(first) = body.first_available_seq {
                    write!(f, " first_available_seq={first}")?;
                }
                if let Some(latest) = body.latest_seq {
                    write!(f, " latest_seq={latest}")?;
                }
                Ok(())
            }
            Self::Closed { reason, last_seq } => {
                if let Some(reason) = reason {
                    write!(f, "{reason}: ")?;
                }
                write!(
                    f,
                    "the daemon closed the event stream after event {last_seq}; \
                     follow again with --after {last_seq}"
                )
            }
            Self::Local(message) => f.write_str(&escape(message)),
        }
    }
}

impl From<ClientError> for Failure {
    fn from(error: ClientError) -> Self {
        Self::Daemon(error)
    }
}

/// Runs the client command of `args`.
pub fn run(args: DaemonArgs) -> Result<(), Failure> {
    let endpoint = Endpoint::find(&args.target, &StateDirEnvironment::from_process())?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| ClientError::Local(format!("cannot start the client runtime: {error}")))?;
    let mut out = io::stdout().lock();
    runtime.block_on(execute(&endpoint, args.command, &mut out))?;
    out.flush()?;
    Ok(())
}

async fn execute(
    endpoint: &Endpoint,
    command: DaemonCommand,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let mut client = Client::connect(endpoint).await?;
    client.negotiate().await?;
    match command {
        DaemonCommand::Workspace(WorkspaceCommand::List) => {
            let list: ListWorkspacesResponse = client.get(WORKSPACES_PATH).await?;
            for workspace in &list.workspaces {
                writeln!(out, "{}", workspace_line(workspace))?;
            }
        }
        DaemonCommand::Workspace(WorkspaceCommand::Show { id }) => {
            let shown: ShowWorkspaceResponse = client.get(&local::workspace_path(&id)).await?;
            writeln!(out, "{}", workspace_line(&shown.workspace))?;
            for session in &shown.sessions {
                writeln!(out, "{}", session_line(session))?;
            }
        }
        DaemonCommand::Workspace(WorkspaceCommand::Create { name, key }) => {
            let key = key.resolve(out)?;
            let created: CreateWorkspaceResponse = client
                .post(
                    WORKSPACES_PATH,
                    &key,
                    Some(&CreateWorkspaceRequest { name }),
                )
                .await?;
            writeln!(out, "{}", ok_line(&created.workspace.id, Some(created.seq)))?;
        }
        DaemonCommand::Workspace(WorkspaceCommand::Rename { id, name, key }) => {
            let key = key.resolve(out)?;
            let renamed: RenameWorkspaceResponse = client
                .post(
                    &local::rename_workspace_path(&id),
                    &key,
                    Some(&RenameWorkspaceRequest { name }),
                )
                .await?;
            writeln!(out, "{}", ok_line(&renamed.workspace.id, renamed.seq))?;
        }
        DaemonCommand::Session(SessionCommand::List { workspace_id }) => {
            let list: ListSessionsResponse =
                client.get(&local::sessions_path(&workspace_id)).await?;
            for session in &list.sessions {
                writeln!(out, "{}", session_line(session))?;
            }
        }
        DaemonCommand::Session(SessionCommand::Create { workspace_id, key }) => {
            let key = key.resolve(out)?;
            let created: CreateSessionResponse = client
                .post(
                    &local::sessions_path(&workspace_id),
                    &key,
                    Some(&CreateSessionRequest {}),
                )
                .await?;
            writeln!(out, "{}", ok_line(&created.session.id, Some(created.seq)))?;
        }
        DaemonCommand::Session(SessionCommand::Close { id, key }) => {
            let key = key.resolve(out)?;
            let closed: CloseSessionResponse = client
                .post::<(), _>(&local::close_session_path(&id), &key, None)
                .await?;
            writeln!(out, "{}", ok_line(&closed.session.id, Some(closed.seq)))?;
        }
        DaemonCommand::Attach { session_id } => {
            let attached: AttachResponse = client
                .send(
                    Method::POST,
                    &local::attach_session_path(&session_id),
                    None,
                    None,
                )
                .await?;
            // The snapshot is printed before detaching, and the client
            // detaches even when stdout is gone.
            let written = write_attached(out, &attached);
            let detached: Result<DetachResponse, ClientError> = client
                .send(
                    Method::POST,
                    &local::detach_session_path(&session_id),
                    None,
                    None,
                )
                .await;
            written?;
            writeln!(out, "detached {}", detached?.session.id)?;
        }
        DaemonCommand::Snapshot { workspace_id } => {
            let snapshot: Snapshot = client.get(&local::snapshot_path(&workspace_id)).await?;
            write_snapshot(out, &snapshot)?;
        }
        DaemonCommand::Follow {
            workspace_id,
            after,
        } => follow(endpoint, &workspace_id, after, out).await?,
    }
    Ok(())
}

impl KeyArg {
    /// The key given, or a fresh random one, printed as `idempotency-key
    /// <KEY>` so the change can be retried with it.
    fn resolve(self, out: &mut impl Write) -> Result<IdempotencyKey, Failure> {
        if let Some(key) = self.idempotency_key {
            return Ok(key);
        }
        let key = generate_key()?;
        writeln!(out, "idempotency-key {key}")?;
        out.flush()?;
        Ok(key)
    }
}

/// A fresh random idempotency key of [`GENERATED_KEY_BYTES`] random bytes in
/// hexadecimal.
fn generate_key() -> Result<IdempotencyKey, ClientError> {
    let mut bytes = [0_u8; GENERATED_KEY_BYTES];
    getrandom::fill(&mut bytes).map_err(|error| {
        ClientError::Local(format!("cannot draw a random idempotency key: {error}"))
    })?;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    IdempotencyKey::new(hex)
        .map_err(|error| ClientError::Local(format!("cannot make an idempotency key: {error}")))
}

/// The values of the process environment the state directory is chosen by.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct StateDirEnvironment {
    /// The value of [`STATE_DIR_VAR`].
    state_dir: Option<OsString>,
    /// The value of `HOME`.
    home: Option<OsString>,
    /// The value of `XDG_STATE_HOME`.
    xdg_state_home: Option<OsString>,
    /// Whether the platform default is that of macOS rather than Linux.
    macos: bool,
}

impl StateDirEnvironment {
    fn from_process() -> Self {
        Self {
            state_dir: std::env::var_os(STATE_DIR_VAR),
            home: std::env::var_os("HOME"),
            xdg_state_home: std::env::var_os("XDG_STATE_HOME"),
            macos: cfg!(target_os = "macos"),
        }
    }
}

/// The state directory chosen by `flag`, else by [`STATE_DIR_VAR`], else the
/// platform default, by the same rule as `noetaxisd`: an empty value counts
/// as absent, and so does an `XDG_STATE_HOME` that is not absolute.
fn resolve_state_dir(
    flag: Option<&Path>,
    environment: &StateDirEnvironment,
) -> Result<PathBuf, ClientError> {
    if let Some(flag) = flag {
        if flag.as_os_str().is_empty() {
            return Err(ClientError::Local(
                "the state directory path is empty".to_owned(),
            ));
        }
        return Ok(flag.to_path_buf());
    }
    let non_empty = |value: &Option<OsString>| value.clone().filter(|value| !value.is_empty());
    if let Some(value) = non_empty(&environment.state_dir) {
        return Ok(PathBuf::from(value));
    }
    if !environment.macos
        && let Some(xdg) = non_empty(&environment.xdg_state_home)
        && Path::new(&xdg).is_absolute()
    {
        return Ok(Path::new(&xdg).join(STATE_DIR_NAME));
    }
    let home = non_empty(&environment.home).ok_or_else(|| {
        ClientError::Local(format!(
            "cannot find the default state directory: HOME is not set; \
             choose one with --state-dir or {STATE_DIR_VAR}"
        ))
    })?;
    let base = if environment.macos {
        Path::new(&home).join("Library/Application Support")
    } else {
        Path::new(&home).join(".local/state")
    };
    Ok(base.join(STATE_DIR_NAME))
}

/// The daemon's address and the `Authorization` value of its local token.
struct Endpoint {
    address: SocketAddr,
    authorization: HeaderValue,
}

impl Endpoint {
    /// Reads the address and the token from the flags and the files of the
    /// state directory; the state directory is resolved only when a flag
    /// does not override a file.
    fn find(target: &Target, environment: &StateDirEnvironment) -> Result<Self, ClientError> {
        let state_dir = if target.address.is_some() && target.token_file.is_some() {
            None
        } else {
            Some(resolve_state_dir(target.state_dir.as_deref(), environment)?)
        };
        let in_state_dir = |name: &str| state_dir.as_ref().map(|dir| dir.join(name));
        let address = match (target.address, in_state_dir(ADDRESS_FILE)) {
            (Some(address), _) => address,
            (None, Some(path)) => read_address(&path)?,
            (None, None) => {
                return Err(ClientError::Local("no daemon address".to_owned()));
            }
        };
        let token_file = match (&target.token_file, in_state_dir(TOKEN_FILE)) {
            (Some(path), _) => path.clone(),
            (None, Some(path)) => path,
            (None, None) => {
                return Err(ClientError::Local("no local token file".to_owned()));
            }
        };
        Ok(Self {
            address,
            authorization: read_authorization(&token_file)?,
        })
    }
}

/// The address in the file at `path`, without its line ending.
fn read_address(path: &Path) -> Result<SocketAddr, ClientError> {
    let text = fs::read_to_string(path).map_err(|error| {
        ClientError::Local(format!(
            "cannot read the daemon address file {}: {error}; is noetaxisd running on this \
             state directory?",
            path.display()
        ))
    })?;
    text.trim_end_matches(['\r', '\n']).parse().map_err(|_| {
        ClientError::Local(format!(
            "the daemon address file {} does not hold a HOST:PORT address",
            path.display()
        ))
    })
}

/// The `Authorization` value of the token in the file at `path`, marked
/// sensitive; no error names the token.
fn read_authorization(path: &Path) -> Result<HeaderValue, ClientError> {
    let text = fs::read_to_string(path).map_err(|error| {
        ClientError::Local(format!(
            "cannot read the local token file {}: {error}",
            path.display()
        ))
    })?;
    let token = text.trim_end_matches(['\r', '\n']);
    let invalid = || {
        ClientError::Local(format!(
            "the local token file {} does not hold a token on one line",
            path.display()
        ))
    };
    if token.is_empty() {
        return Err(invalid());
    }
    let mut value = HeaderValue::from_str(&local::bearer(token)).map_err(|_| invalid())?;
    value.set_sensitive(true);
    Ok(value)
}

/// One HTTP/1.1 connection to the daemon.
struct Client {
    sender: SendRequest<Full<Bytes>>,
    host: String,
    authorization: HeaderValue,
}

impl Client {
    async fn connect(endpoint: &Endpoint) -> Result<Self, ClientError> {
        let address = endpoint.address;
        let connected = tokio::time::timeout(REQUEST_TIMEOUT, async {
            let stream = TcpStream::connect(address).await.map_err(|error| {
                ClientError::Local(format!(
                    "cannot connect to the daemon at {address}: {error}"
                ))
            })?;
            // Requests are small and each waits for its answer.
            let _ = stream.set_nodelay(true);
            http1::handshake(TokioIo::new(stream))
                .await
                .map_err(|error| {
                    ClientError::Local(format!("cannot talk to the daemon at {address}: {error}"))
                })
        })
        .await
        .map_err(|_| {
            ClientError::Local(format!(
                "the daemon at {address} did not accept the connection within {} seconds",
                REQUEST_TIMEOUT.as_secs()
            ))
        })??;
        let (sender, connection) = connected;
        tokio::spawn(async move {
            // A failed connection fails the request that is waiting on it.
            let _ = connection.await;
        });
        Ok(Self {
            sender,
            host: address.to_string(),
            authorization: endpoint.authorization.clone(),
        })
    }

    /// Negotiates the protocol version, which must be one this client speaks.
    async fn negotiate(&mut self) -> Result<(), ClientError> {
        let request = NegotiateRequest {
            versions: SUPPORTED_VERSIONS.to_vec(),
        };
        let body = to_json(&request)?;
        let answer: NegotiateResponse = self
            .send(Method::POST, NEGOTIATE_PATH, None, Some(body))
            .await?;
        if SUPPORTED_VERSIONS.contains(&answer.version) {
            Ok(())
        } else {
            Err(ClientError::Local(format!(
                "the daemon chose protocol version {}, which this client does not speak; it \
                 speaks {SUPPORTED_VERSIONS:?}",
                answer.version
            )))
        }
    }

    async fn get<T: DeserializeOwned>(&mut self, path: &str) -> Result<T, ClientError> {
        self.send(Method::GET, path, None, None).await
    }

    async fn post<B: Serialize, T: DeserializeOwned>(
        &mut self,
        path: &str,
        key: &IdempotencyKey,
        body: Option<&B>,
    ) -> Result<T, ClientError> {
        let body = body.map(to_json).transpose()?;
        self.send(Method::POST, path, Some(key), body).await
    }

    /// Sends `method path` and reads the answer as `T`, or the daemon's
    /// structured refusal.
    async fn send<T: DeserializeOwned>(
        &mut self,
        method: Method,
        path: &str,
        key: Option<&IdempotencyKey>,
        body: Option<Vec<u8>>,
    ) -> Result<T, ClientError> {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(HOST, &self.host)
            .header(AUTHORIZATION, self.authorization.clone());
        if let Some(key) = key {
            request = request.header(IDEMPOTENCY_KEY_HEADER, key.as_str());
        }
        if body.is_some() {
            request = request.header(CONTENT_TYPE, "application/json");
        }
        let request = request
            .body(Full::new(Bytes::from(body.unwrap_or_default())))
            .map_err(|error| ClientError::Local(format!("cannot build the request: {error}")))?;
        let sender = &mut self.sender;
        let (status, bytes) = tokio::time::timeout(REQUEST_TIMEOUT, async {
            sender.ready().await?;
            let response = sender.send_request(request).await?;
            let status = response.status();
            let bytes = response.into_body().collect().await?.to_bytes();
            Ok::<_, hyper::Error>((status, bytes))
        })
        .await
        .map_err(|_| {
            ClientError::Local(format!(
                "the daemon did not answer {path} within {} seconds",
                REQUEST_TIMEOUT.as_secs()
            ))
        })?
        .map_err(|error| ClientError::Local(format!("the request {path} failed: {error}")))?;
        if status == StatusCode::OK {
            serde_json::from_slice(&bytes).map_err(|error| {
                ClientError::Local(format!(
                    "the daemon's answer to {path} is not the expected JSON: {error}"
                ))
            })
        } else {
            Err(refusal(status.as_u16(), &bytes))
        }
    }
}

/// The structured error of a refusal with HTTP status `status` and body
/// `bytes`.
fn refusal(status: u16, bytes: &[u8]) -> ClientError {
    match serde_json::from_slice::<ErrorBody>(bytes) {
        Ok(body) => ClientError::Refused(body),
        Err(_) => ClientError::Local(format!(
            "the daemon answered with HTTP status {status} and no protocol error"
        )),
    }
}

fn to_json<T: Serialize>(value: &T) -> Result<Vec<u8>, ClientError> {
    serde_json::to_vec(value)
        .map_err(|error| ClientError::Local(format!("cannot write the request body: {error}")))
}

/// Follows the event stream of `workspace_id` after `after` until the daemon
/// closes it.
async fn follow(
    endpoint: &Endpoint,
    workspace_id: &str,
    after: u64,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let address = endpoint.address;
    let mut request = format!("ws://{address}{}", local::events_path(workspace_id))
        .into_client_request()
        .map_err(|error| {
            ClientError::Local(format!("cannot build the event stream request: {error}"))
        })?;
    request
        .headers_mut()
        .insert(AUTHORIZATION, endpoint.authorization.clone());
    let opened = tokio::time::timeout(REQUEST_TIMEOUT, async {
        let stream = TcpStream::connect(address).await.map_err(|error| {
            ClientError::Local(format!(
                "cannot connect to the daemon at {address}: {error}"
            ))
        })?;
        let _ = stream.set_nodelay(true);
        tokio_tungstenite::client_async(request, stream)
            .await
            .map_err(|error| match error {
                tokio_tungstenite::tungstenite::Error::Http(response) => refusal(
                    response.status().as_u16(),
                    response.body().as_deref().unwrap_or_default(),
                ),
                other => ClientError::Local(format!("cannot open the event stream: {other}")),
            })
    })
    .await
    .map_err(|_| {
        ClientError::Local(format!(
            "the daemon did not open the event stream within {} seconds",
            REQUEST_TIMEOUT.as_secs()
        ))
    })?;
    let (mut socket, _) = opened?;
    let subscribe = ClientMessage::Subscribe(Subscribe {
        versions: SUPPORTED_VERSIONS.to_vec(),
        after,
    });
    let subscribe = serde_json::to_string(&subscribe)
        .map_err(|error| ClientError::Local(format!("cannot write the subscription: {error}")))?;
    socket
        .send(Message::text(subscribe))
        .await
        .map_err(|error| ClientError::Local(format!("cannot subscribe: {error}")))?;

    let mut cursor = Cursor::new(after);
    let mut err = io::stderr();
    while let Some(message) = socket.next().await {
        let message = message.map_err(|error| {
            ClientError::Local(format!(
                "the event stream failed after event {}: {error}; follow again with --after {}",
                cursor.last(),
                cursor.last()
            ))
        })?;
        match message {
            Message::Text(text) => {
                handle_stream_message(text.as_str(), workspace_id, &mut cursor, out, &mut err)?;
                out.flush()?;
            }
            Message::Close(frame) => return Err(closed(frame.as_ref(), cursor.last()).into()),
            Message::Binary(_) => {
                return Err(ClientError::Local(
                    "the daemon sent a binary message on the event stream".to_owned(),
                )
                .into());
            }
            // tungstenite answers pings itself.
            Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
        }
    }
    Err(ClientError::Closed {
        reason: None,
        last_seq: cursor.last(),
    }
    .into())
}

/// The error of a close by the daemon with `frame`, after event `last_seq`.
fn closed(frame: Option<&CloseFrame>, last_seq: u64) -> ClientError {
    ClientError::Closed {
        reason: frame.and_then(|frame| DisconnectReason::from_close_code(frame.code.into())),
        last_seq,
    }
}

/// Handles one text message of the event stream: prints the subscription and
/// each event `cursor` admits on `out`, notes what it skips on `err`, and
/// fails on a refusal.
fn handle_stream_message(
    text: &str,
    workspace_id: &str,
    cursor: &mut Cursor,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<(), Failure> {
    let message: ServerMessage = serde_json::from_str(text).map_err(|error| {
        ClientError::Local(format!(
            "the daemon sent a stream message that is not protocol JSON: {error}"
        ))
    })?;
    match message {
        ServerMessage::Subscribed(subscribed) => writeln!(
            out,
            "following {workspace_id} after={} latest_seq={}",
            subscribed.after, subscribed.latest_seq
        )?,
        ServerMessage::Event(EventFrame { event }) => match cursor.admit(&event) {
            Admission::Apply => writeln!(out, "{}", event_line(&event))?,
            Admission::Duplicate => {}
            Admission::UnknownType => {
                // A note that cannot be written loses nothing the stream needs.
                let _ = writeln!(
                    err,
                    "note: skipped event {} of unknown type {}",
                    event.seq,
                    escape(event.event_type.as_str())
                );
            }
        },
        ServerMessage::ResnapshotRequired(answer) => {
            return Err(ClientError::Refused(answer.to_error_body()).into());
        }
        ServerMessage::Error(body) => return Err(ClientError::Refused(body).into()),
        ServerMessage::Unknown => {
            let _ = writeln!(err, "note: skipped a stream message of an unknown type");
        }
    }
    Ok(())
}

/// What [`Cursor::admit`] decided for an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Admission {
    /// The next event: it is printed.
    Apply,
    /// Its sequence number is not greater than the last one: it is dropped.
    Duplicate,
    /// A new event of a type this client does not know: it is skipped, and
    /// counts as seen.
    UnknownType,
}

/// The sequence number of the last event the client applied or skipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cursor {
    last: u64,
}

impl Cursor {
    /// A cursor after `after`.
    fn new(after: u64) -> Self {
        Self { last: after }
    }

    /// The sequence number of the last event seen.
    fn last(self) -> u64 {
        self.last
    }

    /// Decides what to do with `event`: an event whose sequence number is not
    /// greater than the last one is a duplicate and leaves the cursor as it
    /// is; any other moves the cursor to it.
    fn admit(&mut self, event: &Event) -> Admission {
        if event.seq <= self.last {
            return Admission::Duplicate;
        }
        self.last = event.seq;
        if event.event_type.is_known() {
            Admission::Apply
        } else {
            Admission::UnknownType
        }
    }
}

/// `attached <SESSION_ID>` and the snapshot lines.
fn write_attached(out: &mut impl Write, attached: &AttachResponse) -> io::Result<()> {
    writeln!(out, "attached {}", attached.session.id)?;
    write_snapshot(out, &attached.snapshot)?;
    out.flush()
}

/// `snapshot <WORKSPACE_ID> seq=<N>`, the workspace line and the session and
/// block lines.
fn write_snapshot(out: &mut impl Write, snapshot: &Snapshot) -> io::Result<()> {
    writeln!(
        out,
        "snapshot {} seq={}",
        snapshot.workspace.id, snapshot.seq
    )?;
    writeln!(out, "{}", workspace_line(&snapshot.workspace))?;
    for session in &snapshot.sessions {
        writeln!(out, "{}", session_line(session))?;
    }
    for block in &snapshot.blocks {
        writeln!(
            out,
            "block {} {} {} version={}",
            block.id,
            escape(&block.block_type),
            escape(&block.lifecycle),
            block.version
        )?;
    }
    Ok(())
}

/// `ok <ID> seq=<N>`, or `ok <ID> unchanged` when the change recorded no
/// event.
fn ok_line(id: &str, seq: Option<u64>) -> String {
    match seq {
        Some(seq) => format!("ok {id} seq={seq}"),
        None => format!("ok {id} unchanged"),
    }
}

/// `workspace <ID> seq=<LAST_SEQ> name=<NAME>`.
fn workspace_line(workspace: &Workspace) -> String {
    format!(
        "workspace {} seq={} name={}",
        workspace.id,
        workspace.last_seq,
        escape(&workspace.name)
    )
}

/// `session <ID> <open|closed>`.
fn session_line(session: &Session) -> String {
    let state = match session.state {
        SessionState::Open => "open",
        SessionState::Closed => "closed",
    };
    format!("session {} {state}", session.id)
}

/// `event <SEQ> <TYPE> <SUBJECT_ID>`.
fn event_line(event: &Event) -> String {
    format!(
        "event {} {} {}",
        event.seq,
        escape(event.event_type.as_str()),
        event.subject_id
    )
}

/// `text` with every backslash doubled and every control character escaped,
/// so it fits on one line, as `noetaxisd` prints names.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if character == '\\' {
            escaped.push_str("\\\\");
        } else if character.is_control() {
            escaped.extend(character.escape_default());
        } else {
            escaped.push(character);
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use noetaxis_protocol::{ErrorCode, EventType};
    use serde_json::json;

    use super::*;

    fn event(seq: u64, event_type: &str) -> Event {
        Event {
            seq,
            id: format!("evt_{seq}"),
            event_type: EventType::parse(event_type),
            subject_id: "ses_a".to_owned(),
            payload: json!({}),
            recorded_at: 1,
        }
    }

    #[test]
    fn the_cursor_drops_every_event_whose_sequence_number_is_not_greater() {
        let mut cursor = Cursor::new(3);
        assert_eq!(
            cursor.admit(&event(2, "session.created")),
            Admission::Duplicate
        );
        assert_eq!(
            cursor.admit(&event(3, "session.created")),
            Admission::Duplicate
        );
        assert_eq!(cursor.last(), 3);
        assert_eq!(cursor.admit(&event(4, "session.created")), Admission::Apply);
        assert_eq!(
            cursor.admit(&event(4, "session.closed")),
            Admission::Duplicate
        );
        assert_eq!(cursor.admit(&event(6, "session.closed")), Admission::Apply);
        assert_eq!(
            cursor.admit(&event(5, "session.created")),
            Admission::Duplicate
        );
        assert_eq!(cursor.last(), 6);

        let replayed = [1, 2, 3, 2, 3, 4, 4, 5, 1, 6, 6];
        let mut cursor = Cursor::new(0);
        let applied: Vec<u64> = replayed
            .into_iter()
            .filter(|seq| cursor.admit(&event(*seq, "workspace.renamed")) == Admission::Apply)
            .collect();
        assert_eq!(applied, [1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn an_unknown_event_type_is_skipped_and_still_moves_the_cursor() {
        let mut cursor = Cursor::new(0);
        assert_eq!(
            cursor.admit(&event(1, "workspace.created")),
            Admission::Apply
        );
        assert_eq!(
            cursor.admit(&event(2, "block.archived")),
            Admission::UnknownType
        );
        assert_eq!(cursor.last(), 2);
        assert_eq!(
            cursor.admit(&event(2, "block.archived")),
            Admission::Duplicate
        );
        assert_eq!(cursor.admit(&event(3, "session.created")), Admission::Apply);
    }

    /// Handles `frames` in order and returns stdout, stderr and the first
    /// failure, if any.
    fn stream(frames: &[serde_json::Value], after: u64) -> (String, String, Option<String>) {
        let mut cursor = Cursor::new(after);
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut failure = None;
        for frame in frames {
            if let Err(error) =
                handle_stream_message(&frame.to_string(), "ws_a", &mut cursor, &mut out, &mut err)
            {
                failure = Some(error.to_string());
                break;
            }
        }
        (
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
            failure,
        )
    }

    fn frame(seq: u64, event_type: &str) -> serde_json::Value {
        json!({"type": "event", "event": event(seq, event_type)})
    }

    #[test]
    fn the_stream_skips_unknown_events_and_messages_with_a_note_and_drops_duplicates() {
        let (out, err, failure) = stream(
            &[
                json!({"type": "subscribed", "version": 1, "after": 1, "latest_seq": 4}),
                frame(1, "workspace.created"),
                frame(2, "session.created"),
                json!({"type": "heartbeat", "at": 5}),
                frame(3, "block.archived"),
                frame(2, "session.created"),
                frame(4, "session.closed"),
                frame(3, "block.archived"),
                frame(4, "session.closed"),
                frame(5, "workspace.renamed"),
            ],
            1,
        );
        assert_eq!(failure, None);
        assert_eq!(
            out,
            "following ws_a after=1 latest_seq=4\n\
             event 2 session.created ses_a\n\
             event 4 session.closed ses_a\n\
             event 5 workspace.renamed ses_a\n"
        );
        assert_eq!(
            err,
            "note: skipped a stream message of an unknown type\n\
             note: skipped event 3 of unknown type block.archived\n"
        );
    }

    #[test]
    fn a_resnapshot_answer_or_an_error_ends_the_stream_with_its_code() {
        let (out, _, failure) = stream(
            &[
                json!({"type": "resnapshot_required", "first_available_seq": 41, "latest_seq": 90}),
                frame(41, "session.created"),
            ],
            3,
        );
        assert_eq!(out, "");
        assert_eq!(
            failure.as_deref(),
            Some(
                "resnapshot_required: the cursor is outside the retained events 41..=90; take a \
                 new snapshot first_available_seq=41 latest_seq=90"
            )
        );
        let (_, _, failure) = stream(
            &[
                json!({"type": "error", "code": "unknown_workspace", "message": "no workspace\nws_a"}),
            ],
            0,
        );
        assert_eq!(
            failure.as_deref(),
            Some("unknown_workspace: no workspace\\nws_a")
        );
    }

    #[test]
    fn errors_print_on_one_line_with_their_code_and_details() {
        let refused = ClientError::Refused(
            ErrorBody::new(ErrorCode::UnsupportedVersion, "none").with_supported_versions(vec![1]),
        );
        assert_eq!(
            refused.to_string(),
            "unsupported_version: none supported_versions=[1]"
        );
        let closed = closed(
            Some(&CloseFrame {
                code: DisconnectReason::SlowConsumer.close_code().into(),
                reason: "slow_consumer".into(),
            }),
            7,
        );
        assert_eq!(
            closed.to_string(),
            "slow_consumer: the daemon closed the event stream after event 7; follow again \
             with --after 7"
        );
    }

    #[test]
    fn the_state_directory_follows_the_daemon_rule() {
        let environment = StateDirEnvironment {
            state_dir: Some("/from/var".into()),
            home: Some("/home/u".into()),
            xdg_state_home: Some("/xdg".into()),
            macos: false,
        };
        let resolve = |flag: Option<&str>, environment: &StateDirEnvironment| {
            resolve_state_dir(flag.map(Path::new), environment).map_err(|error| error.to_string())
        };
        assert_eq!(
            resolve(Some("/flag"), &environment),
            Ok(PathBuf::from("/flag"))
        );
        assert!(resolve(Some(""), &environment).is_err());
        assert_eq!(resolve(None, &environment), Ok(PathBuf::from("/from/var")));
        let linux = StateDirEnvironment {
            state_dir: Some("".into()),
            ..environment.clone()
        };
        assert_eq!(resolve(None, &linux), Ok(PathBuf::from("/xdg/noetaxis")));
        let relative_xdg = StateDirEnvironment {
            xdg_state_home: Some("xdg".into()),
            ..linux.clone()
        };
        assert_eq!(
            resolve(None, &relative_xdg),
            Ok(PathBuf::from("/home/u/.local/state/noetaxis"))
        );
        let macos = StateDirEnvironment {
            macos: true,
            ..linux.clone()
        };
        assert_eq!(
            resolve(None, &macos),
            Ok(PathBuf::from(
                "/home/u/Library/Application Support/noetaxis"
            ))
        );
        let homeless = StateDirEnvironment {
            home: None,
            ..macos
        };
        assert!(resolve(None, &homeless).is_err());
    }

    #[test]
    fn generated_keys_are_valid_and_distinct() {
        let first = generate_key().unwrap();
        let second = generate_key().unwrap();
        assert_eq!(first.as_str().len(), GENERATED_KEY_BYTES * 2);
        assert_ne!(first, second);
    }
}
