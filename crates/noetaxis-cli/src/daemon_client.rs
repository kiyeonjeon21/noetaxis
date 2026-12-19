//! `noetaxis daemon`: the minimal client of a running `noetaxisd`, over
//! session protocol version 1, on its local transport or, as an enrolled
//! device, on its remote transport.
//!
//! It depends on the `noetaxis-protocol` crate and on a client transport, a
//! current-thread tokio runtime with one hyper HTTP/1.1 connection and a
//! tokio-tungstenite WebSocket for the event stream, over TCP or over a
//! rustls TLS connection ([`crate::daemon_remote`]), and never on the daemon
//! crate.
//!
//! The local daemon is found as `docs/protocol/v1.md` ("Local transport")
//! says: the address and the local token come from the files
//! `listen-address` and `local-token` of the state directory, chosen by
//! `--state-dir`, else `NOETAXIS_STATE_DIR`, else the platform default, and
//! `--address` and `--token-file` override either file.
//! The token is read only from a file, is sent only in the `Authorization`
//! header and is never printed.
//!
//! A remote daemon is reached as the enrolled device of a credential file,
//! chosen by `--device`, else by `NOETAXIS_DEVICE` when neither
//! `--state-dir` nor `--token-file` is given: every command then speaks TLS
//! and WSS to the address of the file, or `--address`, trusts only the
//! certificate with the file's pinned fingerprint, and sends
//! `Authorization: Device <DEVICE_ID>.<SECRET>`.
//! `enroll` writes that file from the one-line payload of `noetaxisd device
//! token`, after enrolling over TLS with the payload's fingerprint pinned,
//! and prints `ok <DEVICE_ID>`; the secret is never printed.
//!
//! Every invocation negotiates the version first and uses one connection for
//! its requests.
//! A mutating request carries the `--idempotency-key` given, or a fresh random
//! one, which is printed as `idempotency-key <KEY>` before the request is sent,
//! so a retry with that key returns the first result.
//! Lines on stdout are those of the daemon's administrative commands where
//! they print the same records: `ok <ID> seq=<N>`, `workspace <ID>
//! seq=<LAST_SEQ> name=<NAME>`, `session <ID> <open|closed>` and `event <SEQ>
//! <TYPE> <SUBJECT_ID>`; a registered source is `source <ID> <KIND>
//! name=<NAME> location=<LOCATION>`, with the password-free location the
//! daemon keeps.
//! A query is `query <ID> <STATE> block=<BLOCK_ID> source=<SOURCE_ID>` with
//! its engine, artifact, table block and error code when it has them, and an
//! artifact in a snapshot is `artifact <ID> query=<QUERY_ID> rows=<N>
//! bytes=<N> truncated=<BOOL>`; `artifact show` prints one line per metadata
//! field, its provenance as `provenance session=<SESSION_ID>
//! query=<QUERY_ID> origin_block=<BLOCK_ID|none>` and `agent <ATTRIBUTION>`
//! or `agent none`, and one `column <NAME> <TYPE>` line per schema column.
//! An event whose payload carries the attribution of an agent request, and
//! the `agent` line of an artifact, print it as `agent=<PRINCIPAL>
//! session=<SESSION_ID>`, the principal being `local_owner` or
//! `device:<DEVICE_ID>`, followed by ` client=<NAME>/<VERSION>` when the
//! request reported a client label, last as it may hold spaces; the line of
//! any other event is unchanged.
//! An approval is `approval <ID> state=<STATE> action=semantic_correction
//! source=<SOURCE_ID> key=<RELATIONSHIP_KEY> verdict=<VERDICT>
//! requester=<PRINCIPAL> requested=<MS> expires=<MS> decided=<MS|->
//! decided_by=<local_owner|device:<DEVICE_ID>|timeout|->`, then `
//! reason=<REASON>` when the agent gave one, last as it may hold spaces.
//! An approval of a Claude Code tool permission has `action=claude_code_tool
//! block=<BLOCK_ID> tool=<TOOL> input_truncated=<true|false>` in place of the
//! correction's fields and ends with ` input=<INPUT>`, the tool's input as
//! the daemon kept it.
//! `approval approve` and `approval deny` send the decision without an
//! idempotency key, as the protocol defines it: a decision is idempotent by
//! its own rule, so a repeat of the same one prints `ok <ID> unchanged` and
//! another one is refused with `approval_settled`; the daemon records the
//! principal it authenticated as the decider.
//! `approval watch` is `follow` printing only the approval events, each with
//! the approval line of its payload.
//! The `terminal` commands of terminal blocks live in
//! [`crate::daemon_terminal`]: a terminal is `terminal <ID> state=<STATE>
//! ...`, its screen a `screen <ID> ...` header and its rows, and a
//! `terminal.exited` or `terminal.interrupted` event line ends with `
//! state=<STATE> exit=<code:N|signal:N|unknown|-> reason=<REASON|->
//! output_offset=<N>` and a `terminal.resized` one with `
//! size=<ROWS>x<COLS>`.
//! The `agent` commands of Agent blocks live in [`crate::daemon_agent`]:
//! `create`, `send` and `resume` print `ok <ID> seq=<N> state=<STATE>`, an
//! Agent block is `agent <ID> state=<STATE> ...`, a transcript item `item
//! <INDEX> <KIND> ...`, and an Agent block event line ends with the fields
//! of [`daemon_agent::event_fields`], such as ` item=<INDEX> kind=<KIND>`
//! for `agent.item_appended`.
//! `artifact page` reads the page as raw bytes, decodes the Arrow IPC stream
//! and prints its rows as `noetaxis query` does (crate::query).
//! No line ever holds a password: a PostgreSQL URL is sent as given, and the
//! daemon answers with its location without one.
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
use std::sync::Arc;
use std::time::Duration;

use arrow_ipc::reader::StreamReader;
use clap::{Args, Subcommand};
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::client::conn::http1::{self, SendRequest};
use hyper::header::{AUTHORIZATION, CONTENT_TYPE, HOST, HeaderValue};
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::TokioIo;
use noetaxis_protocol::local::{
    self, ADDRESS_FILE, ARROW_STREAM_CONTENT_TYPE, DEFAULT_PAGE_LIMIT, IDEMPOTENCY_KEY_HEADER,
    NEGOTIATE_PATH, TOKEN_FILE, WORKSPACES_PATH,
};
use noetaxis_protocol::{
    AgentPermissionRequest, AgentPermissionResponse, AgentTranscriptResponse,
    CreateAgentBlockRequest, CreateAgentBlockResponse, ResumeAgentBlockRequest,
    ResumeAgentBlockResponse, SendAgentMessageRequest, SendAgentMessageResponse,
    ShowAgentBlockResponse,
};
use noetaxis_protocol::{
    AgentQueryRequest, AgentQueryResponse, Artifact, Attribution, CancelQueryResponse,
    CreateSqlBlockRequest, CreateSqlBlockResponse, DeleteArtifactResponse, ExecuteBlockResponse,
    Principal, Query, ShowArtifactResponse, ShowQueryResponse,
};
use noetaxis_protocol::{
    Approval, ApprovalAction, ApprovalDecider, ApprovalDecision, DecideApprovalRequest,
    DecideApprovalResponse, EventType, ListApprovalsResponse, ProposeCorrectionRequest,
    ProposeCorrectionResponse, ShowApprovalResponse,
};
use noetaxis_protocol::{
    AttachResponse, ClientMessage, CloseSessionResponse, CreateSessionRequest,
    CreateSessionResponse, CreateWorkspaceRequest, CreateWorkspaceResponse, DetachResponse,
    DisconnectReason, ErrorBody, Event, EventFrame, IdempotencyKey, InvalidIdempotencyKey,
    ListSessionsResponse, ListWorkspacesResponse, NegotiateRequest, NegotiateResponse,
    RenameWorkspaceRequest, RenameWorkspaceResponse, SUPPORTED_VERSIONS, ServerMessage, Session,
    SessionState, ShowWorkspaceResponse, Snapshot, Subscribe, Workspace,
};
use noetaxis_protocol::{
    CreateTerminalRequest, CreateTerminalResponse, ResizeTerminalRequest, ResizeTerminalResponse,
    ShowTerminalResponse, SignalTerminalRequest, SignalTerminalResponse, TerminalInputRequest,
    TerminalInputResponse, TerminalSignal, TerminalSize, TerminalSnapshotResponse,
};
use noetaxis_protocol::{
    CredentialRef, DiscoverSourceRequest, DiscoverSourceResponse, GraphRelationship,
    ListSourcesResponse, RegisterSourceRequest, RegisterSourceResponse, RemoveSourceResponse,
    ResolveTermsRequest, ResolveTermsResponse, SemanticModelResponse, ShowSourceResponse, Source,
    SourceCredential, SourceGraph, SourceSchemaResponse, ValidateStatementRequest,
    ValidateStatementResponse, VerifiedKnowledgeResponse,
};
use noetaxis_protocol::{EnrollRequest, EnrollResponse, EnrollmentPayload, remote::ENROLL_PATH};
use rustls::ClientConfig;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;

use crate::daemon_agent::{self, AgentCommand};
use crate::daemon_remote::{
    DEVICE_VAR, DaemonStream, DeviceFile, PendingDeviceFile, parse_address, tls_config,
};
use crate::daemon_terminal::{self, TerminalCommand};
use crate::{Failure, query, source};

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

/// The source kinds of protocol version 1.
const SOURCE_KINDS: [&str; 6] = ["sqlite", "duckdb", "csv", "parquet", "json", "postgres"];

/// The engines an SQL block can be routed to in protocol version 1.
const ENGINES: [&str; 3] = ["sqlite", "duckdb", "postgres"];

/// The client's options and its command.
#[derive(Debug, Args)]
pub struct DaemonArgs {
    #[command(flatten)]
    target: Target,

    #[command(subcommand)]
    command: ClientCommand,
}

/// Where the daemon is and how to authenticate to it; `noetaxis mcp` takes
/// the same flags.
#[derive(Debug, Args)]
pub(crate) struct Target {
    /// The daemon's state directory, which holds its address and local token
    /// files, listen-address and local-token.
    ///
    /// Without this flag, the NOETAXIS_STATE_DIR environment variable selects
    /// it; without either, the default is that of noetaxisd:
    /// $HOME/Library/Application Support/noetaxis on macOS, and
    /// $XDG_STATE_HOME/noetaxis, else $HOME/.local/state/noetaxis, on Linux.
    #[arg(long, global = true, value_name = "DIR")]
    state_dir: Option<PathBuf>,

    /// The daemon's address, instead of the one in the listen-address file;
    /// with --device, instead of the one in the credential file, and for
    /// enroll, instead of the one in the enrollment payload.
    #[arg(long, global = true, value_name = "HOST:PORT", value_parser = parse_address)]
    address: Option<String>,

    /// The file that holds the local token, instead of the local-token file of
    /// the state directory. The token itself is never taken as a flag value
    /// and never printed.
    #[arg(long, global = true, value_name = "FILE", conflicts_with = "device")]
    token_file: Option<PathBuf>,

    /// The credential file of this machine as an enrolled device of a
    /// noetaxisd on another machine, which every command then talks to over
    /// TLS on its remote listener; enroll writes it.
    ///
    /// The file holds the device ID, its secret, the remote listener's
    /// address and the fingerprint of the daemon's certificate. The client
    /// trusts only a certificate with that fingerprint and sends the device
    /// credential, never the local token. The file must not be readable or
    /// writable by other users (chmod 600); the secret is never printed.
    /// Without this flag, the NOETAXIS_DEVICE environment variable selects
    /// it, unless --state-dir or --token-file is given.
    #[arg(long, global = true, value_name = "FILE", conflicts_with = "state_dir")]
    device: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum ClientCommand {
    #[command(flatten)]
    Daemon(DaemonCommand),

    /// Enrolls this machine as a device of a noetaxisd on another machine and
    /// writes its credential file, the new file given by --device.
    ///
    /// PAYLOAD is the line `noetaxisd device token` printed on the daemon's
    /// machine, `noetaxis-enroll/1/<TOKEN>/<FINGERPRINT>[/<HOST:PORT>]`. The
    /// client connects over TLS to the payload's address, or --address,
    /// which a payload without an address or with an unspecified one, such
    /// as `0.0.0.0:<PORT>`, needs, and accepts the daemon only if its
    /// certificate has the payload's fingerprint, and sends the token, which
    /// enrolls one device before it expires. It then writes the device ID,
    /// the secret, the address and
    /// the fingerprint to the credential file, created with mode 0600 (an
    /// existing file is refused), and prints `ok <DEVICE_ID>`. The secret is
    /// never printed. Every other command reaches the daemon as this device
    /// with --device <FILE> or NOETAXIS_DEVICE.
    Enroll {
        /// The enrollment payload, one line without spaces.
        payload: String,
        /// The device's display name, which `noetaxisd device list` shows.
        #[arg(long, value_name = "NAME", default_value = "noetaxis")]
        name: String,
    },
}

#[derive(Debug, Subcommand)]
enum DaemonCommand {
    /// Lists, shows, creates and renames workspaces.
    #[command(subcommand)]
    Workspace(WorkspaceCommand),

