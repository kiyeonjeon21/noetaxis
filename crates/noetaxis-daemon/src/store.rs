//! The workspace store: one SQLite database in WAL mode in the state
//! directory, [`DATABASE_FILE`].
//!
//! [`Store::open`] creates the database file with mode 0600 before SQLite
//! opens it, so the `-wal` and `-shm` files SQLite creates next to it get the
//! same mode.
//! It reads the recorded schema version before it writes anything, refuses a
//! database of a newer version or one that is not a store, leaving it as it
//! was, and then sets every connection setting explicitly:
//!
//! - `journal_mode=wal`;
//! - `synchronous=FULL` ([`SYNCHRONOUS_FULL`]): every commit syncs the WAL,
//!   so a committed transaction does not depend on a later checkpoint;
//! - `foreign_keys=ON`;
//! - a busy timeout of [`BUSY_TIMEOUT`], so a write waits for another
//!   connection's write instead of failing at once;
//! - `wal_autocheckpoint` of [`WAL_AUTOCHECKPOINT_PAGES`] pages and
//!   `journal_size_limit` of [`JOURNAL_SIZE_LIMIT_BYTES`] bytes, which bound
//!   how far the WAL file grows once no reader holds an old snapshot.
//!
//! Each missing step of [`MIGRATIONS`] is then applied in its own immediate
//! transaction that also records its version and when it was applied in
//! `schema_migrations`; a step another process applied meanwhile is skipped.
//!
//! A store holds one writer connection and one read-only connection, each
//! behind its own lock, so a read never waits for a write of this store.
//!
//! # Writes
//!
//! Every write is one `BEGIN IMMEDIATE` transaction on the writer
//! connection that mints the IDs it needs into the `minted_ids` ledger,
//! changes the state and, for each state change it makes, adds one to the
//! workspace's `last_seq` and inserts one event with that sequence number,
//! then commits.
//! Every write makes one state change and records exactly one event, except
//! completing a query, which makes three (the query completes, its artifact
//! is recorded and its Table block is created) and records their three
//! events with consecutive sequence numbers ([`Committed::events`]), and
//! queueing an agent query, which makes two (its SQL block is created and
//! its query queued) and records their two events the same way.
//! Requesting and settling an approval are writes of this kind too, each
//! with its one event (see "Approvals" below), and so are creating, resizing,
//! ending and interrupting a terminal (see "Terminals" below).
//! The writes of an Agent block record one event per change too, several
//! in one transaction where they change several things at once, such as a
//! turn's start with its user message (see "Agent blocks" below).
//! The sequence number is read and written inside the immediate transaction,
//! which holds SQLite's write lock, so it rises by one per event of a
//! workspace across threads and across processes, and each workspace has its
//! own sequence.
//! A write that changes nothing, such as a rename to the same name, commits
//! nothing and records no event ([`Committed::event`] is `None`).
//! A write that fails at any point before its commit, its events included,
//! rolls back as a whole.
//! The device writes are the exception: devices belong to no workspace, so
//! they record no event (see "Devices" below); so are the query and
//! approval policy writes, which are administrative (see "Query policies"
//! below).
//!
//! A minted ID is drawn again when the ledger already holds it, and ledger
//! rows are never deleted, so no ID is minted twice, not even the ID of a
//! record that was deleted.
//! Approval IDs are the exception: the `approvals` table, whose rows are
//! never deleted, is their ledger (see "Approvals" below).
//!
//! # Keyed writes
//!
//! The session mutations, creating and renaming a workspace and creating and
//! closing a session, each have a keyed variant
//! ([`Store::create_workspace_keyed`], [`Store::rename_workspace_keyed`],
//! [`Store::create_session_keyed`], [`Store::close_session_keyed`]) that
//! takes an idempotency key, a fingerprint of the request and a closure that
//! renders what the write committed to the response text stored under the
//! key.
//! So do the source mutations, registering and removing a source and
//! recording a discovery run on it ([`Store::register_source_keyed`],
//! [`Store::remove_source_keyed`],
//! [`Store::record_source_discovery_keyed`]).
//! So do creating an SQL block, queueing a query, queueing an agent query
//! with its SQL block, cancelling a query and deleting an artifact
//! ([`Store::create_block_keyed`], [`Store::start_query_keyed`],
//! [`Store::queue_agent_query_keyed`], [`Store::cancel_query_keyed`],
//! [`Store::delete_artifact_keyed`]), requesting an approval
//! ([`Store::request_approval_keyed`]), creating a terminal
//! ([`Store::create_terminal_keyed`]), and creating an Agent block, starting
//! its turn and recording its tool permission request
//! ([`Store::create_agent_keyed`], [`Store::start_agent_turn_keyed`],
//! [`Store::request_agent_permission_keyed`]).
//! The store treats the fingerprint and the response as opaque text and
//! compares fingerprints for equality only.
//!
//! A keyed write runs in one `BEGIN IMMEDIATE` transaction that first looks
//! the key up in `idempotency_keys`:
//!
//! - a key stored with the same fingerprint returns the stored response as
//!   [`KeyedWrite::Replayed`] and changes nothing;
//! - a key stored with another fingerprint fails with
//!   [`StoreError::IdempotencyKeyReused`] and changes nothing;
//! - an unknown key makes the write, renders its response and inserts the
//!   key row in the same transaction as the change and its event, so the
//!   three commit together or not at all ([`KeyedWrite::Applied`]).
//!
//! The key row records the workspace the write belongs to and its sequence
//! position: the sequence number of the last event the write recorded.
//! A keyed write that changes nothing, a rename to the name the workspace
//! has, still commits its key row, at the workspace's latest sequence number
//! and with the response rendered from the unchanged record, and records no
//! event, so a retry returns that response and a later rename with the same
//! key and request does not rename it again.
//! A write that fails, before or at its commit, stores no key, so a retry
//! with the same key tries the write again.
//!
//! The unkeyed methods behave as before and store no key; the admin commands
//! and the control lines use them.
//!
//! An operation that does work outside the store before its keyed write,
//! such as a discovery run, looks its key up first with
//! [`Store::keyed_response`], so a retry returns the stored response without
//! doing that work again.
//!
//! # Queries and artifacts
//!
//! A query moves through its execution states only as the transition table
//! allows, each move one transaction with its event; an artifact is
//! recorded only with the completion of its query, within the workspace's
//! artifact quota.
//! See the `queries` submodule for the table and the writes.
//!
//! # Devices
//!
//! The enrolled devices and their enrollment tokens belong to the daemon,
//! not to a workspace.
//! Issuing a token, enrolling a device and revoking one are each one
//! `BEGIN IMMEDIATE` transaction that advances no sequence and records no
//! event; a refused one changes nothing.
//! Enrollment checks the token first in a read transaction and takes the
//! write transaction only for a token that passed, where it checks the
//! token again; so an invalid, unknown, used or expired token is refused
//! without the write lock.
//! The store keeps only the SHA-256 digest of a token and of a device's
//! secret, and compares a presented one in constant time.
//! Granting a device remote terminal input and revoking the grant are
//! device writes too; a revoked device holds no grant.
//! See the `devices` submodule for the writes, the refusals and the reads.
//!
//! # Approvals
//!
//! An approval waits for a person's decision: it is requested pending, with
//! its `approval.requested` event, and settled exactly once, approved or
//! denied, with its `approval.approved` or `approval.denied` event; a
//! decision on a settled approval changes nothing and records no event.
//! Approval rows are never deleted and a settled one is never changed.
//! See the `approvals` submodule for the writes, the reads and the
//! workspace's approval policy, an administrative write like the query
//! policy.
//!
//! # Terminals
//!
//! A terminal block is the record of a process on a pseudo-terminal that the
//! daemon runs, kept in a table of its own with the `blk_` ID of its block.
//! It is created `running` with its block's `block.created` event, resized
//! with one `terminal.resized` event each, and leaves `running` exactly once,
//! to `exited` with one `terminal.exited` event or to `interrupted` with one
//! `terminal.interrupted` event; a terminal that left `running` is never
//! changed again.
//! The store never holds a terminal's output.
//! See the `terminals` submodule for the states, the writes and the reads.
//!
//! # Agent blocks
//!
//! An Agent block is the record of a Claude Code session that the daemon
//! runs headless, kept in a table of its own with the `blk_` ID of its
//! block, and its transcript, whose items are appended with an index of
//! their own and never changed.
//! It is created `running` with its block's `block.created` event and its
//! first user message; each turn ends exactly once, `idle` or `failed` with
//! one `agent.turn_ended` event or `interrupted` with one `agent.interrupted`
//! event, and only a message or a resume starts the next one.
//! The approval of a Claude Code tool permission belongs to its Agent
//! block, and an agent query its MCP server made names it as its origin.
//! See the `agents` submodule for the states, the transcripts, the writes
//! and the reads.
//!
//! # Query policies
//!
//! A workspace has at most one query policy, the bounds of its agent
//! queries ([`QueryPolicy`]); without one it runs under the default policy.
//! Setting and resetting it ([`Store::set_query_policy`],
//! [`Store::reset_query_policy`]) are administrative writes: each is one
//! `BEGIN IMMEDIATE` transaction that advances no sequence and records no
//! event, like a device write, and a refused one changes nothing.
//! A policy is refused unless it passes [`QueryPolicy::check`] and every
//! source it allows is a source of its workspace.
//! [`Store::query_policy`] reads it.
//!
//! # Retention
//!
//! A store opened with [`Store::open`] keeps every event.
//! [`Store::with_event_retention`] sets a count: each write that commits
//! then deletes, in its own transaction, the events of the workspace it
//! wrote whose sequence number is the workspace's latest minus that count
//! or lower, so the workspace keeps its last that many events.
//! The idempotency keys of that workspace at or below the same position
//! are deleted with them, so a key lives as long as the event it recorded;
//! a retry with an expired key makes the write again.
//! The `minted_ids` rows of deleted events stay, so their IDs are never
//! minted again.
//! A workspace keeps its events until the next write to it, and a store
//! without a count, such as the one an admin command opens beside a running
//! daemon, never deletes any.
//!
//! # Checkpoints
//!
//! Besides SQLite's passive autocheckpoint, a write that leaves the WAL file
//! larger than [`WAL_TRUNCATE_THRESHOLD_BYTES`] attempts a
//! `wal_checkpoint(TRUNCATE)` without waiting: when a reader still uses the
//! WAL, the attempt gives up at once instead of stalling the writer, and a
//! later write tries again.
//! So the WAL file is at most [`WAL_SIZE_BOUND_BYTES`] after a write made
//! while no reader holds an old snapshot; while one does, it grows by what is
//! committed meanwhile, and shrinks back after the reader releases it.
//!
//! # Reads
//!
//! Every read runs in one read transaction of the read-only connection, so it
//! sees one committed state and never waits for a write.
//!
//! [`Store::snapshot`] reads a workspace, its sessions, blocks, terminal
//! and Agent blocks included, sources, queries and artifacts in one read
//! transaction, so they are the state right after the event numbered by the
//! workspace's `last_seq`, which is the snapshot's sequence number
//! ([`Snapshot::seq`]).
//! [`Store::events_after`] reads, in one read transaction, the events after
//! a cursor in order with the oldest retained and the latest sequence
//! number, or answers [`EventsAfter::TooOld`] when retention deleted events
//! right after the cursor; it never returns a range with a gap.
//!
//! # Backup
//!
//! [`Store::backup`] writes a consistent copy of the database with
//! `VACUUM INTO` from its own read-only connection, so it neither blocks nor
//! waits for writes.
//! [`Store::recorded_artifacts`] reads the artifacts such a copy records
//! without writing to it, for the portable export (`crate::export`).

mod agents;
mod approvals;
mod devices;
mod migrations;
mod queries;
mod records;
mod terminals;

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::num::NonZeroU64;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::config::DbConfig;
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Params, Row, Transaction, TransactionBehavior, params,
};
use serde_json::{Value, json};

