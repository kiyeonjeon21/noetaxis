//! The noetaxis session protocol.
//!
//! This crate is the wire contract between the daemon, `noetaxisd`, and its
//! clients, and nothing else: serde types and pure functions, with no
//! runtime, transport, server or store.
//! The daemon and every client depend on it; it depends on neither.
//! `docs/protocol/v1.md` documents the same contract with examples, which a
//! test of this crate parses as these types.
//!
//! - [`version`]: protocol versions and their [`negotiate`] function.
//! - [`error`]: the structured [`ErrorBody`] and its stable [`ErrorCode`].
//! - [`message`]: the records and the HTTP request and response bodies,
//!   [`Snapshot`], the registered [`Source`] with its [`CredentialRef`], and
//!   the [`IdempotencyKey`] of mutating requests.
//! - [`event`]: the [`Event`] envelope and the messages of the event stream.
//! - [`local`]: the local transport's file names, headers and paths.
//!
//! Compatibility inside a version: a reader ignores fields it does not know,
//! skips events and stream messages of types it does not know, and keeps
//! an error code it does not know as [`ErrorCode::Unknown`].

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

pub mod error;
pub mod event;
pub mod local;
pub mod message;
pub mod version;

pub use error::{ErrorBody, ErrorCode};
pub use event::{
    ClientMessage, DisconnectReason, Event, EventFrame, EventType, ResnapshotRequired,
    ServerMessage, Subscribe, Subscribed,
};
pub use message::{
    AttachResponse, Block, CloseSessionResponse, CreateSessionRequest, CreateSessionResponse,
    CreateWorkspaceRequest, CreateWorkspaceResponse, CredentialRef, DetachResponse,
    DiscoverSourceRequest, DiscoverSourceResponse, GraphEndpoint, GraphRelationship, GraphTable,
    IdempotencyKey, InvalidIdempotencyKey, ListSessionsResponse, ListSourcesResponse,
    ListWorkspacesResponse, RegisterSourceRequest, RegisterSourceResponse, RemoveSourceResponse,
    RenameWorkspaceRequest, RenameWorkspaceResponse, Session, SessionState, ShowSourceResponse,
    ShowWorkspaceResponse, Snapshot, Source, SourceCredential, SourceGraph, Workspace,
};
pub use version::{
    NegotiateRequest, NegotiateResponse, PROTOCOL_VERSION, ProtocolVersion, SUPPORTED_VERSIONS,
    UnsupportedVersion, negotiate,
};