    /// Lists, creates and closes the sessions of a workspace.
    #[command(subcommand)]
    Session(SessionCommand),

    /// Registers, lists, shows, removes and discovers the data sources of a
    /// workspace.
    ///
    /// A source is a SQLite or DuckDB database file, a CSV, Parquet or JSON
    /// file or directory, or a PostgreSQL URL. The daemon opens it read-only
    /// to check it, keeps its location without any password, and records
    /// what discovery finds in the source's graph.
    #[command(subcommand)]
    Source(SourceCommand),

    /// Creates the SQL blocks of a session.
    ///
    /// An SQL block holds one read-only statement on one registered source,
    /// with an optional row limit and statement timeout; `query run`
    /// executes it.
    #[command(subcommand)]
    Block(BlockCommand),

    /// Runs SQL blocks as queries, shows them and cancels them.
    ///
    /// A query goes from queued to running and ends completed, failed,
    /// cancelled or interrupted; a completed one keeps its result as an
    /// artifact.
    #[command(subcommand)]
    Query(QueryCommand),

    /// Shows, pages through and deletes the artifacts that keep the results
    /// of completed queries.
    #[command(subcommand)]
    Artifact(ArtifactCommand),

    /// Lists, shows, watches and answers the approvals of a workspace.
    ///
    /// An approval is a request, such as an agent's proposed semantic
    /// correction, that waits for a person's decision: it is pending until
    /// the local owner or an enrolled device approves or denies it, or its
    /// timeout denies it, and it is decided exactly once. Only an approving
    /// decision makes the daemon do what it asks.
    ///
    /// Each approval is printed as one line, `approval <ID>
    /// state=<pending|approved|denied> action=semantic_correction
    /// source=<SOURCE_ID> key=<RELATIONSHIP_KEY> verdict=<accepted|rejected>
    /// requester=<local_owner|device:DEVICE_ID> requested=<MS> expires=<MS>
    /// decided=<MS|-> decided_by=<local_owner|device:DEVICE_ID|timeout|->`,
    /// times in Unix milliseconds and `-` for what a pending approval does
    /// not have yet, then ` reason=<REASON>` when the agent gave one, last
    /// as it may hold spaces. A Claude Code tool permission of an Agent
    /// block has `action=claude_code_tool block=<BLOCK_ID> tool=<TOOL>
    /// input_truncated=<true|false>` instead of the correction's fields, and
    /// ends with ` input=<INPUT>`.
    #[command(subcommand)]
    Approval(ApprovalCommand),

    /// Creates terminal blocks, attaches to them, sends them input, resizes
    /// them, signals them, shows them and prints their screens.
    ///
    /// A terminal block is a process noetaxisd runs on a pseudo-terminal of
    /// its own: it keeps running with no client attached, every client sees
    /// the same output, and a client that attaches later gets the exact
    /// current screen. Its ID is the blk_ ID of its block, which `snapshot`
    /// lists as `block <ID> terminal <running|exited|interrupted>
    /// version=<V>`. Nothing restarts a terminal after its process ends or
    /// the daemon stops.
    ///
    /// A terminal is printed as one line, `terminal <ID>
    /// state=<running|exited|interrupted> exit=<code:N|signal:N|unknown|->
    /// reason=<process_exited|daemon_shutdown|daemon_restart|->
    /// size=<ROWS>x<COLS> output_offset=<N> persisted_offset=<N|->
    /// dropped_output_bytes=<N> scrollback_rows=<N> session=<SESSION_ID>
    /// command=<COMMAND>`, the command last as it may hold spaces:
    /// output_offset counts the bytes the process wrote, persisted_offset is
    /// the offset of the screen the daemon last saved in its state
    /// directory, and dropped_output_bytes and scrollback_rows are its drop
    /// record, the output no longer held for replay and the rows of history
    /// kept.
    ///
    /// Show, snapshot and attach only read. Create, input, resize and signal
    /// from an enrolled device need its terminal input grant, which only
    /// `noetaxisd device grant-terminal-input <DEVICE_ID>` on the daemon's
    /// machine gives; without it they are refused with policy_denied.
    #[command(subcommand)]
    Terminal(TerminalCommand),

    /// Creates Agent blocks, sends them messages, resumes them, shows them
    /// and prints or follows their transcripts.
    ///
    /// An Agent block is a Claude Code session noetaxisd runs headless on
    /// its own machine, in a session: each turn starts with a user message,
    /// runs Claude Code to its result, and records its messages, tool calls
    /// and results, permission requests and their outcomes and its result in
    /// the block's transcript, which every client reads. Its ID is the blk_
    /// ID of its block, which `snapshot` lists as `block <ID> agent
    /// <running|idle|failed|interrupted> version=<V>`. A stop of the daemon
    /// leaves a running block interrupted, and only `send` or `resume`
    /// starts it again. A tool Claude Code asks to use waits for an approval
    /// that `approval approve` or `approval deny` decides, unless the
    /// workspace allows it.
    ///
    /// create, send and resume print `ok <ID> seq=<N> state=running`. An
    /// Agent block is printed as one line, `agent <ID>
    /// state=<running|idle|failed|interrupted>
    /// reason=<turn_completed|process_failed|daemon_shutdown|daemon_restart|->
    /// claude_code_session=<ID|-> transcript_len=<N> session=<SESSION_ID>
    /// last_turn=<success|error|->`, then ` duration_ms=<N|->
    /// truncated=<true|false> result=<TEXT>` when a turn ended with a
    /// result, its text last as it may hold spaces. A transcript item is
    /// `item <INDEX> <KIND>` and the fields of its kind, its text last.
    #[command(subcommand)]
    Agent(AgentCommand),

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
    /// workspace line, `session <ID> <open|closed>` for each session, `block
    /// <ID> <TYPE> <LIFECYCLE> version=<V>` for each block, `source <ID>
    /// <KIND> name=<NAME> location=<LOCATION>` for each source, the line of
    /// `query show` for each query and `artifact <ID> query=<QUERY_ID>
    /// rows=<N> bytes=<N> truncated=<true|false>` for each artifact not
    /// deleted, as they stand at event N. A terminal is a block of the type
    /// terminal, whose lifecycle is its state. Following the workspace with
    /// `--after N` continues from it with no gap.
    Snapshot {
        /// The workspace ID.
        workspace_id: String,
    },

    /// Follows the event stream of a workspace until the daemon closes it.
    ///
    /// It prints `following <WORKSPACE_ID> after=<SEQ> latest_seq=<N>` once
    /// subscribed, then `event <SEQ> <TYPE> <SUBJECT_ID>` for each event after
    /// the cursor: the retained ones up to N, then each new one as it
    /// commits. An event of an agent query also names the attribution the
    /// daemon recorded, ` agent=<local_owner|device:DEVICE_ID>
    /// session=<SESSION_ID>`, then ` client=<NAME>/<VERSION>` when the agent
    /// reported a client label. The end of a terminal, terminal.exited or
    /// terminal.interrupted, also names ` state=<exited|interrupted>
    /// exit=<code:N|signal:N|unknown|-> reason=<REASON|->
    /// output_offset=<N>`, and a terminal.resized event `
    /// size=<ROWS>x<COLS>`; a terminal's output is never an event. An Agent
    /// block event names ` from=<STATE> state=<STATE>` for
    /// agent.turn_started, ` item=<INDEX> kind=<KIND>` for
    /// agent.item_appended, ` claude_code_session=<ID>` for
    /// agent.session_recorded, ` from=<STATE> state=<STATE> reason=<REASON>
    /// last_turn=<OUTCOME|->` for agent.turn_ended and ` from=<STATE>
    /// state=<STATE> reason=<REASON>` for agent.interrupted.
    /// Each sequence number is printed at most once: an event whose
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

#[derive(Debug, Subcommand)]
enum SourceCommand {
    /// Registers a source in a workspace and prints `ok <ID> seq=<N>`, then
    /// its source line with the location the daemon keeps.
    ///
    /// Without --kind, the kind is detected: a postgres:// or postgresql://
    /// URL is postgres; a file starting with the SQLite header is sqlite and
    /// one with DuckDB's magic bytes is duckdb, whatever its extension;
    /// otherwise the extension .csv, .parquet or .json names the kind, and an
    /// empty file is sqlite. A missing file keeps the kind of its extension,
    /// and a directory needs --kind.
    ///
    /// A local path is made absolute against the current directory before it
    /// is sent. A PostgreSQL URL is sent as given: the daemon moves a password
    /// in it to its secret backend and keeps the URL without it.
    /// --password-env and --password-file instead name where the daemon reads
    /// the password each time it connects.
    Register {
        /// The workspace ID.
        workspace_id: String,
        /// Its name, unique among the workspace's sources.
        name: String,
        /// Where it is: a file or directory path, or a PostgreSQL URL.
        location: String,
        /// Its kind, instead of the detected one; a directory of data files
        /// needs it.
        #[arg(long, value_name = "KIND", value_parser = SOURCE_KINDS)]
        kind: Option<String>,
        /// The environment variable of the daemon that holds the PostgreSQL
        /// password, read each time the daemon connects; the client never
        /// reads it.
        #[arg(long, value_name = "VAR", conflicts_with = "password_file")]
        password_env: Option<String>,
        /// The file that holds the PostgreSQL password, readable only by its
        /// owner, read by the daemon each time it connects; a relative path
        /// is made absolute against the current directory.
        #[arg(long, value_name = "PATH")]
        password_file: Option<PathBuf>,
        #[command(flatten)]
        key: KeyArg,
    },
    /// Prints `source <ID> <KIND> name=<NAME> location=<LOCATION>` for every
    /// source of a workspace, in the order they were registered.
    List {
        /// The workspace ID.
        workspace_id: String,
    },
    /// Prints a source and the tables and relationships of its latest
    /// recorded discovery.
    ///
    /// The first line is the source line, then `credential <env|file|stored>
    /// <NAME|PATH|BACKEND>` when it has a password reference. Once it has
    /// been discovered, `graph revision=<R> tables=<T> relationships=<K>`
    /// follows, then `table <SCHEMA>.<NAME>` for each table and `relationship
    /// <FROM>-><TO> <KIND> <STATUS> [confidence=<C>]` for each relationship,
    /// such as `relationship payments.user_id->users.id inferred inferred
    /// confidence=92`.
    Show {
        /// The source ID.
        source_id: String,
    },
    /// Removes a source, with its graph and any password the daemon stored
    /// for it, and prints `ok <ID> seq=<N>`.
    Remove {
        /// The source ID.
        source_id: String,
        #[command(flatten)]
        key: KeyArg,
    },
    /// Discovers a source's tables and relationships and records them as the
    /// next revision of its graph.
    ///
    /// It prints `ok <ID> seq=<N> revision=<R> tables=<T> relationships=<K>`;
    /// `show` prints what was recorded.
    Discover {
        /// The source ID.
        source_id: String,
        #[command(flatten)]
        key: KeyArg,
    },
}

#[derive(Debug, Subcommand)]
enum BlockCommand {
    /// Creates an SQL block in an open session and prints `ok <BLOCK_ID>
    /// seq=<N>`.
    ///
    /// The block is created as given; the statement is checked when the
    /// block runs, so a write statement ends its query failed with the error
    /// read_only.
    CreateSql {
        /// The session ID.
        session_id: String,
        /// The registered source of the session's workspace it reads.
        #[arg(long = "source", value_name = "SOURCE_ID")]
        source_id: String,
        /// The statement, one read-only SQL statement.
        #[arg(long, value_name = "TEXT")]
        sql: String,
        /// The engine it has to run on; without it, the daemon routes it to
        /// the source's engine.
        #[arg(long, value_name = "ENGINE", value_parser = ENGINES)]
        route: Option<String>,
        /// The most rows of its result; a query past it ends failed with the
        /// error row_limit. Without it, there is no bound.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
        max_rows: Option<u64>,
        /// How long its statement may run, in milliseconds; a query past it
        /// ends failed with the error statement_timeout. Without it, there is
        /// no bound.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
        statement_timeout_ms: Option<u64>,
        #[command(flatten)]
        key: KeyArg,
    },
}

#[derive(Debug, Subcommand)]
enum QueryCommand {
    /// Executes an SQL block as a new query and prints `ok <QUERY_ID>
    /// seq=<N>`, the sequence number of its query.queued event.
    ///
    /// It returns once the query is queued; `query show` tells how it
    /// ends.
    Run {
        /// The SQL block ID.
        block_id: String,
        #[command(flatten)]
        key: KeyArg,
    },
    /// Prints `query <ID> <STATE> block=<BLOCK_ID> source=<SOURCE_ID>`,
    /// followed by ` engine=<ENGINE>` once it is routed, ` artifact=<ID>
    /// table_block=<ID>` once it completed, and ` error=<CODE>
    /// message=<MESSAGE>` when it failed.
    Show {
        /// The query ID.
        query_id: String,
    },
    /// Cancels a queued or running query and prints `ok <ID> seq=<N>`, or
    /// `ok <ID> unchanged` when it had already ended.
    Cancel {
        /// The query ID.
        query_id: String,
        #[command(flatten)]
        key: KeyArg,
    },
}

#[derive(Debug, Subcommand)]
enum ArtifactCommand {
    /// Prints the metadata of an artifact, one field per line.
    ///
    /// The lines are `artifact <ID>`, `workspace_id <ID>`, `query_id <ID>`,
    /// `block_id <ID>`, `content_type <TYPE>`, `created_at <MS>`, `source
    /// <SOURCE_ID> <KIND> name=<NAME> engine=<ENGINE>`, `row_count <N>`,
    /// `byte_size <N>`, `truncated <true|false>`, `retention <POLICY>`,
    /// `execution started_at=<MS> finished_at=<MS> duration_ms=<N>
    /// max_rows=<N|none> statement_timeout_ms=<N|none> row_cap=<N>
    /// byte_cap=<N>`, `provenance session=<SESSION_ID> query=<QUERY_ID>
    /// origin_block=<BLOCK_ID|none>`, `agent none` or, for the result of an
    /// agent query, `agent agent=<local_owner|device:DEVICE_ID>
    /// session=<SESSION_ID>` with ` client=<NAME>/<VERSION>` when the agent
    /// reported a client label, then `column <NAME> <TYPE>` for each column
    /// of its Arrow schema, in order.
    Show {
        /// The artifact ID.
        artifact_id: String,
    },
    /// Prints one page of an artifact's rows.
    ///
    /// The page is read as an Arrow IPC stream and printed as `noetaxis
    /// query` prints rows: a header line of the column names, then one line
    /// per row, the fields separated by a tab. A page past the last row
    /// prints the header alone.
    Page {
        /// The artifact ID.
        artifact_id: String,
        /// The index of the page's first row, from 0.
        #[arg(long, value_name = "N", default_value_t = 0)]
        offset: u64,
        /// The most rows of the page.
        #[arg(
            long,
            value_name = "N",
            default_value_t = DEFAULT_PAGE_LIMIT,
            value_parser = clap::value_parser!(u64).range(1..)
        )]
        limit: u64,
    },
    /// Deletes an artifact and its file and prints `ok <ID> seq=<N>`; its
    /// metadata and pages then answer unknown_artifact.
    Delete {
        /// The artifact ID.
        artifact_id: String,
        #[command(flatten)]
        key: KeyArg,
    },
}