pub use agents::{
    Agent, AgentInterruption, AgentItems, AgentPermission, AgentPermissionDecision, AgentState,
    AgentStateReason, AgentTranscriptPage, AgentTurnStart, MAX_AGENT_ENTRY_BYTES,
    MAX_AGENT_NAME_BYTES, NewAgent, NewAgentPermission, NewAgentTurn,
};
pub use approvals::{
    Approval, ApprovalDecider, ApprovalState, NewApproval, SettleOutcome, Settlement,
};
pub use devices::{Device, DeviceVerdict, EnrolledDevice, IssuedEnrollmentToken};
pub use migrations::{MIGRATIONS, Migration, SCHEMA_VERSION};
pub use records::{
    AgentQuery, Artifact, Block, BlockConfig, BlockLifecycle, BlockLimits, BlockType, Committed,
    Event, EventKind, EventsAfter, ExecutionState, KeyedWrite, NewAgentQuery, NewArtifact,
    NewSource, Query, QueryCompletion, QueryError, Session, SessionState, Snapshot, Source,
    SourceDiscovery, SourceKind, SqlBlock, TableBlock, TableColumn, TerminalBlock, Workspace,
};
pub(crate) use records::{engine_from_name, engine_name};
pub use terminals::{
    NewTerminal, Terminal, TerminalExitReason, TerminalExitStatus, TerminalInterruption,
    TerminalSize, TerminalState,
};

use crate::id::{
    self, ApprovalId, ArtifactId, BlockId, DeviceId, EnrollmentTokenId, EventId, IdError, IdKind,
    QueryId, SessionId, SourceId, WorkspaceId,
};
use crate::policy::QueryPolicy;
use crate::state_dir::{self, StateDirError};

/// The name of the database file in the state directory.
pub const DATABASE_FILE: &str = "store.sqlite3";

/// How long a statement waits for another connection's lock before it fails
/// as busy.
pub const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// How long [`Store::open`] waits before it tries again to switch a new
/// database to WAL that another process was switching.
const WAL_SWITCH_RETRY: Duration = Duration::from_millis(10);

/// The value `PRAGMA synchronous` reads back for `FULL`.
pub const SYNCHRONOUS_FULL: i64 = 2;

/// The WAL size, in pages, past which a commit runs a passive checkpoint.
pub const WAL_AUTOCHECKPOINT_PAGES: i64 = 1000;

/// The size, in bytes, the WAL file is truncated to when it is reset after a
/// checkpoint.
pub const JOURNAL_SIZE_LIMIT_BYTES: i64 = 8 * 1024 * 1024;

/// The WAL file size, in bytes, past which a write attempts a
/// `wal_checkpoint(TRUNCATE)` that does not wait for readers.
pub const WAL_TRUNCATE_THRESHOLD_BYTES: u64 = 4 * 1024 * 1024;

/// The bound on the WAL file size, in bytes, after a write made while no
/// reader holds an old snapshot: [`JOURNAL_SIZE_LIMIT_BYTES`].
///
/// Such a write leaves the WAL at most [`WAL_TRUNCATE_THRESHOLD_BYTES`],
/// below this bound; the bound is also the size SQLite truncates the WAL
/// file to whenever it restarts it, so a WAL that grew while a reader held a
/// snapshot shrinks back to it even when no truncating checkpoint runs.
pub const WAL_SIZE_BOUND_BYTES: u64 = JOURNAL_SIZE_LIMIT_BYTES as u64;

/// How many times a mint is drawn again when the ledger already holds the
/// drawn ID.
const MINT_ATTEMPTS: u32 = 8;

/// Everything that can go wrong with the store.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The state directory or the database file could not be prepared.
    #[error(transparent)]
    StateDir(#[from] StateDirError),

    /// SQLite failed.
    #[error("store {}: cannot {action}: {source}", path.display())]
    Sqlite {
        /// What was being done.
        action: String,
        /// The database file.
        path: PathBuf,
        /// The underlying cause.
        #[source]
        source: rusqlite::Error,
    },

    /// The database records a schema version newer than this binary
    /// supports; it was left unchanged.
    #[error(
        "store {} has schema version {found}, newer than version {supported} \
         that this noetaxisd supports; use a newer noetaxisd",
        path.display()
    )]
    NewerVersion {
        /// The database file.
        path: PathBuf,
        /// The version the database records.
        found: i64,
        /// The newest version this binary supports, [`SCHEMA_VERSION`].
        supported: u32,
    },

    /// The file is a database without a store schema; it was left
    /// unchanged.
    #[error(
        "{} is a SQLite database without a noetaxisd schema, not a noetaxisd store",
        path.display()
    )]
    NotAStore {
        /// The database file.
        path: PathBuf,
    },

    /// SQLite kept another journal mode than WAL.
    #[error("store {}: the journal mode stays {mode} instead of wal", path.display())]
    JournalMode {
        /// The database file.
        path: PathBuf,
        /// The journal mode SQLite reported.
        mode: String,
    },

    /// A thread panicked while it held a connection of the store.
    #[error(
        "store {}: a connection is unusable after a thread failed while using it",
        path.display()
    )]
    Poisoned {
        /// The database file.
        path: PathBuf,
    },

    /// A new ID could not be minted.
    #[error(transparent)]
    Id(#[from] IdError),

    /// Every ID drawn for a new record was already in the ledger.
    #[error("cannot mint a new {kind} ID: {attempts} drawn IDs were all minted before")]
    MintExhausted {
        /// The kind of ID.
        kind: IdKind,
        /// How many IDs were drawn.
        attempts: u32,
    },

    /// Every ID drawn for a new approval was already an approval's.
    #[error("cannot mint a new approval ID: {attempts} drawn IDs were all minted before")]
    ApprovalIdExhausted {
        /// How many IDs were drawn.
        attempts: u32,
    },

    /// A workspace name is empty.
    #[error("a workspace name cannot be empty")]
    EmptyName,

    /// No workspace has the ID.
    #[error("no workspace has the ID {id}")]
    UnknownWorkspace {
        /// The ID that was asked for.
        id: WorkspaceId,
    },

    /// No session has the ID.
    #[error("no session has the ID {id}")]
    UnknownSession {
        /// The ID that was asked for.
        id: SessionId,
    },

    /// The session is closed.
    #[error("session {id} is already closed")]
    SessionClosed {
        /// The closed session.
        id: SessionId,
    },

    /// A block was to be created in a session of another workspace.
    #[error("session {session} belongs to workspace {actual}, not to workspace {workspace}")]
    SessionInOtherWorkspace {
        /// The session.
        session: SessionId,
        /// The workspace that was named.
        workspace: WorkspaceId,
        /// The workspace the session belongs to.
        actual: WorkspaceId,
    },

    /// No block has the ID.
    #[error("no block has the ID {id}")]
    UnknownBlock {
        /// The ID that was asked for.
        id: BlockId,
    },

    /// A block's configuration was to be replaced by one of another type.
    #[error(
        "block {id} is a {stored} block and stays one; it cannot take a {requested} configuration"
    )]
    BlockTypeFixed {
        /// The block.
        id: BlockId,
        /// Its type.
        stored: BlockType,
        /// The type of the configuration that was given.
        requested: BlockType,
    },

    /// A query was to run a block that is not an SQL block.
    #[error("block {id} is a {block_type} block, not an SQL block")]
    BlockNotSql {
        /// The block.
        id: BlockId,
        /// Its type.
        block_type: BlockType,
    },

    /// An SQL block was to be created without a source to read.
    #[error("an SQL block needs a registered source")]
    SqlBlockWithoutSource,

    /// No query has the ID.
    #[error("no query has the ID {id}")]
    UnknownQuery {
        /// The ID that was asked for.
        id: QueryId,
    },

    /// No artifact has the ID; a deleted artifact has none either.
    #[error("no artifact has the ID {id}")]
    UnknownArtifact {
        /// The ID that was asked for.
        id: ArtifactId,
    },

    /// A query was to move between execution states the transition table
    /// does not allow; nothing was changed.
    #[error("query {id} cannot move from {from} to {to}")]
    IllegalTransition {
        /// The query.
        id: QueryId,
        /// The state it is in.
        from: ExecutionState,
        /// The state that was asked for.
        to: ExecutionState,
    },

    /// Recording an artifact would take its workspace past its artifact
    /// quota; nothing was changed.
    #[error(
        "the artifact quota of workspace {workspace} is {quota} bytes: {used} bytes are \
         used and the new artifact needs {needed} more"
    )]
    QuotaExceeded {
        /// The workspace.
        workspace: WorkspaceId,
        /// The quota, in bytes.
        quota: u64,
        /// The bytes its recorded artifacts take.
        used: u64,
        /// The bytes of the artifact that was refused.
        needed: u64,
    },

    /// A source name is empty.
    #[error("a source name cannot be empty")]
    EmptySourceName,

    /// No source has the ID.
    #[error("no source has the ID {id}")]
    UnknownSource {
        /// The ID that was asked for.
        id: SourceId,
    },

    /// The workspace already has a source with the name; nothing was
    /// changed.
    #[error("workspace {workspace} already has a source named `{name}`")]
    SourceNameTaken {
        /// The workspace.
        workspace: WorkspaceId,
        /// The name that is taken.
        name: String,
    },

    /// A query policy is outside the bounds of a policy; nothing was
    /// changed.
    #[error("{reason}")]
    InvalidQueryPolicy {
        /// Which limit is outside its bounds, and its bounds.
        reason: String,
    },

    /// An approval policy is outside the bounds of a policy; nothing was
    /// changed.
    #[error("{reason}")]
    InvalidApprovalPolicy {
        /// Which setting is outside its bounds, and its bounds.
        reason: String,
    },

    /// No approval has the ID.
    #[error("no approval has the ID {id}")]
    UnknownApproval {
        /// The ID that was asked for.
        id: ApprovalId,
    },

    /// An approval was to be approved with its timeout as the decider; the
    /// timeout only ever denies, so nothing was changed.
    #[error("the timeout of approval {id} only ever denies it")]
    TimeoutNeverApproves {
        /// The approval.
        id: ApprovalId,
    },

    /// No terminal has the ID.
    #[error("no terminal has the ID {id}")]
    UnknownTerminal {
        /// The ID that was asked for.
        id: BlockId,
    },

    /// A terminal that left `running` was to be resized or ended; nothing
    /// was changed.
    #[error("terminal {id} is {state}, not running")]
    TerminalNotRunning {
        /// The terminal.
        id: BlockId,
        /// The state it is in.
        state: TerminalState,
    },

    /// A terminal, a size or an exit status the store does not record;
    /// nothing was changed.
    #[error("{reason}")]
    InvalidTerminal {
        /// What is wrong with it.
        reason: String,
    },

    /// No Agent block has the ID.
    #[error("no Agent block has the ID {id}")]
    UnknownAgent {
        /// The ID that was asked for.
        id: BlockId,
    },

    /// A turn was to start on an Agent block that runs one; nothing was
    /// changed.
    #[error("Agent block {id} runs a turn; send the message when it ends")]
    AgentBusy {
        /// The Agent block.
        id: BlockId,
    },

    /// A resume was asked of an Agent block that is `idle` or has no
    /// recorded Claude Code session; nothing was changed.
    #[error(
        "Agent block {id} is {state}{}; {}",
        if *has_session { "" } else { " without a recorded Claude Code session" },
        if *state == AgentState::Idle { "send it a message" } else { "send it a message to start a new session" }
    )]
    AgentNotResumable {
        /// The Agent block.
        id: BlockId,
        /// The state it is in.
        state: AgentState,
        /// Whether it has a recorded Claude Code session ID.
        has_session: bool,
    },

    /// Claude Code's output, a turn's end or a permission request was to be
    /// recorded for an Agent block that runs no turn; nothing was changed.
    #[error("Agent block {id} runs no turn; it is {state}")]
    AgentNotRunning {
        /// The Agent block.
        id: BlockId,
        /// The state it is in.
        state: AgentState,
    },

    /// An Agent block, a transcript entry, a session ID or a permission
    /// request the store does not record; nothing was changed.
    #[error("{reason}")]
    InvalidAgent {
        /// What is wrong with it.
        reason: String,
    },

    /// A device name is empty.
    #[error("a device name cannot be empty")]
    EmptyDeviceName,

    /// The enrollment token was not issued by this daemon: it names no
    /// enrollment token, or its digest does not match the stored one;
    /// nothing was changed.
    /// The error never quotes the presented token.
    #[error("the enrollment token is not one this daemon issued")]
    EnrollmentTokenInvalid,

    /// The enrollment token enrolled a device before; nothing was changed.
    #[error("enrollment token {id} was already used to enroll a device")]
    EnrollmentTokenUsed {
        /// The token's ID.
        id: EnrollmentTokenId,
    },

    /// The enrollment token is past its expiry; nothing was changed.
    #[error("enrollment token {id} expired at {expires_at} (Unix milliseconds)")]
    EnrollmentTokenExpired {
        /// The token's ID.
        id: EnrollmentTokenId,
        /// When it expired, in Unix milliseconds.
        expires_at: i64,
    },

    /// No device has the ID.
    #[error("no device has the ID {id}")]
    UnknownDevice {
        /// The ID that was asked for.
        id: DeviceId,
    },

    /// The operating system's random generator failed to draw a token or
    /// a device secret; nothing was changed.
    #[error("cannot draw a secret from the operating system: {0}")]
    Random(getrandom::Error),

    /// A stored value is not one the store writes.
    #[error("store {} is corrupt: {what}", path.display())]
    Corrupt {
        /// The database file.
        path: PathBuf,
        /// What is wrong.
        what: String,
    },

    /// A check run before commit failed the write, which was rolled back.
    #[error("store {}: the write was rolled back before its commit: {reason}", path.display())]
    RolledBack {
        /// The database file.
        path: PathBuf,
        /// Why the check failed the write.
        reason: String,
    },

    /// An idempotency key was stored with another request fingerprint;
    /// nothing was changed.
    #[error("the idempotency key `{key}` was used before for another request")]
    IdempotencyKeyReused {
        /// The key.
        key: String,
    },

    /// The response of a keyed write could not be rendered; the write was
    /// rolled back.
    #[error(
        "store {}: the write was rolled back because its response could not be rendered: {reason}",
        path.display()
    )]
    ResponseNotRendered {
        /// The database file.
        path: PathBuf,
        /// Why the response could not be rendered.
        reason: String,
    },

    /// The backup destination exists and is not empty; it was left as it was.
    #[error("the backup destination {} exists and is not empty", path.display())]
    BackupExists {
        /// The destination.
        path: PathBuf,
    },

    /// The backup destination could not be created, checked or synced.
    #[error("cannot {action} the backup {}: {source}", path.display())]
    Backup {
        /// What was being done.
        action: &'static str,
        /// The destination.
        path: PathBuf,
        /// The underlying cause.
        #[source]
        source: io::Error,
    },
}

