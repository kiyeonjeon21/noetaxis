//! The noetaxis daemon.
//!
//! This crate holds what the long-running daemon, `noetaxisd`, adds on top of
//! `noetaxis-core`, which stays free of any daemon, network or async-runtime
//! concern:
//!
//! - [`agent`]: the Claude Code adapter, which runs Claude Code headless for
//!   an Agent block, one process per turn with a run-local MCP
//!   configuration and an allowlisted environment, and reads its stream-json
//!   output line by line under a hard cap into bounded transcript entries.
//! - [`artifact`]: the Arrow IPC files of result artifacts in the state
//!   directory, written within row and byte caps by temporary name, sync and
//!   rename, read back by pages, and swept of files no record points at.
//! - [`execution`]: runs routed read-only queries for async callers, with the
//!   synchronous core connectors on blocking threads.
//! - [`state_dir`]: where the daemon keeps its state, created owner-only, and
//!   the lock one daemon holds on it.
//! - [`export`]: the portable export of a state directory, the store and
//!   its artifact files without any secret, taken beside a running daemon,
//!   and its restore into a new state directory.
//! - [`id`]: the prefixed, opaque IDs the daemon mints for what it stores,
//!   approvals' included.
//! - [`device_auth`]: the enrollment tokens and device secrets of remote
//!   devices, drawn from the operating system's generator, and the SHA-256
//!   hashes the store keeps of them, compared in constant time.
//! - [`store`]: the workspace store, one SQLite database in WAL mode in the
//!   state directory, with its versioned migrations, that keeps workspaces,
//!   sessions, blocks and their per-workspace sequenced events, the
//!   approvals of a workspace, each settled exactly once, and the enrolled
//!   devices with their enrollment tokens and terminal input grants, and
//!   writes online backups.
//! - [`control`]: the workspace and session commands of `noetaxisd`, read as
//!   lines by its foreground run, and the lines it prints for them and for
//!   its device commands.
//! - [`service`]: the operations of the session protocol over the store,
//!   negotiation, workspaces, sessions, snapshots, attach and detach, with
//!   idempotency keys and the per-workspace signal that events committed,
//!   the event stream subscriptions that replay and follow a workspace from
//!   the store, the sources of a workspace, opened read-only, with their
//!   credentials behind the secret backend and one graph file each in the
//!   state directory, and the SQL blocks, queries and artifacts of a
//!   workspace, each query run by a driver of its own on the execution host
//!   to one terminal state and a completed result kept as an artifact file,
//!   the agent queries, attributed to the principal the daemon
//!   authenticated and run under the query policy,
//!   the enrolled devices of the remote listener with the revocation
//!   watch that closes a revoked device's event streams, and the terminal
//!   blocks, whose processes it runs on the PTY host with their snapshots,
//!   output streams, input, resizes and signals under the terminal input
//!   policy, and the Agent blocks, whose turns it runs with the Claude Code
//!   adapter and records as their transcripts; it knows no transport.
//! - [`local_auth`]: the local token and the owner-only files in the state
//!   directory through which a local client finds and authenticates to the
//!   daemon.
//! - [`logging`]: the structured log of the foreground run, JSON lines on
//!   stderr at a chosen level, and the redactor every line passes through.
//! - [`policy`]: the query policy of agent requests, decided by the daemon
//!   before an agent query is written: the sources it may read and the caps
//!   and statement timeout it runs within; and the approval rules of a
//!   workspace, which allow, deny or hold a request for a person's decision
//!   by its kind of action and principal alone, with the approval timeout.
//! - [`secret`]: references to source credentials, the secret backends
//!   (the macOS Keychain and owner-only files in the state directory) and
//!   the resolver that reads a referenced secret and registers it with the
//!   redactor.
//! - [`terminal`]: the PTY host, which runs a child process on a
//!   pseudo-terminal, writes to it, resizes and signals it and reaps it, and
//!   its terminal emulation, a libghostty-vt terminal on a thread of its own
//!   that follows the child's output whether or not anyone reads it, with
//!   snapshots restored from their bytes alone; the terminal blocks of the
//!   service run on it.
//! - [`tls_identity`]: the self-signed certificate and private key of the
//!   remote listener, created once in the state directory and read back on
//!   every later start, and the certificate's fingerprint.
//! - [`transport`]: the loopback listener, which checks the local token,
//!   the TLS remote listener, which checks the credential of an enrolled
//!   device on every request, and the HTTP requests and the WebSocket event
//!   stream and the terminal output stream of the protocol on both, which
//!   call the service; the only module that knows the HTTP and WebSocket
//!   crates.

#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::todo,
        clippy::unimplemented,
        clippy::unreachable
    )
)]

pub mod agent;
pub mod artifact;
pub mod control;
pub mod device_auth;
pub mod execution;
pub mod export;
pub mod id;
pub mod local_auth;
pub mod logging;
pub mod policy;
pub mod secret;
pub mod service;
pub mod state_dir;
pub mod store;
pub mod terminal;
pub mod tls_identity;
pub mod transport;
