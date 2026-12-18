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
//!   with the bodies of enrolling, listing and revoking devices, the
//!   read operations on a discovered source: its schema
//!   ([`SourceSchemaResponse`]), its semantic model
//!   ([`SemanticModelResponse`]), term resolution ([`ResolveTermsRequest`]),
//!   statement validation ([`ValidateStatementRequest`]) and its verified
//!   knowledge ([`VerifiedKnowledgeResponse`]), and the [`Approval`] of a
//!   proposed semantic correction ([`ProposeCorrectionRequest`]) with its
//!   decision ([`DecideApprovalRequest`]) and the workspace's
//!   [`ApprovalPolicy`].
//! - [`terminal`]: terminal blocks, the [`Terminal`] record with its
//!   [`TerminalState`], [`TerminalExitStatus`] and [`TerminalExitReason`],
//!   the create ([`CreateTerminalRequest`]), status, input, resize and signal
//!   bodies, the snapshot ([`TerminalSnapshotResponse`]) with its cell grid
//!   ([`TerminalScreen`]) and output offset, the messages of the output
//!   stream ([`TerminalClientMessage`], [`TerminalServerMessage`]), the
//!   binary [`OutputFrame`] of output bytes, and the base64 of input bytes.
//! - [`agent`]: Agent blocks, the [`AgentBlock`] record with its
//!   [`AgentState`] and [`AgentStateReason`], the create
//!   ([`CreateAgentBlockRequest`]), status, message and resume bodies, the
//!   transcript page ([`AgentTranscriptResponse`]) of
//!   [`AgentTranscriptItem`]s, the permission request Claude Code makes
//!   through its MCP server ([`AgentPermissionRequest`]), the
//!   [`BoundedText`] of every text from Claude Code and the caps that bound
//!   it.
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

pub mod agent;
pub mod error;
pub mod event;
pub mod local;
pub mod message;
pub mod remote;
pub mod terminal;
pub mod version;

pub use agent::{
    AgentBlock, AgentPermissionOutcome, AgentPermissionRequest, AgentPermissionResponse,
    AgentState, AgentStateReason, AgentTranscriptEntry, AgentTranscriptItem,
    AgentTranscriptResponse, AgentTurnOutcome, AgentTurnResult, BoundedText,
    CreateAgentBlockRequest, CreateAgentBlockResponse, DEFAULT_RESUME_MESSAGE,
    DEFAULT_TRANSCRIPT_PAGE_ITEMS, InvalidLineReason, MAX_AGENT_EXCERPT_BYTES,
    MAX_AGENT_LINE_BYTES, MAX_AGENT_MESSAGE_BYTES, MAX_AGENT_TOOL_INPUT_BYTES,
    MAX_AGENT_TOOL_RESULT_BYTES, MAX_TRANSCRIPT_PAGE_ITEMS, ResumeAgentBlockRequest,
    ResumeAgentBlockResponse, SendAgentMessageRequest, SendAgentMessageResponse,
    ShowAgentBlockResponse, is_valid_agent_message,
};
pub use error::{ErrorBody, ErrorCode};
pub use event::{
    ClientMessage, DisconnectReason, Event, EventFrame, EventType, ResnapshotRequired,
    ServerMessage, Subscribe, Subscribed,
};
pub use message::{
    AGENT_ATTRIBUTION, AgentQueryRequest, AgentQueryResponse, Approval, ApprovalAction,
    ApprovalDecider, ApprovalDecision, ApprovalPolicy, ApprovalState, Artifact, ArtifactColumn,
    ArtifactExecution, ArtifactProvenance, ArtifactSource, AttachResponse, Attribution, Block,
    CancelQueryResponse, ClientLabel, CloseSessionResponse, ColumnConstraint, CorrectionVerdict,
    CreateSessionRequest, CreateSessionResponse, CreateSqlBlockRequest, CreateSqlBlockResponse,
    CreateWorkspaceRequest, CreateWorkspaceResponse, CredentialRef, DEFAULT_TERM_MATCHES,
    DecideApprovalRequest, DecideApprovalResponse, DeleteArtifactResponse, DetachResponse, Device,
    DiscoverSourceRequest, DiscoverSourceResponse, EnrollRequest, EnrollResponse,
    ExecuteBlockResponse, ExecutionState, GraphEndpoint, GraphRelationship, GraphTable,
    IdempotencyKey, InvalidIdempotencyKey, KnowledgeItem, ListApprovalsResponse,
    ListDevicesResponse, ListSessionsResponse, ListSourcesResponse, ListWorkspacesResponse,
    MAX_CORRECTION_REASON_LEN, MAX_TERM_MATCHES, Principal, ProposeCorrectionRequest,
    ProposeCorrectionResponse, Query, QueryPolicy, REPORTED_BY_CLIENT, RegisterSourceRequest,
    RegisterSourceResponse, RemoveSourceResponse, RenameWorkspaceRequest, RenameWorkspaceResponse,
    ReportedClient, ResolveTermsRequest, ResolveTermsResponse, RevokeDeviceResponse, SchemaColumn,
    SchemaTable, SemanticDimension, SemanticEntity, SemanticMeasure, SemanticModelResponse,
    Session, SessionState, ShowApprovalPolicyResponse, ShowApprovalResponse, ShowArtifactResponse,
    ShowQueryPolicyResponse, ShowQueryResponse, ShowSourceResponse, ShowWorkspaceResponse,
    Snapshot, Source, SourceCredential, SourceGraph, SourceSchemaResponse, StatementRoute,
    TermMatch, TermTarget, ValidateStatementRequest, ValidateStatementResponse,
    VerifiedKnowledgeResponse, Workspace,
};
pub use remote::{DeviceCredential, EnrollmentPayload, InvalidEnrollmentPayload};
pub use terminal::{
    CreateTerminalRequest, CreateTerminalResponse, Follow, Following, InvalidBase64,
    InvalidOutputFrame, MAX_SNAPSHOT_SCROLLBACK_ROWS, MAX_TERMINAL_INPUT_BYTES,
    OUTPUT_FRAME_HEADER_LEN, OutputFrame, ResizeTerminalRequest, ResizeTerminalResponse,
    ShowTerminalResponse, SignalTerminalRequest, SignalTerminalResponse, TERM_VALUE, Terminal,
    TerminalCell, TerminalCellStyle, TerminalClientMessage, TerminalColor, TerminalCursor,
    TerminalDrop, TerminalEnded, TerminalEnvVar, TerminalExitReason, TerminalExitStatus,
    TerminalInputRequest, TerminalInputResponse, TerminalResnapshotRequired, TerminalScreen,
    TerminalServerMessage, TerminalSignal, TerminalSize, TerminalSnapshotResponse, TerminalState,
    base64_decode, base64_encode, encode_output_frame,
};
pub use version::{
    NegotiateRequest, NegotiateResponse, PROTOCOL_VERSION, ProtocolVersion, SUPPORTED_VERSIONS,
    UnsupportedVersion, negotiate,
};