/// A check a write runs inside its transaction after its change, its event
/// and, for a keyed write, its idempotency key are written and before it
/// commits; an `Err` rolls the write back with [`StoreError::RolledBack`].
///
/// It exists so tests can fail a write at its last moment and look at the
/// transaction's own view; the daemon never sets one.
#[doc(hidden)]
pub type BeforeCommit = Box<dyn FnMut(&Connection) -> Result<(), String> + Send>;

/// The [`BeforeCommit`] check of a store, if one is set.
#[derive(Default)]
struct BeforeCommitSlot(Mutex<Option<BeforeCommit>>);

impl fmt::Debug for BeforeCommitSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let set = self.0.lock().map(|slot| slot.is_some()).unwrap_or(true);
        f.debug_struct("BeforeCommitSlot")
            .field("set", &set)
            .finish()
    }
}

/// A migration step as the store recorded it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppliedMigration {
    /// The schema version of the step.
    pub version: u32,
    /// When it was applied, in Unix milliseconds.
    pub applied_at: i64,
}

/// The workspace store of one state directory, open and migrated.
#[derive(Debug)]
pub struct Store {
    state_dir: PathBuf,
    path: PathBuf,
    writer: Mutex<Connection>,
    reader: Mutex<Connection>,
    before_commit: BeforeCommitSlot,
    event_retention: Option<NonZeroU64>,
}

