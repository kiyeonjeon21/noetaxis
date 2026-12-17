//! The noetaxis daemon.
//!
//! This crate holds what the long-running daemon, `noetaxisd`, adds on top of
//! `noetaxis-core`, which stays free of any daemon, network or async-runtime
//! concern:
//!
//! - [`execution`]: runs routed read-only queries for async callers, with the
//!   synchronous core connectors on blocking threads.
//! - [`state_dir`]: where the daemon keeps its state, created owner-only, and
//!   the lock one daemon holds on it.
//! - [`id`]: the prefixed, opaque IDs the daemon mints for what it stores.
//! - [`store`]: the workspace store, one SQLite database in WAL mode in the
//!   state directory, with its versioned migrations, that keeps workspaces,
//!   sessions, blocks and their per-workspace sequenced events, and writes
//!   online backups.
//! - [`control`]: the workspace and session commands of `noetaxisd`, read as
//!   lines by its foreground run, and the lines it prints for them.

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

pub mod control;
pub mod execution;
pub mod id;
pub mod state_dir;
pub mod store;