#[derive(Debug, Subcommand)]
enum ApprovalCommand {
    /// Prints the approval line of every approval of a workspace, in the
    /// order they were requested, settled ones included.
    List {
        /// The workspace ID.
        workspace_id: String,
        /// Lists only the pending approvals, the ones that wait for a
        /// decision.
        #[arg(long)]
        pending: bool,
    },
    /// Prints the approval line of an approval.
    Show {
        /// The approval ID.
        approval_id: String,
    },
    /// Approves a pending approval, so the daemon does what it asks, and
    /// prints `ok <ID> seq=<N>` and its approval line.
    ///
    /// The daemon records this client as the decider: the local owner, or
    /// the device of --device. Approving an approval already approved
    /// changes nothing and prints `ok <ID> unchanged`, so a decision is safe
    /// to send again and takes no idempotency key; one already denied, by a
    /// person or by its timeout, is refused with the error
    /// approval_settled.
    Approve {
        /// The approval ID.
        approval_id: String,
    },
    /// Denies a pending approval, so the daemon does not do what it asks,
    /// and prints `ok <ID> seq=<N>` and its approval line.
    ///
    /// The daemon records this client as the decider: the local owner, or
    /// the device of --device. Denying an approval already denied changes
    /// nothing and prints `ok <ID> unchanged`, so a decision is safe to send
    /// again and takes no idempotency key; one already approved is refused
    /// with the error approval_settled.
    Deny {
        /// The approval ID.
        approval_id: String,
    },
    /// Follows the event stream of a workspace as `follow` does, but prints
    /// only its approval events, until the daemon closes it.
    ///
    /// It prints `following <WORKSPACE_ID> after=<SEQ> latest_seq=<N>` once
    /// subscribed, then for each approval.requested, approval.approved and
    /// approval.denied event after the cursor its line `event <SEQ> <TYPE>
    /// <APPROVAL_ID>` followed by the approval line of the approval as the
    /// event left it; a denial by the timeout has decided_by=timeout. Every
    /// other event is skipped silently. When the daemon closes the stream,
    /// the error line names the last sequence number seen, to watch again
    /// from with --after.
    Watch {
        /// The workspace ID.
        workspace_id: String,
        /// The sequence number of the last event already seen; the stream
        /// starts after it. 0 replays every retained event.
        #[arg(long, value_name = "SEQ", default_value_t = 0)]
        after: u64,
    },
}

/// The idempotency key of a mutating command.
#[derive(Debug, Args)]
pub(crate) struct KeyArg {
    /// The idempotency key of the change, 1 to 128 printable ASCII characters
    /// without spaces. Without it, a fresh random key is printed as
    /// `idempotency-key <KEY>` before the request; sending the same command
    /// again with that key returns the first result instead of changing
    /// anything again.
    #[arg(long, alias = "key", value_name = "KEY", value_parser = parse_key)]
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
            Self::Closed {
                reason: Some(DisconnectReason::DeviceRevoked),
                last_seq,
            } => write!(
                f,
                "{}: the daemon revoked this device and closed the event stream after event \
                 {last_seq}",
                DisconnectReason::DeviceRevoked
            ),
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
    let device = device_file(&args.target, std::env::var_os(DEVICE_VAR));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| ClientError::Local(format!("cannot start the client runtime: {error}")))?;
    let mut out = io::stdout().lock();
    let result = match args.command {
        ClientCommand::Enroll { payload, name } => runtime.block_on(enroll(
            &args.target,
            device.as_deref(),
            &payload,
            name,
            &mut out,
        )),
        ClientCommand::Daemon(command) => Endpoint::find(
            &args.target,
            device.as_deref(),
            &StateDirEnvironment::from_process(),
        )
        .map_err(Failure::from)
        .and_then(|endpoint| runtime.block_on(execute(&endpoint, command, &mut out))),
    };
    // `terminal attach` may leave a read of stdin pending on a blocking
    // thread, which nothing can cancel; the runtime does not wait for it.
    runtime.shutdown_background();
    result?;
    out.flush()?;
    Ok(())
}