impl Store {
    /// Opens the store in `state_dir`, creating the directory (mode 0700) and
    /// the database file (mode 0600) when they do not exist, and migrates it
    /// to [`SCHEMA_VERSION`].
    ///
    /// A database of a newer schema version is refused with
    /// [`StoreError::NewerVersion`], and a database that is not a store with
    /// [`StoreError::NotAStore`]; neither is written to.
    pub fn open(state_dir: &Path) -> Result<Self, StoreError> {
        state_dir::create(state_dir)?;
        let path = state_dir.join(DATABASE_FILE);
        drop(state_dir::create_private_file(&path)?);

        let mut writer = open_connection(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE,
            "open the database",
        )?;
        // Nothing is written before the version is known to be supported, not
        // even the checkpoint SQLite runs when the last connection to a WAL
        // database closes.
        set_checkpoint_on_close(&writer, &path, false)?;
        // The version and the schema are read in one read transaction, so a
        // first migration another process commits in between cannot make a
        // new store look like a database that is not a store.
        let (found, has_schema) = {
            let snapshot = writer
                .transaction()
                .map_err(at(&path, "begin reading the schema version"))?;
            let found =
                recorded_version(&snapshot).map_err(at(&path, "read the schema version"))?;
            let has_schema: bool = snapshot
                .query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema)", [], |row| {
                    row.get(0)
                })
                .map_err(at(&path, "read the schema"))?;
            (found, has_schema)
        };
        if found > i64::from(SCHEMA_VERSION) {
            return Err(newer_version(&path, found));
        }
        if found == 0 && has_schema {
            return Err(StoreError::NotAStore { path });
        }

        set_checkpoint_on_close(&writer, &path, true)?;
        configure(&writer, &path)?;
        migrate(&mut writer, &path, found)?;
        for suffix in ["-wal", "-shm"] {
            let side = side_file(&path, suffix);
            if side.exists() {
                state_dir::restrict(&side)?;
            }
        }

        let reader = open_connection(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY,
            "open the read connection",
        )?;

        Ok(Self {
            state_dir: state_dir.to_path_buf(),
            path,
            writer: Mutex::new(writer),
            reader: Mutex::new(reader),
            before_commit: BeforeCommitSlot::default(),
            event_retention: None,
        })
    }

    /// The store, keeping the last `keep_last` events of each workspace it
    /// writes, or every event with `None`; see "Retention" in the module
    /// documentation.
    #[must_use]
    pub fn with_event_retention(mut self, keep_last: Option<NonZeroU64>) -> Self {
        self.event_retention = keep_last;
        self
    }

    /// How many events of a workspace a write keeps, or `None` when it keeps
    /// every event.
    pub fn event_retention(&self) -> Option<NonZeroU64> {
        self.event_retention
    }

    /// The state directory the store lives in.
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// The database file.
    pub fn database_path(&self) -> &Path {
        &self.path
    }

    /// The schema version the database records.
    pub fn schema_version(&self) -> Result<i64, StoreError> {
        let reader = self.reader()?;
        recorded_version(&reader).map_err(at(&self.path, "read the schema version"))
    }

    /// The migration steps the database records, by version.
    pub fn applied_migrations(&self) -> Result<Vec<AppliedMigration>, StoreError> {
        let reader = self.reader()?;
        let read = || -> rusqlite::Result<Vec<AppliedMigration>> {
            let mut statement = reader
                .prepare("SELECT version, applied_at FROM schema_migrations ORDER BY version")?;
            statement
                .query_map([], |row| {
                    Ok(AppliedMigration {
                        version: row.get(0)?,
                        applied_at: row.get(1)?,
                    })
                })?
                .collect()
        };
        read().map_err(at(&self.path, "read the applied migrations"))
    }

    /// The names of the tables of the database, sorted, without SQLite's own.
    pub fn table_names(&self) -> Result<Vec<String>, StoreError> {
        let reader = self.reader()?;
        let read = || -> rusqlite::Result<Vec<String>> {
            let mut statement = reader.prepare(
                "SELECT name FROM sqlite_schema \
                 WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )?;
            statement.query_map([], |row| row.get(0))?.collect()
        };
        read().map_err(at(&self.path, "read the table names"))
    }

    /// The journal mode of the database, `wal`.
    pub fn journal_mode(&self) -> Result<String, StoreError> {
        self.writer_pragma("journal_mode")
    }

    /// The `synchronous` setting of the writer connection, as SQLite reads it
    /// back: [`SYNCHRONOUS_FULL`].
    pub fn synchronous(&self) -> Result<i64, StoreError> {
        self.writer_pragma("synchronous")
    }

    /// Whether the writer connection enforces foreign keys.
    pub fn foreign_keys(&self) -> Result<bool, StoreError> {
        self.writer_pragma("foreign_keys")
    }

    /// The busy timeout of the writer connection, in milliseconds.
    pub fn busy_timeout_millis(&self) -> Result<i64, StoreError> {
        self.writer_pragma("busy_timeout")
    }

    /// The `wal_autocheckpoint` setting of the writer connection, in pages.
    pub fn wal_autocheckpoint(&self) -> Result<i64, StoreError> {
        self.writer_pragma("wal_autocheckpoint")
    }

    /// The `journal_size_limit` setting of the writer connection, in bytes.
    pub fn journal_size_limit(&self) -> Result<i64, StoreError> {
        self.writer_pragma("journal_size_limit")
    }

    /// Creates a workspace named `name` and records its
    /// [`EventKind::WorkspaceCreated`] event, sequence number 1.
    ///
    /// Names need not be unique, and the minted ID does not depend on the
    /// name.
    pub fn create_workspace(&self, name: &str) -> Result<Committed<Workspace>, StoreError> {
        check_name(name)?;
        self.write(|transaction, path| insert_workspace(transaction, path, name))
    }

    /// [`Store::create_workspace`] as a keyed write under `key` for the
    /// request `fingerprint`, storing the response `render` makes of what it
    /// committed; see "Keyed writes" in the module documentation.
    pub fn create_workspace_keyed<E: fmt::Display>(
        &self,
        name: &str,
        key: &str,
        fingerprint: &str,
        render: impl FnOnce(&Committed<Workspace>) -> Result<String, E>,
    ) -> Result<KeyedWrite<Workspace>, StoreError> {
        self.write_keyed(
            key,
            fingerprint,
            |transaction, path| {
                check_name(name)?;
                insert_workspace(transaction, path, name)
            },
            |workspace| &workspace.id,
            render,
        )
    }

    /// Renames the workspace `id` to `name`, keeping its ID, and records its
    /// [`EventKind::WorkspaceRenamed`] event; renaming it to the name it has
    /// changes nothing.
    pub fn rename_workspace(
        &self,
        id: &WorkspaceId,
        name: &str,
    ) -> Result<Committed<Workspace>, StoreError> {
        check_name(name)?;
        self.write(|transaction, path| update_workspace_name(transaction, path, id, name))
    }

    /// [`Store::rename_workspace`] as a keyed write under `key` for the
    /// request `fingerprint`, storing the response `render` makes of what it
    /// committed; a rename to the name the workspace has stores its key and
    /// records no event.
    /// See "Keyed writes" in the module documentation.
    pub fn rename_workspace_keyed<E: fmt::Display>(
        &self,
        id: &WorkspaceId,
        name: &str,
        key: &str,
        fingerprint: &str,
        render: impl FnOnce(&Committed<Workspace>) -> Result<String, E>,
    ) -> Result<KeyedWrite<Workspace>, StoreError> {
        self.write_keyed(
            key,
            fingerprint,
            |transaction, path| {
                check_name(name)?;
                update_workspace_name(transaction, path, id, name)
            },
            |workspace| &workspace.id,
            render,
        )
    }

    /// Every workspace, in the order they were created.
    pub fn workspaces(&self) -> Result<Vec<Workspace>, StoreError> {
        self.read(|connection, path| {
            query_rows(
                connection,
                path,
                "read the workspaces",
                &format!("SELECT {WORKSPACE_COLUMNS} FROM workspaces ORDER BY created_at, rowid"),
                [],
                workspace_row,
                workspace_from,
            )
        })
    }

    /// The workspace `id`.
    pub fn workspace(&self, id: &WorkspaceId) -> Result<Workspace, StoreError> {
        self.read(|connection, path| require_workspace(connection, path, id))
    }

    /// Creates an open session in the workspace `workspace_id` and records its
    /// [`EventKind::SessionCreated`] event.
    pub fn create_session(
        &self,
        workspace_id: &WorkspaceId,
    ) -> Result<Committed<Session>, StoreError> {
        self.write(|transaction, path| insert_session(transaction, path, workspace_id))
    }

    /// [`Store::create_session`] as a keyed write under `key` for the request
    /// `fingerprint`, storing the response `render` makes of what it
    /// committed; see "Keyed writes" in the module documentation.
    pub fn create_session_keyed<E: fmt::Display>(
        &self,
        workspace_id: &WorkspaceId,
        key: &str,
        fingerprint: &str,
        render: impl FnOnce(&Committed<Session>) -> Result<String, E>,
    ) -> Result<KeyedWrite<Session>, StoreError> {
        self.write_keyed(
            key,
            fingerprint,
            |transaction, path| insert_session(transaction, path, workspace_id),
            |session| &session.workspace_id,
            render,
        )
    }

    /// Closes the open session `id` and records its
    /// [`EventKind::SessionClosed`] event.
    ///
    /// The session stays recorded as closed, with when it closed; it is
    /// never deleted.
    pub fn close_session(&self, id: &SessionId) -> Result<Committed<Session>, StoreError> {
        self.write(|transaction, path| update_session_closed(transaction, path, id))
    }

    /// [`Store::close_session`] as a keyed write under `key` for the request
    /// `fingerprint`, storing the response `render` makes of what it
    /// committed; a retry returns that response, while a new key for a
    /// closed session fails with [`StoreError::SessionClosed`].
    /// See "Keyed writes" in the module documentation.
    pub fn close_session_keyed<E: fmt::Display>(
        &self,
        id: &SessionId,
        key: &str,
        fingerprint: &str,
        render: impl FnOnce(&Committed<Session>) -> Result<String, E>,
    ) -> Result<KeyedWrite<Session>, StoreError> {
        self.write_keyed(
            key,
            fingerprint,
            |transaction, path| update_session_closed(transaction, path, id),
            |session| &session.workspace_id,
            render,
        )
    }

    /// Every session of the workspace `workspace_id`, open and closed, in the
    /// order they were created.
    pub fn sessions(&self, workspace_id: &WorkspaceId) -> Result<Vec<Session>, StoreError> {
        self.read(|connection, path| {
            require_workspace(connection, path, workspace_id)?;
            list_sessions(connection, path, workspace_id)
        })
    }

    /// The session `id`.
    pub fn session(&self, id: &SessionId) -> Result<Session, StoreError> {
        self.read(|connection, path| require_session(connection, path, id))
    }

    /// Creates a block with `config`, whose variant fixes the block's type
    /// for good, in the open session `session_id` of the workspace
    /// `workspace_id`, and records its [`EventKind::BlockCreated`] event.
    ///
    /// The block starts [`BlockLifecycle::Draft`] at version 1.
    /// A terminal configuration is refused with
    /// [`StoreError::InvalidTerminal`]: a terminal block is recorded with
    /// its process by [`Store::create_terminal_keyed`]; and an Agent
    /// configuration with [`StoreError::InvalidAgent`]: an Agent block is
    /// recorded with its first turn by [`Store::create_agent_keyed`].
    pub fn create_block(
        &self,
        workspace_id: &WorkspaceId,
        session_id: &SessionId,
        config: BlockConfig,
    ) -> Result<Committed<Block>, StoreError> {
        match config {
            BlockConfig::Terminal(_) => {
                return Err(StoreError::InvalidTerminal {
                    reason: "a terminal block is created with its process, as a terminal"
                        .to_owned(),
                });
            }
            BlockConfig::Agent => {
                return Err(StoreError::InvalidAgent {
                    reason: "an Agent block is created with its first message, as an Agent block"
                        .to_owned(),
                });
            }
            BlockConfig::Sql(_) | BlockConfig::Table(_) => {}
        }
        self.write(|transaction, path| {
            require_workspace(transaction, path, workspace_id)?;
            require_open_session(transaction, path, workspace_id, session_id)?;
            let block = insert_block(
                transaction,
                path,
                workspace_id,
                session_id,
                config,
                BlockLifecycle::Draft,
                unix_millis(),
            )?;
            let event = record_block_created(transaction, path, &block, None)?;
            Ok(Committed::one(block, event))
        })
    }

    /// Replaces the configuration of the block `id` with `config`, which must
    /// be of the block's type, advances its version by one and records its
    /// [`EventKind::BlockConfigUpdated`] event; an equal configuration
    /// changes nothing.
    pub fn update_block_config(
        &self,
        id: &BlockId,
        config: BlockConfig,
    ) -> Result<Committed<Block>, StoreError> {
        self.write(|transaction, path| {
            let mut block = require_block(transaction, path, id)?;
            if block.block_type() != config.block_type() {
                return Err(StoreError::BlockTypeFixed {
                    id: id.clone(),
                    stored: block.block_type(),
                    requested: config.block_type(),
                });
            }
            if block.config == config {
                return Ok(Committed::unchanged(block));
            }
            let now = unix_millis();
            let version = advance_block(
                transaction,
                path,
                "UPDATE blocks SET config = ?2, source_id = ?3, artifact_id = ?4, \
                 version = version + 1, updated_at = ?5 WHERE id = ?1 RETURNING version",
                params![
                    id.as_str(),
                    config.to_json(),
                    config.source_id(),
                    config.artifact_id(),
                    now
                ],
            )?;
            let event = record_event(
                transaction,
                path,
                &block.workspace_id,
                EventKind::BlockConfigUpdated,
                id.as_str(),
                json!({ "version": version }),
                now,
            )?;
            block.config = config;
            block.version = version;
            block.updated_at = now;
            Ok(Committed::one(block, event))
        })
    }

    /// Moves the block `id` to the lifecycle state `lifecycle`, advances its
    /// version by one and records its [`EventKind::BlockStateChanged`] event;
    /// the state it is in changes nothing.
    pub fn set_block_state(
        &self,
        id: &BlockId,
        lifecycle: BlockLifecycle,
    ) -> Result<Committed<Block>, StoreError> {
        self.write(|transaction, path| {
            let mut block = require_block(transaction, path, id)?;
            if block.lifecycle == lifecycle {
                return Ok(Committed::unchanged(block));
            }
            let now = unix_millis();
            let version = advance_block(
                transaction,
                path,
                "UPDATE blocks SET lifecycle = ?2, version = version + 1, updated_at = ?3 \
                 WHERE id = ?1 RETURNING version",
                params![id.as_str(), lifecycle.as_str(), now],
            )?;
            let event = record_event(
                transaction,
                path,
                &block.workspace_id,
                EventKind::BlockStateChanged,
                id.as_str(),
                json!({
                    "from": block.lifecycle.as_str(),
                    "to": lifecycle.as_str(),
                    "version": version,
                }),
                now,
            )?;
            block.lifecycle = lifecycle;
            block.version = version;
            block.updated_at = now;
            Ok(Committed::one(block, event))
        })
    }

    /// Every SQL and Table block of the workspace `workspace_id`, in the
    /// order they were created; its terminal blocks are read with
    /// [`Store::terminals`] and its Agent blocks with [`Store::agents`].
    pub fn blocks(&self, workspace_id: &WorkspaceId) -> Result<Vec<Block>, StoreError> {
        self.read(|connection, path| {
            require_workspace(connection, path, workspace_id)?;
            list_blocks(connection, path, workspace_id)
        })
    }

    /// Registers `source` in the workspace `workspace_id` and records its
    /// [`EventKind::SourceRegistered`] event.
    ///
    /// The name must not be empty and must not be taken by another source of
    /// the workspace; sources of other workspaces may share it.
    pub fn register_source(
        &self,
        workspace_id: &WorkspaceId,
        source: &NewSource,
    ) -> Result<Committed<Source>, StoreError> {
        self.write(|transaction, path| insert_source(transaction, path, workspace_id, source))
    }

    /// [`Store::register_source`] as a keyed write under `key` for the
    /// request `fingerprint`, storing the response `render` makes of what it
    /// committed; see "Keyed writes" in the module documentation.
    pub fn register_source_keyed<E: fmt::Display>(
        &self,
        workspace_id: &WorkspaceId,
        source: &NewSource,
        key: &str,
        fingerprint: &str,
        render: impl FnOnce(&Committed<Source>) -> Result<String, E>,
    ) -> Result<KeyedWrite<Source>, StoreError> {
        self.write_keyed(
            key,
            fingerprint,
            |transaction, path| insert_source(transaction, path, workspace_id, source),
            |source| &source.workspace_id,
            render,
        )
    }

    /// Removes the source `id` and records its [`EventKind::SourceRemoved`]
    /// event; the committed record is the source as it was.
    ///
    /// Its row is deleted and its name is free again, while its ID stays in
    /// the ledger and is never minted again.
    pub fn remove_source(&self, id: &SourceId) -> Result<Committed<Source>, StoreError> {
        self.write(|transaction, path| delete_source(transaction, path, id))
    }

    /// [`Store::remove_source`] as a keyed write under `key` for the request
    /// `fingerprint`, storing the response `render` makes of what it
    /// committed; a retry returns that response, while a new key for a
    /// removed source fails with [`StoreError::UnknownSource`].
    /// See "Keyed writes" in the module documentation.
    pub fn remove_source_keyed<E: fmt::Display>(
        &self,
        id: &SourceId,
        key: &str,
        fingerprint: &str,
        render: impl FnOnce(&Committed<Source>) -> Result<String, E>,
    ) -> Result<KeyedWrite<Source>, StoreError> {
        self.write_keyed(
            key,
            fingerprint,
            |transaction, path| delete_source(transaction, path, id),
            |source| &source.workspace_id,
            render,
        )
    }

    /// Records the [`EventKind::SourceDiscovered`] event of a discovery run
    /// on the source `id`, with what it recorded; the source itself is left
    /// as it is.
    pub fn record_source_discovery(
        &self,
        id: &SourceId,
        discovery: SourceDiscovery,
    ) -> Result<Committed<Source>, StoreError> {
        self.write(|transaction, path| insert_discovery(transaction, path, id, discovery))
    }

    /// [`Store::record_source_discovery`] as a keyed write under `key` for
    /// the request `fingerprint`, storing the response `render` makes of what
    /// it committed; see "Keyed writes" in the module documentation.
    pub fn record_source_discovery_keyed<E: fmt::Display>(
        &self,
        id: &SourceId,
        discovery: SourceDiscovery,
        key: &str,
        fingerprint: &str,
        render: impl FnOnce(&Committed<Source>) -> Result<String, E>,
    ) -> Result<KeyedWrite<Source>, StoreError> {
        self.write_keyed(
            key,
            fingerprint,
            |transaction, path| insert_discovery(transaction, path, id, discovery),
            |source| &source.workspace_id,
            render,
        )
    }

    /// Every source of the workspace `workspace_id`, in the order they were
    /// registered.
    pub fn sources(&self, workspace_id: &WorkspaceId) -> Result<Vec<Source>, StoreError> {
        self.read(|connection, path| {
            require_workspace(connection, path, workspace_id)?;
            list_sources(connection, path, workspace_id)
        })
    }

    /// The source `id`.
    pub fn source(&self, id: &SourceId) -> Result<Source, StoreError> {
        self.read(|connection, path| require_source(connection, path, id))
    }

    /// The query policy set for the workspace `workspace_id`, or `None` when
    /// it has none and runs under the default policy; see "Query policies"
    /// in the module documentation.
    pub fn query_policy(
        &self,
        workspace_id: &WorkspaceId,
    ) -> Result<Option<QueryPolicy>, StoreError> {
        self.read(|connection, path| {
            require_workspace(connection, path, workspace_id)?;
            read_query_policy(connection, path, workspace_id)
        })
    }

    /// Sets the query policy of the workspace `workspace_id` to `policy`,
    /// replacing the one it had; see "Query policies" in the module
    /// documentation.
    ///
    /// A policy outside its bounds is refused with
    /// [`StoreError::InvalidQueryPolicy`], and one that allows a source of
    /// another workspace or an unknown one with [`StoreError::UnknownSource`].
    pub fn set_query_policy(
        &self,
        workspace_id: &WorkspaceId,
        policy: &QueryPolicy,
    ) -> Result<(), StoreError> {
        policy
            .check()
            .map_err(|reason| StoreError::InvalidQueryPolicy { reason })?;
        let limit = |value: u64| {
            i64::try_from(value).map_err(|_| StoreError::InvalidQueryPolicy {
                reason: format!("the query policy limit {value} is too large to keep"),
            })
        };
        let max_rows = limit(policy.max_rows)?;
        let max_result_bytes = limit(policy.max_result_bytes)?;
        let statement_timeout_ms = limit(policy.statement_timeout_ms)?;
        let allowed = policy.allowed_source_ids.as_ref().map(|ids| {
            Value::from(
                ids.iter()
                    .map(|id| Value::from(id.as_str()))
                    .collect::<Vec<_>>(),
            )
            .to_string()
        });
        self.write_unsequenced(|transaction, path| {
            require_workspace(transaction, path, workspace_id)?;
            for id in policy.allowed_source_ids.iter().flatten() {
                let source = require_source(transaction, path, id)?;
                if source.workspace_id != *workspace_id {
                    // A source of another workspace is not told apart from
                    // an unknown one.
                    return Err(StoreError::UnknownSource { id: id.clone() });
                }
            }
            transaction
                .execute(
                    "INSERT INTO workspace_query_policies (workspace_id, max_rows, \
                     max_result_bytes, statement_timeout_ms, allowed_source_ids, updated_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                     ON CONFLICT (workspace_id) DO UPDATE SET max_rows = excluded.max_rows, \
                     max_result_bytes = excluded.max_result_bytes, \
                     statement_timeout_ms = excluded.statement_timeout_ms, \
                     allowed_source_ids = excluded.allowed_source_ids, \
                     updated_at = excluded.updated_at",
                    params![
                        workspace_id.as_str(),
                        max_rows,
                        max_result_bytes,
                        statement_timeout_ms,
                        allowed,
                        unix_millis()
                    ],
                )
                .map_err(at(path, "record the query policy"))?;
            Ok(())
        })
    }

    /// Removes the query policy of the workspace `workspace_id`, so it runs
    /// under the default policy again, and answers whether it had one; see
    /// "Query policies" in the module documentation.
    pub fn reset_query_policy(&self, workspace_id: &WorkspaceId) -> Result<bool, StoreError> {
        self.write_unsequenced(|transaction, path| {
            require_workspace(transaction, path, workspace_id)?;
            let removed = transaction
                .execute(
                    "DELETE FROM workspace_query_policies WHERE workspace_id = ?1",
                    [workspace_id.as_str()],
                )
                .map_err(at(path, "remove the query policy"))?;
            Ok(removed > 0)
        })
    }

    /// The response a keyed write stored under `key` for the request
    /// `fingerprint`, or `None` when no write stored the key.
    ///
    /// A key stored with another fingerprint fails with
    /// [`StoreError::IdempotencyKeyReused`], as the keyed write would.
    /// It reads without writing, so an operation can check its key before
    /// it does work outside the store; the keyed write it then makes checks
    /// the key again.
    pub fn keyed_response(
        &self,
        key: &str,
        fingerprint: &str,
    ) -> Result<Option<String>, StoreError> {
        self.read(|connection, path| stored_response(connection, path, key, fingerprint))
    }

    /// The workspace `workspace_id` with its sessions, blocks, its terminal
    /// and Agent blocks among them, sources, queries and artifacts, read in
    /// one read transaction; its `last_seq` is the sequence number the
    /// snapshot reflects.
    pub fn snapshot(&self, workspace_id: &WorkspaceId) -> Result<Snapshot, StoreError> {
        self.read(|connection, path| {
            Ok(Snapshot {
                workspace: require_workspace(connection, path, workspace_id)?,
                sessions: list_sessions(connection, path, workspace_id)?,
                blocks: terminals::list_all_blocks(connection, path, workspace_id)?,
                sources: list_sources(connection, path, workspace_id)?,
                queries: queries::list_queries(connection, path, workspace_id)?,
                artifacts: queries::list_artifacts(connection, path, Some(workspace_id))?,
            })
        })
    }

    /// The events of the workspace `workspace_id` with a sequence number
    /// above `after`, in order, at most `limit` of them, with the oldest
    /// retained and the latest sequence number, read in one read
    /// transaction.
    ///
    /// When retention deleted an event right after `after`, the answer is
    /// [`EventsAfter::TooOld`] instead, never a range with a gap.
    /// A cursor at or above the latest sequence number yields no event.
    pub fn events_after(
        &self,
        workspace_id: &WorkspaceId,
        after: u64,
        limit: usize,
    ) -> Result<EventsAfter, StoreError> {
        self.read(|connection, path| {
            let latest = require_workspace(connection, path, workspace_id)?.last_seq;
            let oldest: Option<i64> = connection
                .query_row(
                    "SELECT min(seq) FROM events WHERE workspace_id = ?1",
                    [workspace_id.as_str()],
                    |row| row.get(0),
                )
                .map_err(at(path, "read the oldest retained event"))?;
            let first_retained = match oldest {
                Some(seq) => stored_count(path, "an event sequence number", seq)?,
                None => latest.saturating_add(1),
            };
            if after.saturating_add(1) < first_retained {
                return Ok(EventsAfter::TooOld {
                    after,
                    first_retained,
                    latest,
                });
            }
            let events = query_rows(
                connection,
                path,
                "read the events",
                &format!(
                    "SELECT {EVENT_COLUMNS} FROM events \
                     WHERE workspace_id = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3"
                ),
                params![
                    workspace_id.as_str(),
                    i64::try_from(after).unwrap_or(i64::MAX),
                    i64::try_from(limit).unwrap_or(i64::MAX)
                ],
                event_row,
                event_from,
            )?;
            Ok(EventsAfter::Events {
                events,
                first_retained,
                latest,
            })
        })
    }

    /// The SQL or Table block `id`; a terminal block is read with
    /// [`Store::terminal`] and an Agent block with [`Store::agent`].
    pub fn block(&self, id: &BlockId) -> Result<Block, StoreError> {
        self.read(|connection, path| require_block(connection, path, id))
    }

    /// Every event of the workspace `workspace_id`, by sequence number.
    pub fn events(&self, workspace_id: &WorkspaceId) -> Result<Vec<Event>, StoreError> {
        self.read(|connection, path| {
            require_workspace(connection, path, workspace_id)?;
            query_rows(
                connection,
                path,
                "read the events",
                &format!("SELECT {EVENT_COLUMNS} FROM events WHERE workspace_id = ?1 ORDER BY seq"),
                [workspace_id.as_str()],
                event_row,
                event_from,
            )
        })
    }

    /// Writes a consistent copy of the store to the new file `destination`,
    /// with mode 0600, while the store stays in use.
    ///
    /// The destination is created with mode 0600 before anything is written
    /// to it; an existing empty file is narrowed to 0600 and used, and an
    /// existing file with content is refused with
    /// [`StoreError::BackupExists`] and left as it was.
    /// The copy holds every write committed before it started and none
    /// committed after; a failed copy is removed.
    /// The copy is a store database: placed as [`DATABASE_FILE`] in a state
    /// directory, it opens with [`Store::open`].
    pub fn backup(&self, destination: &Path) -> Result<(), StoreError> {
        let backup_error = |action, source| StoreError::Backup {
            action,
            path: destination.to_path_buf(),
            source,
        };
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(state_dir::FILE_MODE)
            .open(destination)
            .map_err(|source| backup_error("create", source))?;
        let length = file
            .metadata()
            .map_err(|source| backup_error("check", source))?
            .len();
        if length > 0 {
            return Err(StoreError::BackupExists {
                path: destination.to_path_buf(),
            });
        }
        state_dir::restrict(destination)?;
        drop(file);

        if let Err(error) = self.vacuum_into(destination) {
            // The copy is incomplete; a backup that failed leaves no file
            // that could be taken for one.
            if let Err(source) = fs::remove_file(destination) {
                return Err(backup_error("remove the failed", source));
            }
            return Err(error);
        }
        File::open(destination)
            .and_then(|file| file.sync_all())
            .map_err(|source| backup_error("sync", source))
    }

    /// Every artifact the store database file `database` records, such as
    /// the copy [`Store::backup`] wrote, in the order they were recorded.
    ///
    /// It reads the file from a read-only connection of its own and changes
    /// nothing in it or next to it; it does not migrate it.
    /// A file that is not a store is refused with [`StoreError::NotAStore`],
    /// and one of a newer schema version with [`StoreError::NewerVersion`].
    pub fn recorded_artifacts(database: &Path) -> Result<Vec<Artifact>, StoreError> {
        let mut connection = open_connection(
            database,
            OpenFlags::SQLITE_OPEN_READ_ONLY,
            "open the database read-only",
        )?;
        let transaction = connection
            .transaction()
            .map_err(at(database, "begin a read"))?;
        let found =
            recorded_version(&transaction).map_err(at(database, "read the schema version"))?;
        if found == 0 {
            return Err(StoreError::NotAStore {
                path: database.to_path_buf(),
            });
        }
        if found > i64::from(SCHEMA_VERSION) {
            return Err(newer_version(database, found));
        }
        queries::list_recorded_artifacts(&transaction, database, found)
    }

    /// Sets, or clears with `None`, the [`BeforeCommit`] check every write
    /// runs after its event is inserted and before it commits.
    ///
    /// For tests only: it lets them fail a write at its last moment.
    #[doc(hidden)]
    pub fn set_before_commit(&self, check: Option<BeforeCommit>) -> Result<(), StoreError> {
        *self.before_commit.0.lock().map_err(|_| self.poisoned())? = check;
        Ok(())
    }

    /// Runs `change` in one immediate transaction of the writer connection
    /// and commits it when it recorded an event; see "Writes" in the module
    /// documentation.
    fn write<T>(
        &self,
        change: impl FnOnce(&Transaction<'_>, &Path) -> Result<Committed<T>, StoreError>,
    ) -> Result<Committed<T>, StoreError> {
        self.transact(|transaction, path| {
            let committed = change(transaction, path)?;
            let written = committed
                .event
                .as_ref()
                .map(|event| event.workspace_id.clone());
            Ok((committed, written))
        })
    }

    /// Runs `change` as a keyed write under `key` for the request
    /// `fingerprint`, storing the response `render` makes of what it
    /// committed at the sequence position of the workspace `workspace_of`
    /// names; see "Keyed writes" in the module documentation.
    fn write_keyed<T, E: fmt::Display>(
        &self,
        key: &str,
        fingerprint: &str,
        change: impl FnOnce(&Transaction<'_>, &Path) -> Result<Committed<T>, StoreError>,
        workspace_of: impl FnOnce(&T) -> &WorkspaceId,
        render: impl FnOnce(&Committed<T>) -> Result<String, E>,
    ) -> Result<KeyedWrite<T>, StoreError> {
        self.transact(|transaction, path| {
            if let Some(response) = stored_response(transaction, path, key, fingerprint)? {
                return Ok((KeyedWrite::Replayed { response }, None));
            }
            let committed = change(transaction, path)?;
            let response =
                render(&committed).map_err(|reason| StoreError::ResponseNotRendered {
                    path: path.to_path_buf(),
                    reason: reason.to_string(),
                })?;
            let workspace_id = workspace_of(&committed.record).clone();
            transaction
                .execute(
                    "INSERT INTO idempotency_keys \
                     (key, fingerprint, response, workspace_id, seq, created_at) \
                     VALUES (?1, ?2, ?3, ?4, (SELECT last_seq FROM workspaces WHERE id = ?4), ?5)",
                    params![
                        key,
                        fingerprint,
                        response,
                        workspace_id.as_str(),
                        unix_millis()
                    ],
                )
                .map_err(at(path, "record the idempotency key"))?;
            Ok((
                KeyedWrite::Applied {
                    committed,
                    response,
                },
                Some(workspace_id),
            ))
        })
    }

    /// Runs `body` in one immediate transaction of the writer connection.
    ///
    /// When `body` names the workspace it wrote, the transaction applies the
    /// event retention to that workspace, runs the [`BeforeCommit`] check
    /// and commits; when it names none, nothing changed and the transaction
    /// rolls back.
    fn transact<R>(
        &self,
        body: impl FnOnce(&Transaction<'_>, &Path) -> Result<(R, Option<WorkspaceId>), StoreError>,
    ) -> Result<R, StoreError> {
        self.immediate(|transaction, path| {
            let (result, written) = body(transaction, path)?;
            let Some(workspace_id) = written else {
                // Nothing changed: the transaction rolls back.
                return Ok((result, false));
            };
            if let Some(keep_last) = self.event_retention {
                prune_events(transaction, path, &workspace_id, keep_last)?;
            }
            Ok((result, true))
        })
    }

    /// Runs `change` in one immediate transaction of the writer connection
    /// and commits it when it succeeds, for a write that belongs to no
    /// workspace and records no event; see "Devices" in the module
    /// documentation.
    ///
    /// The [`BeforeCommit`] check runs before the commit, as for every
    /// write.
    fn write_unsequenced<R>(
        &self,
        change: impl FnOnce(&Transaction<'_>, &Path) -> Result<R, StoreError>,
    ) -> Result<R, StoreError> {
        self.immediate(|transaction, path| Ok((change(transaction, path)?, true)))
    }

    /// Runs `body` in one immediate transaction of the writer connection;
    /// when `body` answers `true`, the transaction runs the [`BeforeCommit`]
    /// check and commits, and when it answers `false`, it rolls back.
    fn immediate<R>(
        &self,
        body: impl FnOnce(&Transaction<'_>, &Path) -> Result<(R, bool), StoreError>,
    ) -> Result<R, StoreError> {
        let mut writer = self.writer()?;
        // A checkpoint attempt after the previous write may have left the
        // busy timeout unset.
        writer
            .busy_timeout(BUSY_TIMEOUT)
            .map_err(at(&self.path, "set the busy timeout"))?;
        let transaction = writer
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(at(&self.path, "begin a write"))?;
        let (result, commit) = body(&transaction, &self.path)?;
        if !commit {
            // The transaction rolls back when dropped.
            return Ok(result);
        }
        {
            let mut check = self.before_commit.0.lock().map_err(|_| self.poisoned())?;
            if let Some(check) = check.as_mut() {
                check(&transaction).map_err(|reason| StoreError::RolledBack {
                    path: self.path.clone(),
                    reason,
                })?;
            }
        }
        transaction
            .commit()
            .map_err(at(&self.path, "commit a write"))?;
        truncate_large_wal(&writer, &self.path);
        Ok(result)
    }

    /// Runs `read` in one read transaction of the read-only connection.
    fn read<T>(
        &self,
        read: impl FnOnce(&Connection, &Path) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let mut reader = self.reader()?;
        let transaction = reader
            .transaction()
            .map_err(at(&self.path, "begin a read"))?;
        read(&transaction, &self.path)
    }

    /// `VACUUM INTO destination` from a read-only connection of its own.
    fn vacuum_into(&self, destination: &Path) -> Result<(), StoreError> {
        let target = destination.to_str().ok_or_else(|| StoreError::Backup {
            action: "name",
            path: destination.to_path_buf(),
            source: io::Error::new(io::ErrorKind::InvalidInput, "the path is not UTF-8"),
        })?;
        open_connection(
            &self.path,
            OpenFlags::SQLITE_OPEN_READ_ONLY,
            "open the backup connection",
        )?
        .execute("VACUUM INTO ?1", [target])
        .map_err(at(&self.path, "copy the database into the backup"))?;
        Ok(())
    }

    fn writer_pragma<T: rusqlite::types::FromSql>(&self, name: &str) -> Result<T, StoreError> {
        let writer = self.writer()?;
        writer
            .pragma_query_value(None, name, |row| row.get(0))
            .map_err(|source| sqlite_error(&self.path, format!("read PRAGMA {name}"), source))
    }

    fn writer(&self) -> Result<MutexGuard<'_, Connection>, StoreError> {
        self.writer.lock().map_err(|_| self.poisoned())
    }

    fn reader(&self) -> Result<MutexGuard<'_, Connection>, StoreError> {
        self.reader.lock().map_err(|_| self.poisoned())
    }

    fn poisoned(&self) -> StoreError {
        StoreError::Poisoned {
            path: self.path.clone(),
        }
    }
}

/// Opens the database `path` with `flags`, for use by one thread at a time,
/// and sets the busy timeout to [`BUSY_TIMEOUT`].
fn open_connection(path: &Path, flags: OpenFlags, action: &str) -> Result<Connection, StoreError> {
    let connection = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .map_err(at(path, action))?;
    connection
        .busy_timeout(BUSY_TIMEOUT)
        .map_err(at(path, "set the busy timeout"))?;
    Ok(connection)
}

/// Lets SQLite checkpoint the WAL when `connection` closes as the last one,
/// or not.
fn set_checkpoint_on_close(
    connection: &Connection,
    path: &Path,
    enabled: bool,
) -> Result<(), StoreError> {
    connection
        .set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, !enabled)
        .map(drop)
        .map_err(at(path, "set the checkpoint on close"))
}

/// Sets every connection setting of the writer, after the version check.
///
/// Switching a new database to WAL takes its exclusive lock, and SQLite
/// fails the switch as busy at once, without its busy handler, when another
/// process switches it at the same moment; the switch is tried again until
/// [`BUSY_TIMEOUT`] passes, so processes that open a new store together all
/// open it.
fn configure(connection: &Connection, path: &Path) -> Result<(), StoreError> {
    let deadline = Instant::now() + BUSY_TIMEOUT;
    let mode: String = loop {
        match connection.pragma_update_and_check(None, "journal_mode", "wal", |row| row.get(0)) {
            Err(rusqlite::Error::SqliteFailure(error, _))
                if error.code == rusqlite::ErrorCode::DatabaseBusy && Instant::now() < deadline =>
            {
                thread::sleep(WAL_SWITCH_RETRY);
            }
            switched => break switched.map_err(at(path, "set WAL mode"))?,
        }
    };
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(StoreError::JournalMode {
            path: path.to_path_buf(),
            mode,
        });
    }
    connection
        .pragma_update(None, "synchronous", "FULL")
        .map_err(at(path, "set synchronous to FULL"))?;
    connection
        .pragma_update(None, "foreign_keys", true)
        .map_err(at(path, "enable foreign keys"))?;
    connection
        .pragma_update(None, "wal_autocheckpoint", WAL_AUTOCHECKPOINT_PAGES)
        .map_err(at(path, "set the WAL autocheckpoint"))?;
    connection
        .pragma_update(None, "journal_size_limit", JOURNAL_SIZE_LIMIT_BYTES)
        .map_err(at(path, "set the journal size limit"))?;
    Ok(())
}

/// Applies every step above `found`, each in its own immediate transaction
/// that reads the version again, so a step another connection applied in
/// the meantime is skipped.
fn migrate(connection: &mut Connection, path: &Path, found: i64) -> Result<(), StoreError> {
    for step in MIGRATIONS
        .iter()
        .filter(|step| i64::from(step.version) > found)
    {
        let action = |what: &str| format!("{what} migration {}", step.version);
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error(path, action("begin"), source))?;
        let current =
            recorded_version(&transaction).map_err(at(path, "read the schema version"))?;
        if current > i64::from(SCHEMA_VERSION) {
            return Err(newer_version(path, current));
        }
        if current >= i64::from(step.version) {
            continue;
        }
        transaction
            .execute_batch(step.sql)
            .map_err(|source| sqlite_error(path, action("apply"), source))?;
        transaction
            .execute(
                "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
                params![step.version, unix_millis()],
            )
            .map_err(|source| sqlite_error(path, action("record"), source))?;
        transaction
            .commit()
            .map_err(|source| sqlite_error(path, action("commit"), source))?;
    }
    Ok(())
}

