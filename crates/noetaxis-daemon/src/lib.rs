//! The noetaxis daemon.
//!
//! This crate holds what the long-running daemon, `noetaxisd`, adds on top of
//! `noetaxis-core`, which stays free of any daemon, network or async-runtime
//! concern:
//!
//! - [`execution`]: runs routed read-only queries for async callers, with the
//!   synchronous core connectors on blocking threads.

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

pub mod execution;
