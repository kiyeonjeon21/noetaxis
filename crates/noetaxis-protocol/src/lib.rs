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
//!   [`Snapshot`], the registered [`Source`] with its [`CredentialRef`], the
//!   [`Query`] with its [`ExecutionState`], the [`Artifact`] metadata with
//!   its [`ArtifactProvenance`], the agent query ([`AgentQueryRequest`]),
//!   the [`Attribution`] the daemon records for it and the workspace's
//!   [`QueryPolicy`] it runs under, and the
//!   [`IdempotencyKey`] of mutating requests, the enrolled [`Device`]
//!   with the bodies of enrolling, listing and revoking devices, and the
//!   read operations on a discovered source: its schema
//!   ([`SourceSchemaResponse`]), its semantic model
//!   ([`SemanticModelResponse`]), term resolution ([`ResolveTermsRequest`]),
//!   statement validation ([`ValidateStatementRequest`]) and its verified
//!   knowledge ([`VerifiedKnowledgeResponse`]).
//! - [`event`]: the [`Event`] envelope and the messages of the event stream.
//! - [`local`]: the local transport's file names, headers, paths and content
//!   types.
//! - [`remote`]: the remote transport's device authentication scheme, the
//!   device paths and the [`EnrollmentPayload`] an enrolling device reads.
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
pub mod remote;
pub mod version;

pub use error::{ErrorBody, ErrorCode};
pub use event::{
    ClientMessage, DisconnectReason, Event, EventFrame, EventType, ResnapshotRequired,
    ServerMessage, Subscribe, Subscribed,
};
pub use message::{
    AGENT_ATTRIBUTION, AgentQueryRequest, AgentQueryResponse, Artifact, ArtifactColumn,
    ArtifactExecution, ArtifactProvenance, ArtifactSource, AttachResponse, Attribution, Block,
    CancelQueryResponse, ClientLabel, CloseSessionResponse, ColumnConstraint, CreateSessionRequest,
    CreateSessionResponse, CreateSqlBlockRequest, CreateSqlBlockResponse, CreateWorkspaceRequest,
    CreateWorkspaceResponse, CredentialRef, DEFAULT_TERM_MATCHES, DeleteArtifactResponse,
    DetachResponse, Device, DiscoverSourceRequest, DiscoverSourceResponse, EnrollRequest,
    EnrollResponse, ExecuteBlockResponse, ExecutionState, GraphEndpoint, GraphRelationship,
    GraphTable, IdempotencyKey, InvalidIdempotencyKey, KnowledgeItem, ListDevicesResponse,
    ListSessionsResponse, ListSourcesResponse, ListWorkspacesResponse, MAX_TERM_MATCHES, Principal,
    Query, QueryPolicy, REPORTED_BY_CLIENT, RegisterSourceRequest, RegisterSourceResponse,
    RemoveSourceResponse, RenameWorkspaceRequest, RenameWorkspaceResponse, ReportedClient,
    ResolveTermsRequest, ResolveTermsResponse, RevokeDeviceResponse, SchemaColumn, SchemaTable,
    SemanticDimension, SemanticEntity, SemanticMeasure, SemanticModelResponse, Session,
    SessionState, ShowArtifactResponse, ShowQueryPolicyResponse, ShowQueryResponse,
    ShowSourceResponse, ShowWorkspaceResponse, Snapshot, Source, SourceCredential, SourceGraph,
    SourceSchemaResponse, StatementRoute, TermMatch, TermTarget, ValidateStatementRequest,
    ValidateStatementResponse, VerifiedKnowledgeResponse, Workspace,
};
pub use remote::{DeviceCredential, EnrollmentPayload, InvalidEnrollmentPayload};
pub use version::{
    NegotiateRequest, NegotiateResponse, PROTOCOL_VERSION, ProtocolVersion, SUPPORTED_VERSIONS,
    UnsupportedVersion, negotiate,
};