/// The highest version in `schema_migrations`, or 0 when the table does not
/// exist or is empty.
fn recorded_version(connection: &Connection) -> rusqlite::Result<i64> {
    let has_table: bool = connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema \
         WHERE type = 'table' AND name = 'schema_migrations')",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        return Ok(0);
    }
    connection.query_row(
        "SELECT coalesce(max(version), 0) FROM schema_migrations",
        [],
        |row| row.get(0),
    )
}

/// The current time in Unix milliseconds, or 0 for a clock before 1970.
fn unix_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
        })
}

fn newer_version(path: &Path, found: i64) -> StoreError {
    StoreError::NewerVersion {
        path: path.to_path_buf(),
        found,
        supported: SCHEMA_VERSION,
    }
}

fn sqlite_error(path: &Path, action: impl Into<String>, source: rusqlite::Error) -> StoreError {
    StoreError::Sqlite {
        action: action.into(),
        path: path.to_path_buf(),
        source,
    }
}

/// `action` failed in SQLite, as a [`StoreError::Sqlite`].
fn at<'a>(path: &'a Path, action: &'a str) -> impl FnOnce(rusqlite::Error) -> StoreError + 'a {
    move |source| sqlite_error(path, action, source)
}

/// The file SQLite keeps beside the database `path` with `suffix`, such as
/// `-wal`.
fn side_file(path: &Path, suffix: &str) -> PathBuf {
    let mut side = path.as_os_str().to_owned();
    side.push(suffix);
    PathBuf::from(side)
}