/// The device credential file the command uses: `--device`, else
/// `variable`, the value of [`DEVICE_VAR`], when it is not empty and neither
/// `--state-dir` nor `--token-file` selects the local daemon.
pub(crate) fn device_file(target: &Target, variable: Option<OsString>) -> Option<PathBuf> {
    if let Some(path) = &target.device {
        return Some(path.clone());
    }
    if target.state_dir.is_some() || target.token_file.is_some() {
        return None;
    }
    variable
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Enrolls this machine with the enrollment payload `payload` under the
/// display name `name`, writes the credential file `device` and prints `ok
/// <DEVICE_ID>`.
///
/// The file is created before the token is sent, so a path that cannot be
/// written never uses up a token, and it is removed again when the
/// enrollment fails.
async fn enroll(
    target: &Target,
    device: Option<&Path>,
    payload: &str,
    name: String,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let payload =
        EnrollmentPayload::parse(payload).map_err(|error| ClientError::Local(error.to_string()))?;
    let path = device.ok_or_else(|| {
        ClientError::Local(format!(
            "enroll needs the credential file to write: give it with --device <FILE> or \
             {DEVICE_VAR}"
        ))
    })?;
    let address = enroll_address(target.address.as_deref(), payload.address())?;
    let pending = PendingDeviceFile::create(path)?;
    let endpoint = Endpoint {
        address: address.clone(),
        authorization: None,
        tls: Some(tls_config(payload.fingerprint())?),
    };
    let mut client = Client::connect(&endpoint).await?;
    client.negotiate().await?;
    let request = EnrollRequest {
        token: payload.token().to_owned(),
        name,
    };
    let enrolled: EnrollResponse = client
        .send(Method::POST, ENROLL_PATH, None, Some(to_json(&request)?))
        .await?;
    pending.persist(&DeviceFile {
        device_id: enrolled.device_id.clone(),
        secret: enrolled.device_secret,
        address,
        fingerprint: payload.fingerprint().to_owned(),
    })?;
    writeln!(out, "ok {}", enrolled.device_id)?;
    Ok(())
}

/// The address `enroll` connects to: `flag`, the value of `--address`, else
/// the enrollment payload's `payload` address.
///
/// A payload address whose host is unspecified (`0.0.0.0`, `[::]`), which an
/// older daemon bound to every interface may print, names no host of the
/// daemon's machine and would reach this one, so it is refused, as is a
/// payload without an address, with a hint to give `--address`.
fn enroll_address(flag: Option<&str>, payload: Option<&str>) -> Result<String, ClientError> {
    let hint = "give the daemon's remote listener with --address HOST:PORT, a host of the \
                daemon's machine this one reaches";
    match (flag, payload) {
        (Some(address), _) => Ok(address.to_owned()),
        (None, Some(address)) => {
            let unspecified = address
                .parse::<SocketAddr>()
                .is_ok_and(|address| address.ip().to_canonical().is_unspecified());
            if unspecified {
                Err(ClientError::Local(format!(
                    "the enrollment payload names {address}, which means every interface of \
                     the daemon's machine and reaches no daemon from here; {hint}"
                )))
            } else {
                Ok(address.to_owned())
            }
        }
        (None, None) => Err(ClientError::Local(format!(
            "the enrollment payload names no address; {hint}"
        ))),
    }
}

async fn execute(
    endpoint: &Endpoint,
    command: DaemonCommand,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let mut client = Client::open(endpoint).await?;
    match command {
        DaemonCommand::Workspace(WorkspaceCommand::List) => {
            let list: ListWorkspacesResponse = client.get(WORKSPACES_PATH).await?;
            for workspace in &list.workspaces {
                writeln!(out, "{}", workspace_line(workspace))?;
            }
        }
        DaemonCommand::Workspace(WorkspaceCommand::Show { id }) => {
            let shown = client.show_workspace(&id).await?;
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
            let list = client.list_sessions(&workspace_id).await?;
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
        DaemonCommand::Source(command) => source_command(&mut client, command, out).await?,
        DaemonCommand::Block(command) => block_command(&mut client, command, out).await?,
        DaemonCommand::Query(command) => query_command(&mut client, command, out).await?,
        DaemonCommand::Artifact(command) => artifact_command(&mut client, command, out).await?,
        DaemonCommand::Approval(command) => {
            approval_command(endpoint, &mut client, command, out).await?;
        }
        DaemonCommand::Terminal(command) => {
            daemon_terminal::run(endpoint, &mut client, command, out).await?;
        }
        DaemonCommand::Agent(command) => {
            daemon_agent::run(endpoint, &mut client, command, out).await?;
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
            let snapshot = client.snapshot(&workspace_id).await?;
            write_snapshot(out, &snapshot)?;
        }
        DaemonCommand::Follow {
            workspace_id,
            after,
        } => follow(endpoint, &workspace_id, after, Shown::Every, out).await?,
    }
    Ok(())
}

/// Runs the `source` command `command` on `client`.
async fn source_command(
    client: &mut Client,
    command: SourceCommand,
    out: &mut impl Write,
) -> Result<(), Failure> {
    match command {
        SourceCommand::Register {
            workspace_id,
            name,
            location,
            kind,
            password_env,
            password_file,
            key,
        } => {
            let request = registration(name, &location, kind, password_env, password_file)?;
            let key = key.resolve(out)?;
            let registered: RegisterSourceResponse = client
                .post(&local::sources_path(&workspace_id), &key, Some(&request))
                .await?;
            writeln!(
                out,
                "{}",
                ok_line(&registered.source.id, Some(registered.seq))
            )?;
            writeln!(out, "{}", source_line(&registered.source))?;
        }
        SourceCommand::List { workspace_id } => {
            let list = client.list_sources(&workspace_id).await?;
            for source in &list.sources {
                writeln!(out, "{}", source_line(source))?;
            }
        }
        SourceCommand::Show { source_id } => {
            let shown = client.show_source(&source_id).await?;
            writeln!(out, "{}", source_line(&shown.source))?;
            if let Some(credential) = &shown.source.credential {
                writeln!(out, "{}", credential_line(credential))?;
            }
            if let Some(graph) = &shown.graph {
                write_graph(out, graph)?;
            }
        }
        SourceCommand::Remove { source_id, key } => {
            let key = key.resolve(out)?;
            let removed: RemoveSourceResponse = client
                .post::<(), _>(&local::remove_source_path(&source_id), &key, None)
                .await?;
            writeln!(out, "{}", ok_line(&removed.source.id, Some(removed.seq)))?;
        }
        SourceCommand::Discover { source_id, key } => {
            let key = key.resolve(out)?;
            let discovered: DiscoverSourceResponse = client
                .post(
                    &local::discover_source_path(&source_id),
                    &key,
                    Some(&DiscoverSourceRequest {}),
                )
                .await?;
            writeln!(
                out,
                "{} revision={} tables={} relationships={}",
                ok_line(&discovered.source_id, Some(discovered.seq)),
                discovered.revision,
                discovered.tables,
                discovered.relationships
            )?;
        }
    }
    Ok(())
}

/// Runs the `block` command `command` on `client`.
async fn block_command(
    client: &mut Client,
    command: BlockCommand,
    out: &mut impl Write,
) -> Result<(), Failure> {
    match command {
        BlockCommand::CreateSql {
            session_id,
            source_id,
            sql,
            route,
            max_rows,
            statement_timeout_ms,
            key,
        } => {
            let request = CreateSqlBlockRequest {
                statement: sql,
                source_id,
                route,
                max_rows,
                statement_timeout_ms,
            };
            let key = key.resolve(out)?;
            let created: CreateSqlBlockResponse = client
                .post(&local::blocks_path(&session_id), &key, Some(&request))
                .await?;
            writeln!(out, "{}", ok_line(&created.block.id, Some(created.seq)))?;
        }
    }
    Ok(())
}

/// Runs the `query` command `command` on `client`.
async fn query_command(
    client: &mut Client,
    command: QueryCommand,
    out: &mut impl Write,
) -> Result<(), Failure> {
    match command {
        QueryCommand::Run { block_id, key } => {
            let key = key.resolve(out)?;
            let executed: ExecuteBlockResponse = client
                .post::<(), _>(&local::execute_block_path(&block_id), &key, None)
                .await?;
            writeln!(out, "{}", ok_line(&executed.query.id, Some(executed.seq)))?;
        }
        QueryCommand::Show { query_id } => {
            let shown = client.show_query(&query_id).await?;
            writeln!(out, "{}", query_line(&shown.query))?;
        }
        QueryCommand::Cancel { query_id, key } => {
            let key = key.resolve(out)?;
            let cancelled: CancelQueryResponse = client
                .post::<(), _>(&local::cancel_query_path(&query_id), &key, None)
                .await?;
            writeln!(out, "{}", ok_line(&cancelled.query.id, cancelled.seq))?;
        }
    }
    Ok(())
}

/// Runs the `artifact` command `command` on `client`.
async fn artifact_command(
    client: &mut Client,
    command: ArtifactCommand,
    out: &mut impl Write,
) -> Result<(), Failure> {
    match command {
        ArtifactCommand::Show { artifact_id } => {
            let shown = client.show_artifact(&artifact_id).await?;
            write_artifact(out, &shown.artifact)?;
        }
        ArtifactCommand::Page {
            artifact_id,
            offset,
            limit,
        } => {
            let page = client.artifact_page(&artifact_id, offset, limit).await?;
            write_page(out, &artifact_id, page)?;
        }
        ArtifactCommand::Delete { artifact_id, key } => {
            let key = key.resolve(out)?;
            let deleted: DeleteArtifactResponse = client
                .post::<(), _>(&local::delete_artifact_path(&artifact_id), &key, None)
                .await?;
            writeln!(out, "{}", ok_line(&deleted.artifact_id, Some(deleted.seq)))?;
        }
    }
    Ok(())
}

/// Runs the `approval` command `command` on `client`, or, for `watch`, on
/// the event stream of the daemon of `endpoint`.
async fn approval_command(
    endpoint: &Endpoint,
    client: &mut Client,
    command: ApprovalCommand,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let (approval_id, decision) = match command {
        ApprovalCommand::List {
            workspace_id,
            pending,
        } => {
            let list = client.list_approvals(&workspace_id, pending).await?;
            for approval in &list.approvals {
                writeln!(out, "{}", approval_line(approval))?;
            }
            return Ok(());
        }
        ApprovalCommand::Show { approval_id } => {
            let shown = client.show_approval(&approval_id).await?;
            writeln!(out, "{}", approval_line(&shown.approval))?;
            return Ok(());
        }
        ApprovalCommand::Watch {
            workspace_id,
            after,
        } => return follow(endpoint, &workspace_id, after, Shown::Approvals, out).await,
        ApprovalCommand::Approve { approval_id } => (approval_id, ApprovalDecision::Approve),
        ApprovalCommand::Deny { approval_id } => (approval_id, ApprovalDecision::Deny),
    };
    let decided = client.decide_approval(&approval_id, decision).await?;
    writeln!(out, "{}", ok_line(&decided.approval.id, decided.seq))?;
    writeln!(out, "{}", approval_line(&decided.approval))?;
    Ok(())
}

/// Decodes `page`, an Arrow IPC stream of the artifact `artifact_id`, and
/// prints its header line and its rows as `noetaxis query` prints them.
fn write_page(out: &mut impl Write, artifact_id: &str, page: Bytes) -> Result<(), Failure> {
    let unreadable = |error: &dyn fmt::Display| {
        ClientError::Local(format!(
            "the page of artifact {artifact_id} is not a readable Arrow IPC stream: {error}"
        ))
    };
    let reader =
        StreamReader::try_new(io::Cursor::new(page), None).map_err(|error| unreadable(&error))?;
    out.write_all(query::header(&reader.schema()).as_bytes())?;
    for batch in reader {
        let batch = batch.map_err(|error| unreadable(&error))?;
        let rows = query::rows(&batch).map_err(|error| {
            ClientError::Local(format!(
                "cannot print the rows of artifact {artifact_id}: {error}"
            ))
        })?;
        out.write_all(rows.as_bytes())?;
    }
    Ok(())
}

/// The body of registering the source `name` at `location`, of the kind
/// given or detected, with the password reference of the flags given.
fn registration(
    name: String,
    location: &str,
    kind: Option<String>,
    password_env: Option<String>,
    password_file: Option<PathBuf>,
) -> Result<RegisterSourceRequest, ClientError> {
    // A URL is sent as given, whatever the kind, so that no error of the
    // client or the daemon echoes a password a path would carry.
    let url = source::is_postgres_url(location) || kind.as_deref() == Some("postgres");
    let location = if url {
        location.to_owned()
    } else {
        absolute(Path::new(location))?
    };
    let kind = match kind {
        Some(kind) => kind,
        None => source::protocol_kind(&location)
            .map_err(|error| {
                let cause = match error {
                    noetaxis_core::Error::Connection {
                        target, message, ..
                    } => format!("{target}: {message}"),
                    other => other.to_string(),
                };
                ClientError::Local(format!(
                    "cannot detect the kind of source {name}: {cause}; give it with --kind"
                ))
            })?
            .to_owned(),
    };
    let credential = match (password_env, password_file) {
        (Some(name), _) => Some(SourceCredential::Env { name }),
        (None, Some(path)) => Some(SourceCredential::File {
            path: absolute(&path)?,
        }),
        (None, None) => None,
    };
    Ok(RegisterSourceRequest {
        name,
        kind,
        location,
        credential,
    })
}

/// `path` made absolute against the current directory, as text.
pub(crate) fn absolute(path: &Path) -> Result<String, ClientError> {
    let absolute = std::path::absolute(path).map_err(|error| {
        ClientError::Local(format!(
            "cannot make the path {} absolute: {error}",
            path.display()
        ))
    })?;
    absolute.into_os_string().into_string().map_err(|absolute| {
        ClientError::Local(format!(
            "the path {} is not valid UTF-8",
            Path::new(&absolute).display()
        ))
    })
}

impl KeyArg {
    /// The key given, or a fresh random one, printed as `idempotency-key
    /// <KEY>` so the change can be retried with it.
    pub(crate) fn resolve(self, out: &mut impl Write) -> Result<IdempotencyKey, Failure> {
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
pub(crate) fn generate_key() -> Result<IdempotencyKey, ClientError> {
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
pub(crate) struct StateDirEnvironment {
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
    pub(crate) fn from_process() -> Self {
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

/// Where the daemon is, how to talk to it and how to authenticate.
///
/// The local daemon is reached over TCP with its local token; a remote one
/// over TLS, pinned to its certificate's fingerprint, with a device
/// credential.
pub(crate) struct Endpoint {
    /// The daemon's `host:port`.
    address: String,
    /// The `Authorization` value of every request; `None` only while
    /// enrolling, whose token travels in the body.
    authorization: Option<HeaderValue>,
    /// The TLS configuration of a remote daemon; `None` for the local one.
    tls: Option<Arc<ClientConfig>>,
}

impl Endpoint {
    /// The remote daemon of the credential file `device` when there is one,
    /// else the local daemon.
    pub(crate) fn find(
        target: &Target,
        device: Option<&Path>,
        environment: &StateDirEnvironment,
    ) -> Result<Self, ClientError> {
        match device {
            Some(path) => Self::remote(target, path),
            None => Self::local(target, environment),
        }
    }

    /// The remote daemon of the credential file at `path`, at `--address`
    /// when it is given.
    fn remote(target: &Target, path: &Path) -> Result<Self, ClientError> {
        let device = DeviceFile::read(path)?;
        Ok(Self {
            address: target
                .address
                .clone()
                .unwrap_or_else(|| device.address.clone()),
            authorization: Some(device.authorization()?),
            tls: Some(tls_config(&device.fingerprint)?),
        })
    }

    /// Reads the address and the token from the flags and the files of the
    /// state directory; the state directory is resolved only when a flag
    /// does not override a file.
    fn local(target: &Target, environment: &StateDirEnvironment) -> Result<Self, ClientError> {
        let state_dir = if target.address.is_some() && target.token_file.is_some() {
            None
        } else {
            Some(resolve_state_dir(target.state_dir.as_deref(), environment)?)
        };
        let in_state_dir = |name: &str| state_dir.as_ref().map(|dir| dir.join(name));
        let address = match (&target.address, in_state_dir(ADDRESS_FILE)) {
            (Some(address), _) => address.clone(),
            (None, Some(path)) => read_address(&path)?.to_string(),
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
            authorization: Some(read_authorization(&token_file)?),
            tls: None,
        })
    }

    /// Opens a connection to the daemon, with its TLS handshake for a remote
    /// one.
    async fn open(&self) -> Result<DaemonStream, ClientError> {
        DaemonStream::open(&self.address, self.tls.as_ref()).await
    }

    /// Whether the daemon is reached on its remote listener, as an enrolled
    /// device, rather than on this machine.
    pub(crate) fn is_remote(&self) -> bool {
        self.tls.is_some()
    }

    /// Opens the WebSocket at `path`, `what` naming it in errors: WSS for a
    /// remote daemon, over the pinned TLS connection, WS for the local one,
    /// with the `Authorization` of every request.
    pub(crate) async fn open_socket(
        &self,
        path: &str,
        what: &str,
    ) -> Result<WebSocketStream<DaemonStream>, ClientError> {
        let scheme = if self.is_remote() { "wss" } else { "ws" };
        let mut request = format!("{scheme}://{}{path}", self.address)
            .into_client_request()
            .map_err(|error| {
                ClientError::Local(format!("cannot build the {what} request: {error}"))
            })?;
        if let Some(authorization) = &self.authorization {
            request
                .headers_mut()
                .insert(AUTHORIZATION, authorization.clone());
        }
        let opened = tokio::time::timeout(REQUEST_TIMEOUT, async {
            let stream = self.open().await?;
            tokio_tungstenite::client_async(request, stream)
                .await
                .map_err(|error| match error {
                    tokio_tungstenite::tungstenite::Error::Http(response) => refusal(
                        response.status().as_u16(),
                        response.body().as_deref().unwrap_or_default(),
                    ),
                    other => ClientError::Local(format!("cannot open the {what}: {other}")),
                })
        })
        .await
        .map_err(|_| {
            ClientError::Local(format!(
                "the daemon did not open the {what} within {} seconds",
                REQUEST_TIMEOUT.as_secs()
            ))
        })?;
        let (socket, _) = opened?;
        Ok(socket)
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
pub(crate) struct Client {
    sender: SendRequest<Full<Bytes>>,
    host: String,
    authorization: Option<HeaderValue>,
}

impl Client {
    async fn connect(endpoint: &Endpoint) -> Result<Self, ClientError> {
        let address = &endpoint.address;
        let connected = tokio::time::timeout(REQUEST_TIMEOUT, async {
            let stream = endpoint.open().await?;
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
            host: address.clone(),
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

    /// Connects to the daemon of `endpoint` and negotiates the protocol
    /// version.
    pub(crate) async fn open(endpoint: &Endpoint) -> Result<Self, ClientError> {
        let mut client = Self::connect(endpoint).await?;
        client.negotiate().await?;
        Ok(client)
    }

    /// Shows the workspace `workspace_id` with its sessions.
    pub(crate) async fn show_workspace(
        &mut self,
        workspace_id: &str,
    ) -> Result<ShowWorkspaceResponse, ClientError> {
        self.get(&local::workspace_path(workspace_id)).await
    }

    /// Lists the sessions of the workspace `workspace_id`.
    pub(crate) async fn list_sessions(
        &mut self,
        workspace_id: &str,
    ) -> Result<ListSessionsResponse, ClientError> {
        self.get(&local::sessions_path(workspace_id)).await
    }

    /// The snapshot of the workspace `workspace_id`.
    pub(crate) async fn snapshot(&mut self, workspace_id: &str) -> Result<Snapshot, ClientError> {
        self.get(&local::snapshot_path(workspace_id)).await
    }

    /// Lists the sources of the workspace `workspace_id`.
    pub(crate) async fn list_sources(
        &mut self,
        workspace_id: &str,
    ) -> Result<ListSourcesResponse, ClientError> {
        self.get(&local::sources_path(workspace_id)).await
    }

    /// Shows the source `source_id` with its latest recorded discovery.
    pub(crate) async fn show_source(
        &mut self,
        source_id: &str,
    ) -> Result<ShowSourceResponse, ClientError> {
        self.get(&local::source_path(source_id)).await
    }

    /// The schema of the source `source_id`'s latest recorded discovery.
    pub(crate) async fn source_schema(
        &mut self,
        source_id: &str,
    ) -> Result<SourceSchemaResponse, ClientError> {
        self.get(&local::source_schema_path(source_id)).await
    }

    /// The semantic model of the source `source_id`'s latest recorded
    /// discovery.
    pub(crate) async fn semantic_model(
        &mut self,
        source_id: &str,
    ) -> Result<SemanticModelResponse, ClientError> {
        self.get(&local::semantic_model_path(source_id)).await
    }

    /// Resolves a term against the semantic model of the source `source_id`;
    /// a read, so it carries no idempotency key.
    pub(crate) async fn resolve_terms(
        &mut self,
        source_id: &str,
        request: &ResolveTermsRequest,
    ) -> Result<ResolveTermsResponse, ClientError> {
        let body = to_json(request)?;
        self.send(
            Method::POST,
            &local::resolve_terms_path(source_id),
            None,
            Some(body),
        )
        .await
    }

    /// Validates a statement against the source `source_id` without running
    /// it; a read, so it carries no idempotency key.
    pub(crate) async fn validate_statement(
        &mut self,
        source_id: &str,
        request: &ValidateStatementRequest,
    ) -> Result<ValidateStatementResponse, ClientError> {
        let body = to_json(request)?;
        self.send(
            Method::POST,
            &local::validate_statement_path(source_id),
            None,
            Some(body),
        )
        .await
    }

    /// The verified knowledge of the source `source_id`'s graph.
    pub(crate) async fn verified_knowledge(
        &mut self,
        source_id: &str,
    ) -> Result<VerifiedKnowledgeResponse, ClientError> {
        self.get(&local::verified_knowledge_path(source_id)).await
    }

    /// Runs `request` as an agent query in the session `session_id` with the
    /// idempotency key `key`: the daemon creates its SQL block and queues its
    /// query, attributed to the principal it authenticated, under the
    /// workspace's query policy.
    pub(crate) async fn agent_query(
        &mut self,
        session_id: &str,
        key: &IdempotencyKey,
        request: &AgentQueryRequest,
    ) -> Result<AgentQueryResponse, ClientError> {
        self.post(&local::agent_queries_path(session_id), key, Some(request))
            .await
    }

    /// Shows the query `query_id`.
    pub(crate) async fn show_query(
        &mut self,
        query_id: &str,
    ) -> Result<ShowQueryResponse, ClientError> {
        self.get(&local::query_path(query_id)).await
    }

    /// Proposes the semantic correction `request` in the session
    /// `session_id` with the idempotency key `key`: the daemon records a
    /// pending approval of it, attributed to the principal it authenticated,
    /// and writes nothing to the graph until a person approves it.
    pub(crate) async fn propose_correction(
        &mut self,
        session_id: &str,
        key: &IdempotencyKey,
        request: &ProposeCorrectionRequest,
    ) -> Result<ProposeCorrectionResponse, ClientError> {
        self.post(
            &local::correction_proposals_path(session_id),
            key,
            Some(request),
        )
        .await
    }

    /// Lists the approvals of the workspace `workspace_id`, only the pending
    /// ones when `pending_only` is set.
    pub(crate) async fn list_approvals(
        &mut self,
        workspace_id: &str,
        pending_only: bool,
    ) -> Result<ListApprovalsResponse, ClientError> {
        let path = if pending_only {
            local::pending_approvals_uri(workspace_id)
        } else {
            local::approvals_path(workspace_id)
        };
        self.get(&path).await
    }

    /// Shows the approval `approval_id`.
    pub(crate) async fn show_approval(
        &mut self,
        approval_id: &str,
    ) -> Result<ShowApprovalResponse, ClientError> {
        self.get(&local::approval_path(approval_id)).await
    }

    /// Decides the approval `approval_id` with `decision`, recorded as the
    /// decision of the principal the daemon authenticates for this
    /// connection. A decision is idempotent by its own rule, a repeat
    /// answering the approval as it stands, so it carries no idempotency
    /// key.
    pub(crate) async fn decide_approval(
        &mut self,
        approval_id: &str,
        decision: ApprovalDecision,
    ) -> Result<DecideApprovalResponse, ClientError> {
        let body = to_json(&DecideApprovalRequest { decision })?;
        self.send(
            Method::POST,
            &local::decide_approval_path(approval_id),
            None,
            Some(body),
        )
        .await
    }

    /// Shows the metadata of the artifact `artifact_id`.
    pub(crate) async fn show_artifact(
        &mut self,
        artifact_id: &str,
    ) -> Result<ShowArtifactResponse, ClientError> {
        self.get(&local::artifact_path(artifact_id)).await
    }

    /// The raw bytes of the Arrow IPC stream of the page of the artifact
    /// `artifact_id` with at most `limit` rows from `offset`.
    pub(crate) async fn artifact_page(
        &mut self,
        artifact_id: &str,
        offset: u64,
        limit: u64,
    ) -> Result<Bytes, ClientError> {
        self.get_arrow_stream(&local::artifact_page_uri(artifact_id, offset, limit))
            .await
    }

    /// Creates the terminal of `request` in the session `session_id` with the
    /// idempotency key `key`: the daemon starts its process.
    pub(crate) async fn create_terminal(
        &mut self,
        session_id: &str,
        key: &IdempotencyKey,
        request: &CreateTerminalRequest,
    ) -> Result<CreateTerminalResponse, ClientError> {
        self.post(&local::terminals_path(session_id), key, Some(request))
            .await
    }

    /// Shows the terminal `terminal_id` as it stands.
    pub(crate) async fn show_terminal(
        &mut self,
        terminal_id: &str,
    ) -> Result<ShowTerminalResponse, ClientError> {
        self.get(&local::terminal_path(terminal_id)).await
    }

    /// The snapshot of the terminal `terminal_id`'s screen, with at most
    /// `scrollback` rows of history when given.
    pub(crate) async fn terminal_snapshot(
        &mut self,
        terminal_id: &str,
        scrollback: Option<u64>,
    ) -> Result<TerminalSnapshotResponse, ClientError> {
        let path = match scrollback {
            Some(rows) => local::terminal_snapshot_uri(terminal_id, rows),
            None => local::terminal_snapshot_path(terminal_id),
        };
        self.get(&path).await
    }

    /// Writes `bytes` to the terminal `terminal_id` with the idempotency key
    /// `key`.
    pub(crate) async fn terminal_input(
        &mut self,
        terminal_id: &str,
        key: &IdempotencyKey,
        bytes: &[u8],
    ) -> Result<TerminalInputResponse, ClientError> {
        self.post(
            &local::terminal_input_path(terminal_id),
            key,
            Some(&TerminalInputRequest::from_bytes(bytes)),
        )
        .await
    }

    /// Resizes the terminal `terminal_id` to `size`. A resize is idempotent
    /// by its own rule, a repeat changing nothing, so it carries no
    /// idempotency key.
    pub(crate) async fn resize_terminal(
        &mut self,
        terminal_id: &str,
        size: TerminalSize,
    ) -> Result<ResizeTerminalResponse, ClientError> {
        let body = to_json(&ResizeTerminalRequest { size })?;
        self.send(
            Method::POST,
            &local::terminal_resize_path(terminal_id),
            None,
            Some(body),
        )
        .await
    }

    /// Sends `signal` to the process of the terminal `terminal_id` with the
    /// idempotency key `key`.
    pub(crate) async fn signal_terminal(
        &mut self,
        terminal_id: &str,
        key: &IdempotencyKey,
        signal: TerminalSignal,
    ) -> Result<SignalTerminalResponse, ClientError> {
        self.post(
            &local::terminal_signal_path(terminal_id),
            key,
            Some(&SignalTerminalRequest { signal }),
        )
        .await
    }

    /// Shows the Agent block `block_id` as it stands.
    pub(crate) async fn show_agent(
        &mut self,
        block_id: &str,
    ) -> Result<ShowAgentBlockResponse, ClientError> {
        self.get(&local::agent_block_path(block_id)).await
    }

    /// Creates an Agent block in the session `session_id` with the first
    /// message of `request` and the idempotency key `key`: the daemon starts
    /// its first turn.
    pub(crate) async fn create_agent(
        &mut self,
        session_id: &str,
        key: &IdempotencyKey,
        request: &CreateAgentBlockRequest,
    ) -> Result<CreateAgentBlockResponse, ClientError> {
        self.post(&local::agent_blocks_path(session_id), key, Some(request))
            .await
    }

    /// Sends the user message of `request` to the Agent block `block_id`
    /// with the idempotency key `key`: the daemon starts a turn that resumes
    /// its Claude Code session.
    pub(crate) async fn send_agent_message(
        &mut self,
        block_id: &str,
        key: &IdempotencyKey,
        request: &SendAgentMessageRequest,
    ) -> Result<SendAgentMessageResponse, ClientError> {
        self.post(&local::agent_messages_path(block_id), key, Some(request))
            .await
    }

    /// Resumes the interrupted or failed Agent block `block_id` with the
    /// message of `request`, if any, and the idempotency key `key`.
    pub(crate) async fn resume_agent(
        &mut self,
        block_id: &str,
        key: &IdempotencyKey,
        request: &ResumeAgentBlockRequest,
    ) -> Result<ResumeAgentBlockResponse, ClientError> {
        self.post(&local::agent_resume_path(block_id), key, Some(request))
            .await
    }

    /// The page of at most `limit` items of the Agent block `block_id`'s
    /// transcript after the index `after`.
    pub(crate) async fn agent_transcript(
        &mut self,
        block_id: &str,
        after: u64,
        limit: u64,
    ) -> Result<AgentTranscriptResponse, ClientError> {
        self.get(&local::agent_transcript_uri(block_id, after, limit))
            .await
    }

    /// Asks, for Claude Code running in the Agent block `block_id`, whether
    /// it may use the tool of `request`, with the idempotency key `key`: the
    /// daemon answers allow or deny by the workspace's approval policy, or
    /// pending with the approval a person decides.
    pub(crate) async fn request_agent_permission(
        &mut self,
        block_id: &str,
        key: &IdempotencyKey,
        request: &AgentPermissionRequest,
    ) -> Result<AgentPermissionResponse, ClientError> {
        self.post(&local::agent_permissions_path(block_id), key, Some(request))
            .await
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
        let (status, _, bytes) = self.exchange(method, path, key, body).await?;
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

    /// Gets `path`, which answers an Arrow IPC stream, and returns its raw
    /// bytes, or the daemon's structured refusal.
    async fn get_arrow_stream(&mut self, path: &str) -> Result<Bytes, ClientError> {
        let (status, content_type, bytes) = self.exchange(Method::GET, path, None, None).await?;
        if status != StatusCode::OK {
            return Err(refusal(status.as_u16(), &bytes));
        }
        if content_type.as_deref() != Some(ARROW_STREAM_CONTENT_TYPE) {
            return Err(ClientError::Local(format!(
                "the daemon's answer to {path} is not an Arrow IPC stream ({ARROW_STREAM_CONTENT_TYPE})"
            )));
        }
        Ok(bytes)
    }

    /// Sends `method path` and returns the status, the content type and the
    /// body of the answer.
    async fn exchange(
        &mut self,
        method: Method,
        path: &str,
        key: Option<&IdempotencyKey>,
        body: Option<Vec<u8>>,
    ) -> Result<(StatusCode, Option<String>, Bytes), ClientError> {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(HOST, &self.host);
        if let Some(authorization) = &self.authorization {
            request = request.header(AUTHORIZATION, authorization.clone());
        }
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
        tokio::time::timeout(REQUEST_TIMEOUT, async {
            sender.ready().await?;
            let response = sender.send_request(request).await?;
            let status = response.status();
            let content_type = response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            let bytes = response.into_body().collect().await?.to_bytes();
            Ok::<_, hyper::Error>((status, content_type, bytes))
        })
        .await
        .map_err(|_| {
            ClientError::Local(format!(
                "the daemon did not answer {path} within {} seconds",
                REQUEST_TIMEOUT.as_secs()
            ))
        })?
        .map_err(|error| ClientError::Local(format!("the request {path} failed: {error}")))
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

/// Which events of the stream [`follow`] prints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shown {
    /// Every event, as `follow` prints them.
    Every,
    /// The approval events only, each with the approval line of its
    /// approval, as `approval watch` prints them.
    Approvals,
}

/// Follows the event stream of `workspace_id` after `after` until the daemon
/// closes it, printing the events `shown` selects.
async fn follow(
    endpoint: &Endpoint,
    workspace_id: &str,
    after: u64,
    shown: Shown,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let mut socket = endpoint
        .open_socket(&local::events_path(workspace_id), "event stream")
        .await?;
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
                handle_stream_message(
                    text.as_str(),
                    workspace_id,
                    shown,
                    &mut cursor,
                    out,
                    &mut err,
                )?;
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
/// each event `cursor` admits that `shown` selects on `out`, notes what it
/// skips on `err`, and fails on a refusal.
fn handle_stream_message(
    text: &str,
    workspace_id: &str,
    shown: Shown,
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
            Admission::Apply => match shown {
                Shown::Every => writeln!(out, "{}", event_line(&event))?,
                Shown::Approvals => write_approval_event(out, err, &event)?,
            },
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

/// For an approval event, its event line and the approval line of the
/// approval in its payload; nothing for any other event.
/// An approval event whose payload holds no approval this client can read
/// prints its event line alone, with a `note:` line on `err`.
fn write_approval_event(
    out: &mut impl Write,
    err: &mut impl Write,
    event: &Event,
) -> io::Result<()> {
    if !matches!(
        event.event_type,
        EventType::ApprovalRequested | EventType::ApprovalApproved | EventType::ApprovalDenied
    ) {
        return Ok(());
    }
    writeln!(out, "{}", event_line(event))?;
    match event
        .payload
        .get("approval")
        .and_then(|approval| serde_json::from_value::<Approval>(approval.clone()).ok())
    {
        Some(approval) => writeln!(out, "{}", approval_line(&approval)),
        None => {
            // A note that cannot be written loses nothing the stream needs.
            let _ = writeln!(
                err,
                "note: event {} holds no approval this client can read",
                event.seq
            );
            Ok(())
        }
    }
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
    for source in &snapshot.sources {
        writeln!(out, "{}", source_line(source))?;
    }
    for query in &snapshot.queries {
        writeln!(out, "{}", query_line(query))?;
    }
    for artifact in &snapshot.artifacts {
        writeln!(out, "{}", artifact_line(artifact))?;
    }
    Ok(())
}

/// The metadata lines of `artifact`, one per field, its `provenance` and
/// `agent` lines when the daemon sent its provenance, then a `column <NAME>
/// <TYPE>` line for each column of its schema.
fn write_artifact(out: &mut impl Write, artifact: &Artifact) -> io::Result<()> {
    let execution = &artifact.execution;
    let bound = |value: Option<u64>| value.map_or_else(|| "none".to_owned(), |n| n.to_string());
    writeln!(out, "artifact {}", artifact.id)?;
    writeln!(out, "workspace_id {}", artifact.workspace_id)?;
    writeln!(out, "query_id {}", artifact.query_id)?;
    writeln!(out, "block_id {}", artifact.block_id)?;
    writeln!(out, "content_type {}", escape(&artifact.content_type))?;
    writeln!(out, "created_at {}", artifact.created_at)?;
    writeln!(
        out,
        "source {} {} name={} engine={}",
        artifact.source.source_id,
        escape(&artifact.source.kind),
        escape(&artifact.source.name),
        escape(&artifact.source.engine)
    )?;
    writeln!(out, "row_count {}", artifact.row_count)?;
    writeln!(out, "byte_size {}", artifact.byte_size)?;
    writeln!(out, "truncated {}", artifact.truncated)?;
    writeln!(out, "retention {}", escape(&artifact.retention))?;
    writeln!(
        out,
        "execution started_at={} finished_at={} duration_ms={} max_rows={} \
         statement_timeout_ms={} row_cap={} byte_cap={}",
        execution.started_at,
        execution.finished_at,
        execution.duration_ms,
        bound(execution.max_rows),
        bound(execution.statement_timeout_ms),
        execution.row_cap,
        execution.byte_cap
    )?;
    if let Some(provenance) = &artifact.provenance {
        writeln!(
            out,
            "provenance session={} query={} origin_block={}",
            provenance.session_id,
            provenance.query_id,
            provenance.origin_block_id.as_deref().unwrap_or("none")
        )?;
        match &provenance.agent {
            Some(attribution) => writeln!(out, "agent {}", attribution_fields(attribution))?,
            None => writeln!(out, "agent none")?,
        }
    }
    for column in &artifact.schema {
        writeln!(
            out,
            "column {} {}",
            escape(&column.name),
            escape(&column.data_type)
        )?;
    }
    Ok(())
}

/// `graph revision=<R> tables=<T> relationships=<K>`, then a `table` line for
/// each table and a `relationship` line for each relationship.
fn write_graph(out: &mut impl Write, graph: &SourceGraph) -> io::Result<()> {
    writeln!(
        out,
        "graph revision={} tables={} relationships={}",
        graph.revision,
        graph.tables.len(),
        graph.relationships.len()
    )?;
    for table in &graph.tables {
        writeln!(
            out,
            "table {}.{}",
            escape(&table.schema),
            escape(&table.name)
        )?;
    }
    for relationship in &graph.relationships {
        writeln!(out, "{}", relationship_line(relationship))?;
    }
    Ok(())
}

/// `ok <ID> seq=<N>`, or `ok <ID> unchanged` when the change recorded no
/// event.
pub(crate) fn ok_line(id: &str, seq: Option<u64>) -> String {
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

/// `source <ID> <KIND> name=<NAME> location=<LOCATION>`.
fn source_line(source: &Source) -> String {
    format!(
        "source {} {} name={} location={}",
        source.id,
        escape(&source.kind),
        escape(&source.name),
        escape(&source.location)
    )
}

/// `query <ID> <STATE> block=<BLOCK_ID> source=<SOURCE_ID>`, then `
/// engine=<ENGINE>`, ` artifact=<ID>`, ` table_block=<ID>` and ` error=<CODE>
/// message=<MESSAGE>` for those it has; the message comes last, as it may
/// hold spaces.
fn query_line(query: &Query) -> String {
    let mut line = format!(
        "query {} {} block={} source={}",
        query.id,
        escape(query.state.as_str()),
        query.block_id,
        query.source_id
    );
    if let Some(engine) = &query.engine {
        line.push_str(&format!(" engine={}", escape(engine)));
    }
    if let Some(artifact_id) = &query.artifact_id {
        line.push_str(&format!(" artifact={artifact_id}"));
    }
    if let Some(table_block_id) = &query.table_block_id {
        line.push_str(&format!(" table_block={table_block_id}"));
    }
    if let Some(error) = &query.error {
        line.push_str(&format!(
            " error={} message={}",
            error.code,
            escape(&error.message)
        ));
    }
    line
}

/// `artifact <ID> query=<QUERY_ID> rows=<N> bytes=<N> truncated=<true|false>`.
fn artifact_line(artifact: &Artifact) -> String {
    format!(
        "artifact {} query={} rows={} bytes={} truncated={}",
        artifact.id, artifact.query_id, artifact.row_count, artifact.byte_size, artifact.truncated
    )
}

/// `credential <env|file|stored> <NAME|PATH|BACKEND>`, or `credential
/// unknown` for a reference type this client does not know.
fn credential_line(credential: &CredentialRef) -> String {
    match credential {
        CredentialRef::Env { name } => format!("credential env {}", escape(name)),
        CredentialRef::File { path } => format!("credential file {}", escape(path)),
        CredentialRef::Stored { backend } => format!("credential stored {}", escape(backend)),
        CredentialRef::Unknown => "credential unknown".to_owned(),
    }
}

/// `relationship <FROM>-><TO> <KIND> <STATUS>`, then ` confidence=<C>` when
/// it has one.
fn relationship_line(relationship: &GraphRelationship) -> String {
    let mut line = format!(
        "relationship {} {} {}",
        escape(&relationship.key),
        escape(&relationship.kind),
        escape(&relationship.status)
    );
    if let Some(confidence) = relationship.confidence {
        line.push_str(&format!(" confidence={confidence}"));
    }
    line
}

/// `event <SEQ> <TYPE> <SUBJECT_ID>`, then the fields of a terminal event
/// ([`daemon_terminal::event_fields`]) or of an Agent block event
/// ([`daemon_agent::event_fields`]), then ` agent=<PRINCIPAL> ...` when its
/// payload carries the attribution of an agent request ([`attribution_fields`]),
/// or ` agent=unknown` for an attribution this client cannot read.
fn event_line(event: &Event) -> String {
    let mut line = format!(
        "event {} {} {}",
        event.seq,
        escape(event.event_type.as_str()),
        event.subject_id
    );
    if let Some(fields) =
        daemon_terminal::event_fields(event).or_else(|| daemon_agent::event_fields(event))
    {
        line.push(' ');
        line.push_str(&fields);
    }
    if let Some(attribution) = event
        .payload
        .get("attribution")
        .filter(|attribution| !attribution.is_null())
    {
        match serde_json::from_value::<Attribution>(attribution.clone()) {
            Ok(attribution) => {
                line.push(' ');
                line.push_str(&attribution_fields(&attribution));
            }
            Err(_) => line.push_str(" agent=unknown"),
        }
    }
    line
}

/// `agent=<PRINCIPAL> session=<SESSION_ID>`, then ` client=<NAME>/<VERSION>`
/// when the request reported a client label; the label comes last, as it may
/// hold spaces, and it is only what the client said of itself.
/// The principal is `local_owner`, `device:<DEVICE_ID>`, or `unknown` for a
/// principal this client does not know.
fn attribution_fields(attribution: &Attribution) -> String {
    let mut fields = format!(
        "agent={} session={}",
        principal_name(&attribution.principal),
        escape(&attribution.session_id)
    );
    if let Some(client) = &attribution.client {
        fields.push_str(&format!(
            " client={}/{}",
            escape(&client.name),
            escape(&client.version)
        ));
    }
    fields
}

/// `local_owner`, `device:<DEVICE_ID>`, or `unknown` for a principal this
/// client does not know.
pub(crate) fn principal_name(principal: &Principal) -> String {
    match principal {
        Principal::LocalOwner => "local_owner".to_owned(),
        Principal::Device { device_id } => format!("device:{}", escape(device_id)),
        Principal::Unknown => "unknown".to_owned(),
    }
}

/// `approval <ID> state=<STATE> action=semantic_correction source=<SOURCE_ID>
/// key=<RELATIONSHIP_KEY> verdict=<VERDICT> requester=<PRINCIPAL>
/// requested=<MS> expires=<MS> decided=<MS|-> decided_by=<DECIDER|->`, then
/// ` reason=<REASON>` when the correction has one; the reason comes last, as
/// it is free text the agent wrote and may hold spaces.
///
/// A Claude Code tool permission is `action=claude_code_tool
/// block=<BLOCK_ID> tool=<TOOL> input_truncated=<true|false>` in place of the
/// correction's fields, and ends with ` input=<INPUT>`, last for the same
/// reason as a correction's reason.
///
/// An action of a kind this client does not know is `action=unknown`
/// without the fields of a correction, and a decider of such a kind
/// `decided_by=unknown`.
fn approval_line(approval: &Approval) -> String {
    let mut line = format!(
        "approval {} state={}",
        approval.id,
        escape(approval.state.as_str())
    );
    // The free text that ends the line, with its field name.
    let mut last = None;
    match &approval.action {
        ApprovalAction::SemanticCorrection {
            source_id,
            relationship_key,
            verdict,
            reason: given,
        } => {
            line.push_str(&format!(
                " action=semantic_correction source={} key={} verdict={verdict}",
                escape(source_id),
                escape(relationship_key)
            ));
            last = given.as_deref().map(|given| ("reason", given));
        }
        ApprovalAction::ClaudeCodeTool {
            tool,
            input,
            block_id,
        } => {
            line.push_str(&format!(
                " action=claude_code_tool block={} tool={} input_truncated={}",
                escape(block_id),
                escape(tool),
                input.truncated
            ));
            last = Some(("input", input.text.as_str()));
        }
        ApprovalAction::Unknown => line.push_str(" action=unknown"),
    }
    line.push_str(&format!(
        " requester={} requested={} expires={} decided={} decided_by={}",
        principal_name(&approval.requester.principal),
        approval.requested_at,
        approval.expires_at,
        approval
            .decided_at
            .map_or_else(|| "-".to_owned(), |at| at.to_string()),
        decider_name(approval.decided_by.as_ref())
    ));
    if let Some((field, text)) = last {
        line.push_str(&format!(" {field}={}", escape(text)));
    }
    line
}

/// `local_owner`, `device:<DEVICE_ID>` or `timeout` for the decider of an
/// approval, `unknown` for a decider this client does not know, and `-` for
/// none.
pub(crate) fn decider_name(decider: Option<&ApprovalDecider>) -> String {
    match decider {
        None => "-".to_owned(),
        Some(ApprovalDecider::LocalOwner) => "local_owner".to_owned(),
        Some(ApprovalDecider::Device { device_id }) => format!("device:{}", escape(device_id)),
        Some(ApprovalDecider::Timeout) => "timeout".to_owned(),
        Some(ApprovalDecider::Unknown) => "unknown".to_owned(),
    }
}

/// `text` with every backslash doubled and every control character escaped,
/// so it fits on one line, as `noetaxisd` prints names.
pub(crate) fn escape(text: &str) -> String {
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
    use noetaxis_protocol::{ErrorCode, EventType, ExecutionState};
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

    /// Handles `frames` in order as `follow` does and returns stdout, stderr
    /// and the first failure, if any.
    fn stream(frames: &[serde_json::Value], after: u64) -> (String, String, Option<String>) {
        stream_shown(frames, after, Shown::Every)
    }

    /// Handles `frames` in order, printing the events `shown` selects, and
    /// returns stdout, stderr and the first failure, if any.
    fn stream_shown(
        frames: &[serde_json::Value],
        after: u64,
        shown: Shown,
    ) -> (String, String, Option<String>) {
        let mut cursor = Cursor::new(after);
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut failure = None;
        for frame in frames {
            if let Err(error) = handle_stream_message(
                &frame.to_string(),
                "ws_a",
                shown,
                &mut cursor,
                &mut out,
                &mut err,
            ) {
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

    fn approval(state: &str, decided_by: serde_json::Value) -> serde_json::Value {
        let decided_at = if decided_by.is_null() {
            serde_json::Value::Null
        } else {
            json!(20)
        };
        json!({
            "id": "apr_a",
            "workspace_id": "ws_a",
            "session_id": "ses_a",
            "requester": {
                "kind": "agent",
                "principal": {"type": "device", "device_id": "dev_a"},
                "workspace_id": "ws_a",
                "session_id": "ses_a",
                "client": null,
            },
            "block_id": null,
            "action": {
                "kind": "semantic_correction",
                "source_id": "src_a",
                "relationship_key": "payments.user_id->users.id",
                "verdict": "rejected",
                "reason": null,
            },
            "state": state,
            "decided_by": decided_by,
            "requested_at": 10,
            "expires_at": 300_010,
            "decided_at": decided_at,
        })
    }

    fn parsed_approval(value: serde_json::Value) -> Approval {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn an_approval_prints_as_one_line_with_its_decider_and_its_reason_last_escaped() {
        assert_eq!(
            approval_line(&parsed_approval(approval(
                "pending",
                serde_json::Value::Null
            ))),
            "approval apr_a state=pending action=semantic_correction source=src_a \
             key=payments.user_id->users.id verdict=rejected requester=device:dev_a \
             requested=10 expires=300010 decided=- decided_by=-"
        );
        let mut by_owner = approval("approved", json!({"kind": "local_owner"}));
        by_owner["action"]["verdict"] = json!("accepted");
        by_owner["action"]["reason"] = json!("every user_id\nmatches a user");
        by_owner["requester"]["principal"] = json!({"type": "local_owner"});
        assert_eq!(
            approval_line(&parsed_approval(by_owner)),
            "approval apr_a state=approved action=semantic_correction source=src_a \
             key=payments.user_id->users.id verdict=accepted requester=local_owner \
             requested=10 expires=300010 decided=20 decided_by=local_owner \
             reason=every user_id\\nmatches a user"
        );
        for (decider, shown) in [
            (
                json!({"kind": "device", "device_id": "dev_b"}),
                "device:dev_b",
            ),
            (json!({"kind": "timeout"}), "timeout"),
            (json!({"kind": "agent_credential"}), "unknown"),
        ] {
            let line = approval_line(&parsed_approval(approval("denied", decider)));
            assert!(
                line.ends_with(&format!("decided=20 decided_by={shown}")),
                "{line}"
            );
        }
        let mut tool = approval("pending", serde_json::Value::Null);
        tool["block_id"] = json!("blk_g");
        tool["action"] = json!({
            "kind": "claude_code_tool",
            "tool": "Bash",
            "input": {"text": "{\"command\":\"ls -la\"}", "truncated": false},
            "block_id": "blk_g",
        });
        assert_eq!(
            approval_line(&parsed_approval(tool)),
            "approval apr_a state=pending action=claude_code_tool block=blk_g tool=Bash \
             input_truncated=false requester=device:dev_a requested=10 expires=300010 \
             decided=- decided_by=- input={\"command\":\"ls -la\"}"
        );
        let mut other = approval("withdrawn", serde_json::Value::Null);
        other["action"] = json!({"kind": "terminal_input", "block_id": "blk_a"});
        assert_eq!(
            approval_line(&parsed_approval(other)),
            "approval apr_a state=withdrawn action=unknown requester=device:dev_a \
             requested=10 expires=300010 decided=- decided_by=-"
        );
    }

    #[test]
    fn watching_prints_only_the_approval_events_each_with_its_approval_line() {
        let approval_frame = |seq: u64, event_type: &str, approval: serde_json::Value| {
            let mut frame = frame(seq, event_type);
            frame["event"]["subject_id"] = json!("apr_a");
            frame["event"]["payload"] = json!({ "approval": approval });
            frame
        };
        let (out, err, failure) = stream_shown(
            &[
                json!({"type": "subscribed", "version": 1, "after": 0, "latest_seq": 2}),
                frame(1, "session.created"),
                approval_frame(
                    2,
                    "approval.requested",
                    approval("pending", serde_json::Value::Null),
                ),
                frame(3, "block.archived"),
                approval_frame(2, "approval.requested", json!({})),
                frame(4, "approval.denied"),
                approval_frame(
                    5,
                    "approval.denied",
                    approval("denied", json!({"kind": "timeout"})),
                ),
            ],
            0,
            Shown::Approvals,
        );
        assert_eq!(failure, None);
        assert_eq!(
            out,
            "following ws_a after=0 latest_seq=2\n\
             event 2 approval.requested apr_a\n\
             approval apr_a state=pending action=semantic_correction source=src_a \
             key=payments.user_id->users.id verdict=rejected requester=device:dev_a \
             requested=10 expires=300010 decided=- decided_by=-\n\
             event 4 approval.denied ses_a\n\
             event 5 approval.denied apr_a\n\
             approval apr_a state=denied action=semantic_correction source=src_a \
             key=payments.user_id->users.id verdict=rejected requester=device:dev_a \
             requested=10 expires=300010 decided=20 decided_by=timeout\n"
        );
        assert_eq!(
            err,
            "note: skipped event 3 of unknown type block.archived\n\
             note: event 4 holds no approval this client can read\n"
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
        let revoked = super::closed(
            Some(&CloseFrame {
                code: DisconnectReason::DeviceRevoked.close_code().into(),
                reason: "device_revoked".into(),
            }),
            9,
        );
        assert_eq!(
            revoked.to_string(),
            "device_revoked: the daemon revoked this device and closed the event stream after \
             event 9"
        );
    }

    fn target(state_dir: Option<&str>, token_file: Option<&str>, device: Option<&str>) -> Target {
        Target {
            state_dir: state_dir.map(PathBuf::from),
            address: None,
            token_file: token_file.map(PathBuf::from),
            device: device.map(PathBuf::from),
        }
    }

    #[test]
    fn the_device_file_comes_from_the_flag_else_from_the_variable_unless_local_is_chosen() {
        let variable = || Some(OsString::from("/from/var.json"));
        assert_eq!(
            device_file(&target(None, None, Some("/flag.json")), variable()),
            Some(PathBuf::from("/flag.json"))
        );
        assert_eq!(
            device_file(&target(None, None, None), variable()),
            Some(PathBuf::from("/from/var.json"))
        );
        assert_eq!(
            device_file(&target(None, None, None), Some(OsString::new())),
            None
        );
        assert_eq!(device_file(&target(None, None, None), None), None);
        assert_eq!(
            device_file(&target(Some("/state"), None, None), variable()),
            None
        );
        assert_eq!(
            device_file(&target(None, Some("/token"), None), variable()),
            None
        );
    }

    #[test]
    fn the_device_option_conflicts_with_the_local_ones_and_addresses_are_checked() {
        use clap::{CommandFactory, FromArgMatches, Parser};

        #[derive(Debug, Parser)]
        struct Cli {
            #[command(flatten)]
            args: DaemonArgs,
        }
        let parse = |args: &[&str]| {
            Cli::command()
                .try_get_matches_from(std::iter::once("noetaxis").chain(args.iter().copied()))
                .and_then(|matches| Cli::from_arg_matches(&matches))
        };
        let parsed = parse(&[
            "--device",
            "d.json",
            "--address",
            "studio.local:7443",
            "workspace",
            "list",
        ])
        .unwrap();
        assert_eq!(parsed.args.target.device, Some(PathBuf::from("d.json")));
        assert_eq!(
            parsed.args.target.address.as_deref(),
            Some("studio.local:7443")
        );
        let parsed = parse(&["enroll", "noetaxis-enroll/1/t/f", "--device", "d.json"]).unwrap();
        assert!(matches!(
            parsed.args.command,
            ClientCommand::Enroll { ref name, .. } if name == "noetaxis"
        ));
        for refused in [
            &[
                "--device",
                "d.json",
                "--state-dir",
                "s",
                "workspace",
                "list",
            ][..],
            &[
                "--device",
                "d.json",
                "--token-file",
                "t",
                "workspace",
                "list",
            ],
            &["--address", "studio.local", "workspace", "list"],
        ] {
            assert!(parse(refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn enroll_needs_an_address_that_names_the_daemons_machine() {
        assert_eq!(
            enroll_address(None, Some("192.0.2.10:7443")).unwrap(),
            "192.0.2.10:7443"
        );
        assert_eq!(
            enroll_address(None, Some("studio.local:7443")).unwrap(),
            "studio.local:7443"
        );
        assert_eq!(
            enroll_address(Some("studio.local:7443"), Some("0.0.0.0:7443")).unwrap(),
            "studio.local:7443"
        );
        assert_eq!(
            enroll_address(Some("studio.local:7443"), None).unwrap(),
            "studio.local:7443"
        );
        for unspecified in ["0.0.0.0:53567", "[::]:7443", "[::ffff:0.0.0.0]:7443"] {
            let error = enroll_address(None, Some(unspecified))
                .unwrap_err()
                .to_string();
            assert!(error.contains(unspecified), "{error}");
            assert!(error.contains("--address HOST:PORT"), "{error}");
        }
        let error = enroll_address(None, None).unwrap_err().to_string();
        assert!(error.contains("names no address"), "{error}");
        assert!(error.contains("--address HOST:PORT"), "{error}");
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
    fn a_registration_makes_paths_absolute_and_sends_a_url_as_given() {
        let cwd = std::env::current_dir().unwrap();
        let file = registration("a".to_owned(), "data/missing.csv", None, None, None).unwrap();
        assert_eq!(file.kind, "csv");
        assert_eq!(
            Path::new(&file.location),
            cwd.join("data/missing.csv").as_path()
        );
        assert_eq!(file.credential, None);

        let url = "postgres://reader:s3cret@db/ledger";
        let inline = registration("b".to_owned(), url, None, None, None).unwrap();
        assert_eq!(
            (inline.kind.as_str(), inline.location.as_str()),
            ("postgres", url)
        );
        // A URL stays as given even under a kind that reads a path.
        let mislabeled =
            registration("b".to_owned(), url, Some("csv".to_owned()), None, None).unwrap();
        assert_eq!(mislabeled.location, url);

        let env = registration(
            "c".to_owned(),
            "postgres://reader@db/ledger",
            None,
            Some("LEDGER_PGPASS".to_owned()),
            None,
        )
        .unwrap();
        assert_eq!(
            env.credential,
            Some(SourceCredential::Env {
                name: "LEDGER_PGPASS".to_owned()
            })
        );
        let file = registration(
            "d".to_owned(),
            "postgres://reader@db/ledger",
            Some("postgres".to_owned()),
            None,
            Some(PathBuf::from("secrets/pgpass")),
        )
        .unwrap();
        assert_eq!(
            file.credential,
            Some(SourceCredential::File {
                path: cwd.join("secrets/pgpass").to_str().unwrap().to_owned()
            })
        );

        let error = registration("e".to_owned(), "data/missing.db", None, None, None)
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("cannot detect the kind of source e: "),
            "{error}"
        );
        assert!(error.ends_with("; give it with --kind"), "{error}");
    }

    #[test]
    fn source_lines_escape_their_text_and_name_no_secret() {
        let source = Source {
            id: "src_a".to_owned(),
            workspace_id: "ws_a".to_owned(),
            name: "two\nlines".to_owned(),
            kind: "postgres".to_owned(),
            location: "postgresql://reader@db/ledger".to_owned(),
            credential: Some(CredentialRef::Stored {
                backend: "file".to_owned(),
            }),
            created_at: 1,
            updated_at: 1,
        };
        assert_eq!(
            source_line(&source),
            "source src_a postgres name=two\\nlines location=postgresql://reader@db/ledger"
        );
        assert_eq!(
            credential_line(source.credential.as_ref().unwrap()),
            "credential stored file"
        );
        assert_eq!(
            credential_line(&CredentialRef::Env {
                name: "PGPASS".to_owned()
            }),
            "credential env PGPASS"
        );
        assert_eq!(
            credential_line(&CredentialRef::Unknown),
            "credential unknown"
        );

        let relationship: GraphRelationship = serde_json::from_value(json!({
            "key": "payments.user_id->users.id",
            "from": {"schema": "main", "table": "payments", "column": "user_id"},
            "to": {"schema": "main", "table": "users", "column": "id"},
            "kind": "inferred",
            "status": "inferred",
            "confidence": 92,
        }))
        .unwrap();
        let graph = SourceGraph {
            revision: 2,
            tables: Vec::new(),
            relationships: vec![relationship.clone()],
        };
        let mut out = Vec::new();
        write_graph(&mut out, &graph).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "graph revision=2 tables=0 relationships=1\n\
             relationship payments.user_id->users.id inferred inferred confidence=92\n"
        );
        let declared = GraphRelationship {
            kind: "declared".to_owned(),
            status: "declared".to_owned(),
            confidence: None,
            ..relationship
        };
        assert_eq!(
            relationship_line(&declared),
            "relationship payments.user_id->users.id declared declared"
        );
    }

    #[test]
    fn query_and_artifact_lines_name_their_ids_states_and_error_code() {
        let query: Query = serde_json::from_value(json!({
            "id": "qry_a",
            "workspace_id": "ws_a",
            "session_id": "ses_a",
            "block_id": "blk_a",
            "source_id": "src_a",
            "statement": "DELETE FROM t",
            "state": "failed",
            "engine": "sqlite",
            "error": {"code": "read_only", "message": "a write\nstatement"},
            "created_at": 1,
            "updated_at": 2,
        }))
        .unwrap();
        assert_eq!(
            query_line(&query),
            "query qry_a failed block=blk_a source=src_a engine=sqlite error=read_only \
             message=a write\\nstatement"
        );
        let queued = Query {
            state: ExecutionState::Queued,
            engine: None,
            error: None,
            ..query.clone()
        };
        assert_eq!(
            query_line(&queued),
            "query qry_a queued block=blk_a source=src_a"
        );
        let completed = Query {
            state: ExecutionState::Completed,
            error: None,
            artifact_id: Some("art_a".to_owned()),
            table_block_id: Some("blk_t".to_owned()),
            ..query
        };
        assert_eq!(
            query_line(&completed),
            "query qry_a completed block=blk_a source=src_a engine=sqlite artifact=art_a \
             table_block=blk_t"
        );

        let artifact: Artifact = serde_json::from_value(json!({
            "id": "art_a",
            "workspace_id": "ws_a",
            "query_id": "qry_a",
            "block_id": "blk_a",
            "content_type": "application/vnd.apache.arrow.file",
            "created_at": 3,
            "source": {"source_id": "src_a", "name": "shop", "kind": "sqlite", "engine": "sqlite"},
            "schema": [
                {"name": "id", "data_type": "Int64", "nullable": false},
                {"name": "two words", "data_type": "Utf8", "nullable": true},
            ],
            "row_count": 2,
            "byte_size": 900,
            "truncated": true,
            "execution": {
                "started_at": 1, "finished_at": 3, "duration_ms": 2, "max_rows": null,
                "statement_timeout_ms": 500, "row_cap": 2, "byte_cap": 1024,
            },
            "retention": "keep_until_deleted",
        }))
        .unwrap();
        assert_eq!(
            artifact_line(&artifact),
            "artifact art_a query=qry_a rows=2 bytes=900 truncated=true"
        );
        let mut out = Vec::new();
        write_artifact(&mut out, &artifact).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "artifact art_a\n\
             workspace_id ws_a\n\
             query_id qry_a\n\
             block_id blk_a\n\
             content_type application/vnd.apache.arrow.file\n\
             created_at 3\n\
             source src_a sqlite name=shop engine=sqlite\n\
             row_count 2\n\
             byte_size 900\n\
             truncated true\n\
             retention keep_until_deleted\n\
             execution started_at=1 finished_at=3 duration_ms=2 max_rows=none \
             statement_timeout_ms=500 row_cap=2 byte_cap=1024\n\
             column id Int64\n\
             column two words Utf8\n"
        );

        // The provenance comes between the execution and the columns: none
        // for an artifact of a client's query, the attribution for an
        // agent's.
        let mut of_client = artifact.clone();
        of_client.provenance = Some(
            serde_json::from_value(json!({
                "agent": null,
                "session_id": "ses_a",
                "query_id": "qry_a",
                "origin_block_id": null,
            }))
            .unwrap(),
        );
        let mut out = Vec::new();
        write_artifact(&mut out, &of_client).unwrap();
        let lines = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = lines.lines().collect();
        assert_eq!(
            lines[12..],
            [
                "provenance session=ses_a query=qry_a origin_block=none",
                "agent none",
                "column id Int64",
                "column two words Utf8",
            ]
        );
        let mut of_agent = of_client;
        of_agent.provenance = Some(
            serde_json::from_value(json!({
                "agent": {
                    "kind": "agent",
                    "principal": {"type": "device", "device_id": "dev_a"},
                    "workspace_id": "ws_a",
                    "session_id": "ses_a",
                    "client": {"name": "claude code", "version": "2.1.0", "reported_by": "client"},
                },
                "session_id": "ses_a",
                "query_id": "qry_a",
                "origin_block_id": "blk_o",
            }))
            .unwrap(),
        );
        let mut out = Vec::new();
        write_artifact(&mut out, &of_agent).unwrap();
        let lines = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = lines.lines().collect();
        assert_eq!(
            lines[12..14],
            [
                "provenance session=ses_a query=qry_a origin_block=blk_o",
                "agent agent=device:dev_a session=ses_a client=claude code/2.1.0",
            ]
        );
    }

    #[test]
    fn an_event_line_names_the_attribution_of_an_agent_event_and_no_other() {
        let mut plain = event(7, "query.completed");
        plain.payload = json!({"state": "completed", "row_count": 3});
        assert_eq!(event_line(&plain), "event 7 query.completed ses_a");
        let mut null = plain.clone();
        null.payload["attribution"] = serde_json::Value::Null;
        assert_eq!(event_line(&null), "event 7 query.completed ses_a");

        let attribution = |principal: serde_json::Value, client: serde_json::Value| {
            json!({
                "kind": "agent",
                "principal": principal,
                "workspace_id": "ws_a",
                "session_id": "ses_b",
                "client": client,
            })
        };
        let mut local = plain.clone();
        local.payload["attribution"] = attribution(
            json!({"type": "local_owner"}),
            json!({"name": "rmcp", "version": "3.16.0", "reported_by": "client"}),
        );
        assert_eq!(
            event_line(&local),
            "event 7 query.completed ses_a agent=local_owner session=ses_b client=rmcp/3.16.0"
        );
        let mut device = plain.clone();
        device.payload["attribution"] = attribution(
            json!({"type": "device", "device_id": "dev_c"}),
            serde_json::Value::Null,
        );
        assert_eq!(
            event_line(&device),
            "event 7 query.completed ses_a agent=device:dev_c session=ses_b"
        );
        // A label with a line break stays on one line, and a principal or an
        // attribution this client does not know is still marked.
        let mut tricky = plain.clone();
        tricky.payload["attribution"] = attribution(
            json!({"type": "agent_credential", "id": "x"}),
            json!({"name": "a\nb", "version": "1", "reported_by": "client"}),
        );
        assert_eq!(
            event_line(&tricky),
            "event 7 query.completed ses_a agent=unknown session=ses_b client=a\\nb/1"
        );
        let mut unreadable = plain;
        unreadable.payload["attribution"] = json!("agent");
        assert_eq!(
            event_line(&unreadable),
            "event 7 query.completed ses_a agent=unknown"
        );
    }

    #[test]
    fn a_page_prints_its_header_and_rows_and_an_unreadable_one_is_an_error() {
        use std::sync::Arc;

        use arrow_ipc::writer::StreamWriter;
        use noetaxis_core::arrow::array::{ArrayRef, Int64Array, StringArray};
        use noetaxis_core::{DataType, Field, RecordBatch, Schema};

        let schema = Arc::new(Schema::new(vec![
            Field::new("id", DataType::Int64, false),
            Field::new("name", DataType::Utf8, true),
        ]));
        let batch = |ids: Vec<i64>, names: Vec<Option<&str>>| {
            RecordBatch::try_new(
                schema.clone(),
                vec![
                    Arc::new(Int64Array::from(ids)) as ArrayRef,
                    Arc::new(StringArray::from(names)) as ArrayRef,
                ],
            )
            .unwrap()
        };
        let mut stream = Vec::new();
        let mut writer = StreamWriter::try_new(&mut stream, &schema).unwrap();
        writer
            .write(&batch(vec![1, 2], vec![Some("a"), None]))
            .unwrap();
        writer.write(&batch(vec![3], vec![Some("it's")])).unwrap();
        writer.finish().unwrap();
        drop(writer);
        let mut out = Vec::new();
        write_page(&mut out, "art_a", Bytes::from(stream)).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "id\tname\n1\t'a'\n2\tNULL\n3\t'it''s'\n"
        );

        let mut schema_only = Vec::new();
        StreamWriter::try_new(&mut schema_only, &schema)
            .unwrap()
            .finish()
            .unwrap();
        let mut out = Vec::new();
        write_page(&mut out, "art_a", Bytes::from(schema_only)).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "id\tname\n");

        let mut out = Vec::new();
        let error = write_page(&mut out, "art_a", Bytes::from_static(b"not arrow"))
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("the page of artifact art_a is not a readable Arrow IPC stream: "),
            "{error}"
        );
        assert!(out.is_empty());
    }

    #[test]
    fn generated_keys_are_valid_and_distinct() {
        let first = generate_key().unwrap();
        let second = generate_key().unwrap();
        assert_eq!(first.as_str().len(), GENERATED_KEY_BYTES * 2);
        assert_ne!(first, second);
    }
}