/// Attempts a `wal_checkpoint(TRUNCATE)` when the WAL file of the database
/// `path` is larger than [`WAL_TRUNCATE_THRESHOLD_BYTES`], without waiting
/// for a reader or another writer.
///
/// The write before it is committed, so nothing here can fail it: an attempt
/// that cannot run now, or that fails, is made again after a later write.
fn truncate_large_wal(connection: &Connection, path: &Path) {
    let size = fs::metadata(side_file(path, "-wal")).map_or(0, |metadata| metadata.len());
    if size <= WAL_TRUNCATE_THRESHOLD_BYTES {
        return;
    }
    if connection.busy_timeout(Duration::ZERO).is_ok() {
        let _busy = connection.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            row.get::<_, i64>(0)
        });
    }
    // The next write sets the timeout again before it begins, should this
    // fail.
    let _restored = connection.busy_timeout(BUSY_TIMEOUT);
}

/// The response stored under `key` for the request `fingerprint`, `None`
/// for an unknown key, or [`StoreError::IdempotencyKeyReused`] for a key
/// stored with another fingerprint.
fn stored_response(
    connection: &Connection,
    path: &Path,
    key: &str,
    fingerprint: &str,
) -> Result<Option<String>, StoreError> {
    let stored: Option<(String, String)> = connection
        .query_row(
            "SELECT fingerprint, response FROM idempotency_keys WHERE key = ?1",
            [key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(at(path, "read the idempotency key"))?;
    match stored {
        Some((stored_fingerprint, _)) if stored_fingerprint != fingerprint => {
            Err(StoreError::IdempotencyKeyReused {
                key: key.to_owned(),
            })
        }
        Some((_, response)) => Ok(Some(response)),
        None => Ok(None),
    }
}

/// Refuses an empty or blank workspace name.
fn check_name(name: &str) -> Result<(), StoreError> {
    if name.trim().is_empty() {
        return Err(StoreError::EmptyName);
    }
    Ok(())
}

/// Inserts a workspace named `name` and its [`EventKind::WorkspaceCreated`]
/// event.
fn insert_workspace(
    transaction: &Connection,
    path: &Path,
    name: &str,
) -> Result<Committed<Workspace>, StoreError> {
    let now = unix_millis();
    let id: WorkspaceId = mint(transaction, path, IdKind::Workspace, now)?;
    transaction
        .execute(
            "INSERT INTO workspaces (id, name, created_at, updated_at, last_seq) \
             VALUES (?1, ?2, ?3, ?3, 0)",
            params![id.as_str(), name, now],
        )
        .map_err(at(path, "insert the workspace"))?;
    let event = record_event(
        transaction,
        path,
        &id,
        EventKind::WorkspaceCreated,
        id.as_str(),
        json!({ "name": name }),
        now,
    )?;
    Ok(Committed::one(
        Workspace {
            id,
            name: name.to_owned(),
            created_at: now,
            updated_at: now,
            last_seq: event.seq,
        },
        event,
    ))
}

/// Renames the workspace `id` to `name` and inserts its
/// [`EventKind::WorkspaceRenamed`] event, or changes nothing when it has
/// that name.
fn update_workspace_name(
    transaction: &Connection,
    path: &Path,
    id: &WorkspaceId,
    name: &str,
) -> Result<Committed<Workspace>, StoreError> {
    let mut workspace = require_workspace(transaction, path, id)?;
    if workspace.name == name {
        return Ok(Committed::unchanged(workspace));
    }
    let now = unix_millis();
    transaction
        .execute(
            "UPDATE workspaces SET name = ?2, updated_at = ?3 WHERE id = ?1",
            params![id.as_str(), name, now],
        )
        .map_err(at(path, "rename the workspace"))?;
    let event = record_event(
        transaction,
        path,
        id,
        EventKind::WorkspaceRenamed,
        id.as_str(),
        json!({ "from": workspace.name, "to": name }),
        now,
    )?;
    workspace.name = name.to_owned();
    workspace.updated_at = now;
    workspace.last_seq = event.seq;
    Ok(Committed::one(workspace, event))
}

/// Inserts an open session of the workspace `workspace_id` and its
/// [`EventKind::SessionCreated`] event.
fn insert_session(
    transaction: &Connection,
    path: &Path,
    workspace_id: &WorkspaceId,
) -> Result<Committed<Session>, StoreError> {
    require_workspace(transaction, path, workspace_id)?;
    let now = unix_millis();
    let id: SessionId = mint(transaction, path, IdKind::Session, now)?;
    transaction
        .execute(
            "INSERT INTO sessions (id, workspace_id, state, created_at, closed_at) \
             VALUES (?1, ?2, ?3, ?4, NULL)",
            params![
                id.as_str(),
                workspace_id.as_str(),
                SessionState::Open.as_str(),
                now
            ],
        )
        .map_err(at(path, "insert the session"))?;
    let event = record_event(
        transaction,
        path,
        workspace_id,
        EventKind::SessionCreated,
        id.as_str(),
        json!({}),
        now,
    )?;
    Ok(Committed::one(
        Session {
            id,
            workspace_id: workspace_id.clone(),
            state: SessionState::Open,
            created_at: now,
            closed_at: None,
        },
        event,
    ))
}

/// Closes the open session `id` and inserts its [`EventKind::SessionClosed`]
/// event.
fn update_session_closed(
    transaction: &Connection,
    path: &Path,
    id: &SessionId,
) -> Result<Committed<Session>, StoreError> {
    let mut session = require_session(transaction, path, id)?;
    if session.state == SessionState::Closed {
        return Err(StoreError::SessionClosed { id: id.clone() });
    }
    let now = unix_millis();
    transaction
        .execute(
            "UPDATE sessions SET state = ?2, closed_at = ?3 WHERE id = ?1",
            params![id.as_str(), SessionState::Closed.as_str(), now],
        )
        .map_err(at(path, "close the session"))?;
    let event = record_event(
        transaction,
        path,
        &session.workspace_id,
        EventKind::SessionClosed,
        id.as_str(),
        json!({}),
        now,
    )?;
    session.state = SessionState::Closed;
    session.closed_at = Some(now);
    Ok(Committed::one(session, event))
}

/// Inserts `source` into the workspace `workspace_id` and its
/// [`EventKind::SourceRegistered`] event, refusing an empty name and a name
/// another source of the workspace has.
fn insert_source(
    transaction: &Connection,
    path: &Path,
    workspace_id: &WorkspaceId,
    source: &NewSource,
) -> Result<Committed<Source>, StoreError> {
    if source.name.trim().is_empty() {
        return Err(StoreError::EmptySourceName);
    }
    require_workspace(transaction, path, workspace_id)?;
    let taken: bool = transaction
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sources WHERE workspace_id = ?1 AND name = ?2)",
            params![workspace_id.as_str(), source.name],
            |row| row.get(0),
        )
        .map_err(at(path, "read the source names"))?;
    if taken {
        return Err(StoreError::SourceNameTaken {
            workspace: workspace_id.clone(),
            name: source.name.clone(),
        });
    }
    let now = unix_millis();
    let id: SourceId = mint(transaction, path, IdKind::Source, now)?;
    transaction
        .execute(
            "INSERT INTO sources (id, workspace_id, name, kind, location, credential, \
             created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            params![
                id.as_str(),
                workspace_id.as_str(),
                source.name,
                source.kind.as_str(),
                source.location,
                source.credential.as_ref().map(Value::to_string),
                now
            ],
        )
        .map_err(at(path, "insert the source"))?;
    let event = record_event(
        transaction,
        path,
        workspace_id,
        EventKind::SourceRegistered,
        id.as_str(),
        json!({ "name": source.name, "kind": source.kind.as_str() }),
        now,
    )?;
    Ok(Committed::one(
        Source {
            id,
            workspace_id: workspace_id.clone(),
            name: source.name.clone(),
            kind: source.kind,
            location: source.location.clone(),
            credential: source.credential.clone(),
            created_at: now,
            updated_at: now,
        },
        event,
    ))
}

/// Deletes the source `id` and inserts its [`EventKind::SourceRemoved`]
/// event.
fn delete_source(
    transaction: &Connection,
    path: &Path,
    id: &SourceId,
) -> Result<Committed<Source>, StoreError> {
    let source = require_source(transaction, path, id)?;
    transaction
        .execute("DELETE FROM sources WHERE id = ?1", [id.as_str()])
        .map_err(at(path, "delete the source"))?;
    let event = record_event(
        transaction,
        path,
        &source.workspace_id,
        EventKind::SourceRemoved,
        id.as_str(),
        json!({ "name": source.name, "kind": source.kind.as_str() }),
        unix_millis(),
    )?;
    Ok(Committed::one(source, event))
}

/// Inserts the [`EventKind::SourceDiscovered`] event of a discovery run on
/// the source `id`, leaving the source as it is.
fn insert_discovery(
    transaction: &Connection,
    path: &Path,
    id: &SourceId,
    discovery: SourceDiscovery,
) -> Result<Committed<Source>, StoreError> {
    let source = require_source(transaction, path, id)?;
    let event = record_event(
        transaction,
        path,
        &source.workspace_id,
        EventKind::SourceDiscovered,
        id.as_str(),
        json!({
            "revision": discovery.revision,
            "tables": discovery.tables,
            "relationships": discovery.relationships,
        }),
        unix_millis(),
    )?;
    Ok(Committed::one(source, event))
}

/// Deletes the events of the workspace `workspace_id` other than its last
/// `keep_last`, and its idempotency keys at or below the same position; see
/// "Retention" in the module documentation.
fn prune_events(
    transaction: &Connection,
    path: &Path,
    workspace_id: &WorkspaceId,
    keep_last: NonZeroU64,
) -> Result<(), StoreError> {
    let keep_last = i64::try_from(keep_last.get()).unwrap_or(i64::MAX);
    for (table, action) in [
        ("events", "delete the events past retention"),
        (
            "idempotency_keys",
            "delete the idempotency keys past retention",
        ),
    ] {
        transaction
            .execute(
                &format!(
                    "DELETE FROM {table} WHERE workspace_id = ?1 \
                     AND seq <= (SELECT last_seq FROM workspaces WHERE id = ?1) - ?2"
                ),
                params![workspace_id.as_str(), keep_last],
            )
            .map_err(at(path, action))?;
    }
    Ok(())
}

/// The session `session_id`, which must be open and belong to the workspace
/// `workspace_id`.
fn require_open_session(
    transaction: &Connection,
    path: &Path,
    workspace_id: &WorkspaceId,
    session_id: &SessionId,
) -> Result<Session, StoreError> {
    let session = require_session(transaction, path, session_id)?;
    if session.workspace_id != *workspace_id {
        return Err(StoreError::SessionInOtherWorkspace {
            session: session.id,
            workspace: workspace_id.clone(),
            actual: session.workspace_id,
        });
    }
    if session.state == SessionState::Closed {
        return Err(StoreError::SessionClosed { id: session.id });
    }
    Ok(session)
}

/// Inserts a block with `config` in `lifecycle` at version 1 into the
/// session `session_id` of the workspace `workspace_id`, without its event.
fn insert_block(
    transaction: &Connection,
    path: &Path,
    workspace_id: &WorkspaceId,
    session_id: &SessionId,
    config: BlockConfig,
    lifecycle: BlockLifecycle,
    now: i64,
) -> Result<Block, StoreError> {
    let id: BlockId = mint(transaction, path, IdKind::Block, now)?;
    transaction
        .execute(
            "INSERT INTO blocks (id, workspace_id, session_id, block_type, lifecycle, \
             version, config, source_id, artifact_id, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?7, ?8, ?9, ?9)",
            params![
                id.as_str(),
                workspace_id.as_str(),
                session_id.as_str(),
                config.block_type().as_str(),
                lifecycle.as_str(),
                config.to_json(),
                config.source_id(),
                config.artifact_id(),
                now
            ],
        )
        .map_err(at(path, "insert the block"))?;
    Ok(Block {
        id,
        workspace_id: workspace_id.clone(),
        session_id: session_id.clone(),
        config,
        lifecycle,
        version: 1,
        created_at: now,
        updated_at: now,
    })
}

/// Inserts the [`EventKind::BlockCreated`] event of the new `block`, with
/// the `attribution` of the agent query it belongs to, if any.
fn record_block_created(
    transaction: &Connection,
    path: &Path,
    block: &Block,
    attribution: Option<&Value>,
) -> Result<Event, StoreError> {
    record_event(
        transaction,
        path,
        &block.workspace_id,
        EventKind::BlockCreated,
        block.id.as_str(),
        attributed(
            json!({
                "session_id": block.session_id.as_str(),
                "block_type": block.block_type().as_str(),
                "lifecycle": block.lifecycle.as_str(),
                "version": block.version,
            }),
            attribution,
        ),
        block.created_at,
    )
}

/// `payload` with the field `attribution` set to `attribution` when one is
/// given, for an event of an agent query, and as it is otherwise, so the
/// events of every other request do not have the field.
fn attributed(mut payload: Value, attribution: Option<&Value>) -> Value {
    if let (Some(attribution), Some(object)) = (attribution, payload.as_object_mut()) {
        object.insert("attribution".to_owned(), attribution.clone());
    }
    payload
}

/// Every session of the workspace `workspace_id`, in the order they were
/// created.
fn list_sessions(
    connection: &Connection,
    path: &Path,
    workspace_id: &WorkspaceId,
) -> Result<Vec<Session>, StoreError> {
    query_rows(
        connection,
        path,
        "read the sessions",
        &format!(
            "SELECT {SESSION_COLUMNS} FROM sessions \
             WHERE workspace_id = ?1 ORDER BY created_at, rowid"
        ),
        [workspace_id.as_str()],
        session_row,
        session_from,
    )
}

/// Every block of the workspace `workspace_id`, in the order they were
/// created.
fn list_blocks(
    connection: &Connection,
    path: &Path,
    workspace_id: &WorkspaceId,
) -> Result<Vec<Block>, StoreError> {
    query_rows(
        connection,
        path,
        "read the blocks",
        &format!(
            "SELECT {BLOCK_COLUMNS} FROM blocks \
             WHERE workspace_id = ?1 ORDER BY created_at, rowid"
        ),
        [workspace_id.as_str()],
        block_row,
        block_from,
    )
}

/// Every source of the workspace `workspace_id`, in the order they were
/// registered.
fn list_sources(
    connection: &Connection,
    path: &Path,
    workspace_id: &WorkspaceId,
) -> Result<Vec<Source>, StoreError> {
    query_rows(
        connection,
        path,
        "read the sources",
        &format!(
            "SELECT {SOURCE_COLUMNS} FROM sources \
             WHERE workspace_id = ?1 ORDER BY created_at, rowid"
        ),
        [workspace_id.as_str()],
        source_row,
        source_from,
    )
}

/// Mints an ID of `kind` and records it in the ledger, drawing again while
/// the ledger already holds the drawn ID.
fn mint<T: std::str::FromStr<Err = IdError>>(
    transaction: &Connection,
    path: &Path,
    kind: IdKind,
    now: i64,
) -> Result<T, StoreError> {
    for _ in 0..MINT_ATTEMPTS {
        let text = id::mint(kind)?;
        let recorded = transaction
            .execute(
                "INSERT INTO minted_ids (id, kind, minted_at) VALUES (?1, ?2, ?3) \
                 ON CONFLICT (id) DO NOTHING",
                params![text, kind.prefix(), now],
            )
            .map_err(at(path, "record a minted ID"))?;
        if recorded == 1 {
            return Ok(text.parse()?);
        }
    }
    Err(StoreError::MintExhausted {
        kind,
        attempts: MINT_ATTEMPTS,
    })
}

/// Advances the event sequence of the workspace `workspace_id` by one and
/// inserts the event of a transition with that sequence number.
fn record_event(
    transaction: &Connection,
    path: &Path,
    workspace_id: &WorkspaceId,
    kind: EventKind,
    subject_id: &str,
    payload: Value,
    now: i64,
) -> Result<Event, StoreError> {
    let seq: i64 = transaction
        .query_row(
            "UPDATE workspaces SET last_seq = last_seq + 1 WHERE id = ?1 RETURNING last_seq",
            [workspace_id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(at(path, "advance the event sequence"))?
        .ok_or_else(|| StoreError::UnknownWorkspace {
            id: workspace_id.clone(),
        })?;
    let id: EventId = mint(transaction, path, IdKind::Event, now)?;
    transaction
        .execute(
            "INSERT INTO events (id, workspace_id, seq, kind, subject_id, payload, recorded_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                id.as_str(),
                workspace_id.as_str(),
                seq,
                kind.as_str(),
                subject_id,
                payload.to_string(),
                now
            ],
        )
        .map_err(at(path, "insert the event"))?;
    Ok(Event {
        id,
        workspace_id: workspace_id.clone(),
        seq: stored_count(path, "an event sequence number", seq)?,
        kind,
        subject_id: subject_id.to_owned(),
        payload,
        recorded_at: now,
    })
}

/// Runs the block update `sql`, which returns the block's new version.
fn advance_block(
    transaction: &Connection,
    path: &Path,
    sql: &str,
    params: impl Params,
) -> Result<u64, StoreError> {
    let version: i64 = transaction
        .query_row(sql, params, |row| row.get(0))
        .map_err(at(path, "update the block"))?;
    stored_count(path, "a block version", version)
}

/// Runs `sql` and converts each row read by `row` with `convert`.
fn query_rows<R, T>(
    connection: &Connection,
    path: &Path,
    action: &str,
    sql: &str,
    params: impl Params,
    row: impl FnMut(&Row<'_>) -> rusqlite::Result<R>,
    convert: impl Fn(&Path, R) -> Result<T, StoreError>,
) -> Result<Vec<T>, StoreError> {
    let read = || -> rusqlite::Result<Vec<R>> {
        let mut statement = connection.prepare(sql)?;
        statement.query_map(params, row)?.collect()
    };
    read()
        .map_err(at(path, action))?
        .into_iter()
        .map(|raw| convert(path, raw))
        .collect()
}

const WORKSPACE_COLUMNS: &str = "id, name, created_at, updated_at, last_seq";

type WorkspaceRow = (String, String, i64, i64, i64);

fn workspace_row(row: &Row<'_>) -> rusqlite::Result<WorkspaceRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
    ))
}

fn workspace_from(path: &Path, row: WorkspaceRow) -> Result<Workspace, StoreError> {
    let (id, name, created_at, updated_at, last_seq) = row;
    Ok(Workspace {
        id: stored_id(path, &id)?,
        name,
        created_at,
        updated_at,
        last_seq: stored_count(path, "a workspace sequence number", last_seq)?,
    })
}

fn require_workspace(
    connection: &Connection,
    path: &Path,
    id: &WorkspaceId,
) -> Result<Workspace, StoreError> {
    query_rows(
        connection,
        path,
        "read the workspace",
        &format!("SELECT {WORKSPACE_COLUMNS} FROM workspaces WHERE id = ?1"),
        [id.as_str()],
        workspace_row,
        workspace_from,
    )?
    .into_iter()
    .next()
    .ok_or_else(|| StoreError::UnknownWorkspace { id: id.clone() })
}

const SESSION_COLUMNS: &str = "id, workspace_id, state, created_at, closed_at";

type SessionRow = (String, String, String, i64, Option<i64>);

fn session_row(row: &Row<'_>) -> rusqlite::Result<SessionRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
    ))
}

fn session_from(path: &Path, row: SessionRow) -> Result<Session, StoreError> {
    let (id, workspace_id, state, created_at, closed_at) = row;
    Ok(Session {
        id: stored_id(path, &id)?,
        workspace_id: stored_id(path, &workspace_id)?,
        state: stored_name(path, "session state", &state, SessionState::parse)?,
        created_at,
        closed_at,
    })
}

fn require_session(
    connection: &Connection,
    path: &Path,
    id: &SessionId,
) -> Result<Session, StoreError> {
    query_rows(
        connection,
        path,
        "read the session",
        &format!("SELECT {SESSION_COLUMNS} FROM sessions WHERE id = ?1"),
        [id.as_str()],
        session_row,
        session_from,
    )?
    .into_iter()
    .next()
    .ok_or_else(|| StoreError::UnknownSession { id: id.clone() })
}

const BLOCK_COLUMNS: &str = "id, workspace_id, session_id, block_type, lifecycle, version, \
                             config, created_at, updated_at";

struct BlockRow {
    id: String,
    workspace_id: String,
    session_id: String,
    block_type: String,
    lifecycle: String,
    version: i64,
    config: String,
    created_at: i64,
    updated_at: i64,
}

fn block_row(row: &Row<'_>) -> rusqlite::Result<BlockRow> {
    Ok(BlockRow {
        id: row.get(0)?,
        workspace_id: row.get(1)?,
        session_id: row.get(2)?,
        block_type: row.get(3)?,
        lifecycle: row.get(4)?,
        version: row.get(5)?,
        config: row.get(6)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

fn block_from(path: &Path, row: BlockRow) -> Result<Block, StoreError> {
    let block_type = stored_name(path, "block type", &row.block_type, BlockType::parse)?;
    let config = BlockConfig::from_json(block_type, &row.config).map_err(|reason| {
        corrupt(
            path,
            format!(
                "block {} has an invalid {block_type} configuration: {reason}",
                row.id
            ),
        )
    })?;
    Ok(Block {
        id: stored_id(path, &row.id)?,
        workspace_id: stored_id(path, &row.workspace_id)?,
        session_id: stored_id(path, &row.session_id)?,
        config,
        lifecycle: stored_name(
            path,
            "block lifecycle state",
            &row.lifecycle,
            BlockLifecycle::parse,
        )?,
        version: stored_count(path, "a block version", row.version)?,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

fn require_block(connection: &Connection, path: &Path, id: &BlockId) -> Result<Block, StoreError> {
    query_rows(
        connection,
        path,
        "read the block",
        &format!("SELECT {BLOCK_COLUMNS} FROM blocks WHERE id = ?1"),
        [id.as_str()],
        block_row,
        block_from,
    )?
    .into_iter()
    .next()
    .ok_or_else(|| StoreError::UnknownBlock { id: id.clone() })
}

const SOURCE_COLUMNS: &str =
    "id, workspace_id, name, kind, location, credential, created_at, updated_at";

struct SourceRow {
    id: String,
    workspace_id: String,
    name: String,
    kind: String,
    location: String,
    credential: Option<String>,
    created_at: i64,
    updated_at: i64,
}

fn source_row(row: &Row<'_>) -> rusqlite::Result<SourceRow> {
    Ok(SourceRow {
        id: row.get(0)?,
        workspace_id: row.get(1)?,
        name: row.get(2)?,
        kind: row.get(3)?,
        location: row.get(4)?,
        credential: row.get(5)?,
        created_at: row.get(6)?,
        updated_at: row.get(7)?,
    })
}

fn source_from(path: &Path, row: SourceRow) -> Result<Source, StoreError> {
    let credential = row
        .credential
        .map(|text| {
            serde_json::from_str(&text).map_err(|error| {
                corrupt(
                    path,
                    format!(
                        "source {} has a credential reference that is not JSON: {error}",
                        row.id
                    ),
                )
            })
        })
        .transpose()?;
    Ok(Source {
        id: stored_id(path, &row.id)?,
        workspace_id: stored_id(path, &row.workspace_id)?,
        name: row.name,
        kind: stored_name(path, "source kind", &row.kind, SourceKind::parse)?,
        location: row.location,
        credential,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

fn require_source(
    connection: &Connection,
    path: &Path,
    id: &SourceId,
) -> Result<Source, StoreError> {
    query_rows(
        connection,
        path,
        "read the source",
        &format!("SELECT {SOURCE_COLUMNS} FROM sources WHERE id = ?1"),
        [id.as_str()],
        source_row,
        source_from,
    )?
    .into_iter()
    .next()
    .ok_or_else(|| StoreError::UnknownSource { id: id.clone() })
}

/// The query policy of the workspace `workspace_id`, if it has one.
fn read_query_policy(
    connection: &Connection,
    path: &Path,
    workspace_id: &WorkspaceId,
) -> Result<Option<QueryPolicy>, StoreError> {
    let row: Option<(i64, i64, i64, Option<String>)> = connection
        .query_row(
            "SELECT max_rows, max_result_bytes, statement_timeout_ms, allowed_source_ids \
             FROM workspace_query_policies WHERE workspace_id = ?1",
            [workspace_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .map_err(at(path, "read the query policy"))?;
    let Some((max_rows, max_result_bytes, statement_timeout_ms, allowed)) = row else {
        return Ok(None);
    };
    let allowed_source_ids = allowed
        .map(|text| {
            let ids: Vec<String> = serde_json::from_str(&text).map_err(|error| {
                corrupt(
                    path,
                    format!(
                        "the query policy of workspace {workspace_id} has allowed sources \
                         that are not a JSON array of IDs: {error}"
                    ),
                )
            })?;
            ids.iter().map(|id| stored_id(path, id)).collect()
        })
        .transpose()?;
    Ok(Some(QueryPolicy {
        max_rows: stored_count(path, "a query policy's row limit", max_rows)?,
        max_result_bytes: stored_count(path, "a query policy's byte limit", max_result_bytes)?,
        statement_timeout_ms: stored_count(
            path,
            "a query policy's statement timeout",
            statement_timeout_ms,
        )?,
        allowed_source_ids,
    }))
}

const EVENT_COLUMNS: &str = "id, workspace_id, seq, kind, subject_id, payload, recorded_at";

type EventRow = (String, String, i64, String, String, String, i64);

fn event_row(row: &Row<'_>) -> rusqlite::Result<EventRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
    ))
}

fn event_from(path: &Path, row: EventRow) -> Result<Event, StoreError> {
    let (id, workspace_id, seq, kind, subject_id, payload, recorded_at) = row;
    let payload = serde_json::from_str(&payload).map_err(|error| {
        corrupt(
            path,
            format!("event {id} has a payload that is not JSON: {error}"),
        )
    })?;
    Ok(Event {
        id: stored_id(path, &id)?,
        workspace_id: stored_id(path, &workspace_id)?,
        seq: stored_count(path, "an event sequence number", seq)?,
        kind: stored_name(path, "event kind", &kind, EventKind::parse)?,
        subject_id,
        payload,
        recorded_at,
    })
}

/// A stored ID, which must parse as an ID of its kind.
fn stored_id<T: std::str::FromStr<Err = IdError>>(
    path: &Path,
    text: &str,
) -> Result<T, StoreError> {
    text.parse()
        .map_err(|error: IdError| corrupt(path, format!("a stored ID is invalid: {error}")))
}

/// A stored name of an enum, which `parse` must know.
fn stored_name<T>(
    path: &Path,
    what: &str,
    text: &str,
    parse: impl Fn(&str) -> Option<T>,
) -> Result<T, StoreError> {
    parse(text).ok_or_else(|| corrupt(path, format!("the {what} `{text}` is unknown")))
}

/// A stored count, which must not be negative.
fn stored_count(path: &Path, what: &str, value: i64) -> Result<u64, StoreError> {
    u64::try_from(value).map_err(|_| corrupt(path, format!("{what} is negative: {value}")))
}

fn corrupt(path: &Path, what: String) -> StoreError {
    StoreError::Corrupt {
        path: path.to_path_buf(),
        what,
    }
}
