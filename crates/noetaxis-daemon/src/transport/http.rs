//! The HTTP routes of protocol version 1: each one reads the path IDs, the
//! idempotency key of a mutating request and the JSON body, calls the
//! service, and answers its response as JSON or its refusal as an
//! [`ErrorBody`] with the status of the error's code.
//!
//! A body that is not the expected JSON is `invalid_request`, a mutating
//! request without a valid `Idempotency-Key` header is
//! `missing_idempotency_key`, and a path or a method the protocol does not
//! define is `not_found`, so every refusal is a structured error.
//!
//! The local listener also serves the device list and revoke, and the
//! remote listener the enrollment ([`local_router`], [`remote_router`]); the
//! enrollment and the revoke take no idempotency key, as
//! [`noetaxis_protocol::remote`] explains.
//! The read operations on a discovered source (its schema, its semantic
//! model, term resolution, statement validation and its verified knowledge)
//! take no idempotency key and no admission, since they change nothing.
//! The source registration passes the connection's caller to the service,
//! which refuses an `env` or `file` credential from a device
//! ([`Caller`]).
//! The query policy of a workspace is read only: its path has no `POST`,
//! so no request of either listener changes it.
//! The agent query and the correction proposal pass the principal the
//! listener authenticated: the local owner on the local listener, and on the
//! remote listener the device whose credential the request carried, from the
//! [`AuthenticatedDevice`] the credential check put into the request; never
//! anything the body says.
//! A decision on an approval passes it the same way, as its decider, so both
//! listeners serve the decision and record who sent it.
//! A decision is idempotent by its own rule, a repeat answering the approval
//! as it stands, so it takes no idempotency key, as the protocol documents;
//! it holds an admission like every mutating request.
//! The approvals of a workspace are narrowed to the pending ones by the
//! query parameter `state=pending`; any other value of it is
//! `invalid_request`.
//! The approval policy of a workspace is read only, like the query policy.
//! The terminal operations pass the principal the same way: creating a
//! terminal, sending input, resizing and sending a signal are decided by the
//! service's policy for that principal, while showing a terminal and taking
//! its snapshot take none.
//! A resize is idempotent by its own rule, a resize to the size a terminal
//! has changing nothing, so it takes no idempotency key; it holds an
//! admission like every mutating request.
//! A terminal's snapshot takes the rows of history to answer by the query
//! parameter `scrollback`, a whole number, lowered to
//! [`MAX_SNAPSHOT_SCROLLBACK_ROWS`]; any other value of it is
//! `invalid_request`.
//! The output stream of a terminal is the WebSocket of `terminal_ws`.
//! The Agent block operations pass the principal the same way: creating a
//! block, sending it a message and resuming it record that principal as the
//! sender of the user message, a tool permission request is decided by the
//! approval policy for that principal and records it as the requester of
//! its approval, while showing a block and reading its transcript take
//! none.
//! A transcript page takes the index it starts after by the query parameter
//! `after`, a whole number, 0 when absent, and its most items by `limit`, a
//! whole number of at least 1, [`DEFAULT_TRANSCRIPT_PAGE_ITEMS`] when absent
//! and lowered to [`MAX_TRANSCRIPT_PAGE_ITEMS`]; any other value of either
//! is `invalid_request`.
//!
//! [`Caller`]: crate::service::sources::Caller
//!
//! A mutating request holds an admission of the service ([`Service::admit`])
//! from before it reads its request until it is answered, so a shutdown
//! waits for it; once the daemon is shutting down, it is refused with
//! `shutting_down` before anything is read or written.
//!
//! [`Service::admit`]: crate::service::Service::admit
//!
//! The page of an artifact is the one answer that is not JSON: its body is
//! the Arrow IPC stream the service read, with the content type
//! [`ARROW_STREAM_CONTENT_TYPE`]; its refusals are JSON like every other.
//! Its `offset` and `limit` query parameters must be whole numbers; absent,
//! they are 0 and [`DEFAULT_PAGE_LIMIT`].

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{Extension, Path, RawQuery, State};
use axum::http::header::{CONTENT_TYPE, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use noetaxis_protocol::local::{
    AGENT_BLOCK_PATH, AGENT_BLOCKS_PATH, AGENT_MESSAGES_PATH, AGENT_PERMISSIONS_PATH,
    AGENT_QUERIES_PATH, AGENT_RESUME_PATH, AGENT_TRANSCRIPT_PATH, APPROVAL_PATH,
    APPROVAL_POLICY_PATH, APPROVAL_STATE_PARAM, APPROVALS_PATH, ARROW_STREAM_CONTENT_TYPE,
    ARTIFACT_PAGE_PATH, ARTIFACT_PATH, ATTACH_SESSION_PATH, BEARER_SCHEME, BLOCKS_PATH,
    CANCEL_QUERY_PATH, CLOSE_SESSION_PATH, CORRECTION_PROPOSALS_PATH, DECIDE_APPROVAL_PATH,
    DEFAULT_PAGE_LIMIT, DELETE_ARTIFACT_PATH, DETACH_SESSION_PATH, DISCOVER_SOURCE_PATH,
    EVENTS_PATH, EXECUTE_BLOCK_PATH, IDEMPOTENCY_KEY_HEADER, NEGOTIATE_PATH, PAGE_LIMIT_PARAM,
    PAGE_OFFSET_PARAM, PENDING_APPROVAL_STATE, QUERY_PATH, QUERY_POLICY_PATH, REMOVE_SOURCE_PATH,
    RENAME_WORKSPACE_PATH, RESOLVE_TERMS_PATH, SEMANTIC_MODEL_PATH, SESSIONS_PATH, SNAPSHOT_PATH,
    SOURCE_PATH, SOURCE_SCHEMA_PATH, SOURCES_PATH, TERMINAL_INPUT_PATH, TERMINAL_OUTPUT_PATH,
    TERMINAL_PATH, TERMINAL_RESIZE_PATH, TERMINAL_SCROLLBACK_PARAM, TERMINAL_SIGNAL_PATH,
    TERMINAL_SNAPSHOT_PATH, TERMINALS_PATH, TRANSCRIPT_AFTER_PARAM, TRANSCRIPT_LIMIT_PARAM,
    VALIDATE_STATEMENT_PATH, VERIFIED_KNOWLEDGE_PATH, WORKSPACE_PATH, WORKSPACES_PATH,
};
use noetaxis_protocol::remote::{DEVICES_PATH, ENROLL_PATH, REVOKE_DEVICE_PATH};
use noetaxis_protocol::{
    AgentPermissionRequest, AgentPermissionResponse, AgentQueryRequest, AgentQueryResponse,
    AgentTranscriptResponse, AttachResponse, CancelQueryResponse, CloseSessionResponse,
    CreateAgentBlockRequest, CreateAgentBlockResponse, CreateSessionRequest, CreateSessionResponse,
    CreateSqlBlockRequest, CreateSqlBlockResponse, CreateTerminalRequest, CreateTerminalResponse,
    CreateWorkspaceRequest, CreateWorkspaceResponse, DEFAULT_TRANSCRIPT_PAGE_ITEMS,
    DecideApprovalRequest, DecideApprovalResponse, DeleteArtifactResponse, DetachResponse,
    DiscoverSourceRequest, DiscoverSourceResponse, EnrollRequest, EnrollResponse, ErrorBody,
    ErrorCode, ExecuteBlockResponse, IdempotencyKey, ListApprovalsResponse, ListDevicesResponse,
    ListSessionsResponse, ListSourcesResponse, ListWorkspacesResponse,
    MAX_SNAPSHOT_SCROLLBACK_ROWS, MAX_TRANSCRIPT_PAGE_ITEMS, NegotiateRequest, NegotiateResponse,
    Principal, ProposeCorrectionRequest, ProposeCorrectionResponse, RegisterSourceRequest,
    RegisterSourceResponse, RemoveSourceResponse, RenameWorkspaceRequest, RenameWorkspaceResponse,
    ResizeTerminalRequest, ResizeTerminalResponse, ResolveTermsRequest, ResolveTermsResponse,
    ResumeAgentBlockRequest, ResumeAgentBlockResponse, RevokeDeviceResponse, SemanticModelResponse,
    SendAgentMessageRequest, SendAgentMessageResponse, ShowAgentBlockResponse,
    ShowApprovalPolicyResponse, ShowApprovalResponse, ShowArtifactResponse,
    ShowQueryPolicyResponse, ShowQueryResponse, ShowSourceResponse, ShowTerminalResponse,
    ShowWorkspaceResponse, SignalTerminalRequest, SignalTerminalResponse, Snapshot,
    SourceSchemaResponse, TerminalInputRequest, TerminalInputResponse, TerminalSnapshotResponse,
    ValidateStatementRequest, ValidateStatementResponse, VerifiedKnowledgeResponse,
};
use serde::de::DeserializeOwned;

use super::Connection;
use super::device::AuthenticatedDevice;
use crate::service::sources::Caller;

/// A refused request: its [`ErrorBody`], answered with the HTTP status of
/// its code.
#[derive(Debug)]
pub(super) struct Refusal(pub(super) ErrorBody);

impl From<ErrorBody> for Refusal {
    fn from(body: ErrorBody) -> Self {
        Self(body)
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.0.code.http_status())
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let unauthenticated = self.0.code == ErrorCode::Unauthenticated;
        let mut response = (status, Json(self.0)).into_response();
        if unauthenticated {
            response
                .headers_mut()
                .insert(WWW_AUTHENTICATE, HeaderValue::from_static(BEARER_SCHEME));
        }
        response
    }
}

/// The answer of a route.
type Reply<T> = Result<Json<T>, Refusal>;

/// The routes of the local listener: those of protocol version 1 and the
/// device list and revoke, without the local token check.
pub(super) fn local_router() -> Router<Connection> {
    with_fallbacks(
        routes()
            .route(DEVICES_PATH, get(list_devices))
            .route(REVOKE_DEVICE_PATH, post(revoke_device)),
    )
}

/// The routes of the remote listener: those of protocol version 1 and the
/// enrollment, without the device credential check.
pub(super) fn remote_router() -> Router<Connection> {
    with_fallbacks(routes().route(ENROLL_PATH, post(enroll)))
}

/// `router` answering `not_found` for a path or a method it does not
/// define; the method fallback reaches only the routes added before it.
fn with_fallbacks(router: Router<Connection>) -> Router<Connection> {
    router
        .fallback(not_found)
        .method_not_allowed_fallback(not_found)
}

/// The routes both listeners serve: those of protocol version 1, the event
/// stream of `ws` and the terminal output stream of `terminal_ws` included.
fn routes() -> Router<Connection> {
    Router::new()
        .route(NEGOTIATE_PATH, post(negotiate))
        .route(WORKSPACES_PATH, get(list_workspaces).post(create_workspace))
        .route(WORKSPACE_PATH, get(show_workspace))
        .route(RENAME_WORKSPACE_PATH, post(rename_workspace))
        .route(SESSIONS_PATH, get(list_sessions).post(create_session))
        .route(SNAPSHOT_PATH, get(snapshot))
        .route(EVENTS_PATH, get(super::ws::events))
        .route(QUERY_POLICY_PATH, get(show_query_policy))
        .route(APPROVALS_PATH, get(list_approvals))
        .route(APPROVAL_POLICY_PATH, get(show_approval_policy))
        .route(CLOSE_SESSION_PATH, post(close_session))
        .route(ATTACH_SESSION_PATH, post(attach))
        .route(DETACH_SESSION_PATH, post(detach))
        .route(SOURCES_PATH, get(list_sources).post(register_source))
        .route(SOURCE_PATH, get(show_source))
        .route(REMOVE_SOURCE_PATH, post(remove_source))
        .route(DISCOVER_SOURCE_PATH, post(discover_source))
        .route(SOURCE_SCHEMA_PATH, get(source_schema))
        .route(SEMANTIC_MODEL_PATH, get(semantic_model))
        .route(RESOLVE_TERMS_PATH, post(resolve_terms))
        .route(VALIDATE_STATEMENT_PATH, post(validate_statement))
        .route(VERIFIED_KNOWLEDGE_PATH, get(verified_knowledge))
        .route(BLOCKS_PATH, post(create_sql_block))
        .route(AGENT_QUERIES_PATH, post(agent_query))
        .route(CORRECTION_PROPOSALS_PATH, post(propose_correction))
        .route(APPROVAL_PATH, get(show_approval))
        .route(DECIDE_APPROVAL_PATH, post(decide_approval))
        .route(EXECUTE_BLOCK_PATH, post(execute_block))
        .route(QUERY_PATH, get(show_query))
        .route(CANCEL_QUERY_PATH, post(cancel_query))
        .route(ARTIFACT_PATH, get(show_artifact))
        .route(ARTIFACT_PAGE_PATH, get(artifact_page))
        .route(DELETE_ARTIFACT_PATH, post(delete_artifact))
        .route(TERMINALS_PATH, post(create_terminal))
        .route(TERMINAL_PATH, get(show_terminal))
        .route(TERMINAL_SNAPSHOT_PATH, get(terminal_snapshot))
        .route(TERMINAL_OUTPUT_PATH, get(super::terminal_ws::output))
        .route(TERMINAL_INPUT_PATH, post(terminal_input))
        .route(TERMINAL_RESIZE_PATH, post(resize_terminal))
        .route(TERMINAL_SIGNAL_PATH, post(signal_terminal))
        .route(AGENT_BLOCKS_PATH, post(create_agent))
        .route(AGENT_BLOCK_PATH, get(show_agent))
        .route(AGENT_MESSAGES_PATH, post(send_agent_message))
        .route(AGENT_RESUME_PATH, post(resume_agent))
        .route(AGENT_TRANSCRIPT_PATH, get(agent_transcript))
        .route(AGENT_PERMISSIONS_PATH, post(request_agent_permission))
}

async fn not_found() -> Refusal {
    Refusal(ErrorBody::new(
        ErrorCode::NotFound,
        "no path and method of protocol version 1 match the request",
    ))
}

async fn negotiate(
    State(connection): State<Connection>,
    body: Result<Bytes, BytesRejection>,
) -> Reply<NegotiateResponse> {
    let request: NegotiateRequest = parse_body(body)?;
    Ok(Json(connection.service.negotiate(&request)?))
}

async fn list_workspaces(State(connection): State<Connection>) -> Reply<ListWorkspacesResponse> {
    Ok(Json(connection.service.list_workspaces().await?))
}

async fn create_workspace(
    State(connection): State<Connection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Reply<CreateWorkspaceResponse> {
    let _admitted = connection.service.admit()?;
    let key = idempotency_key(&headers)?;
    let request: CreateWorkspaceRequest = parse_body(body)?;
    Ok(Json(
        connection.service.create_workspace(&key, request).await?,
    ))
}

async fn show_workspace(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
) -> Reply<ShowWorkspaceResponse> {
    let id = path_id(id)?;
    Ok(Json(connection.service.show_workspace(&id).await?))
}

async fn rename_workspace(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Reply<RenameWorkspaceResponse> {
    let _admitted = connection.service.admit()?;
    let id = path_id(id)?;
    let key = idempotency_key(&headers)?;
    let request: RenameWorkspaceRequest = parse_body(body)?;
    Ok(Json(
        connection
            .service
            .rename_workspace(&id, &key, request)
            .await?,
    ))
}

async fn list_sessions(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
) -> Reply<ListSessionsResponse> {
    let id = path_id(id)?;
    Ok(Json(connection.service.list_sessions(&id).await?))
}

async fn create_session(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Reply<CreateSessionResponse> {
    let _admitted = connection.service.admit()?;
    let id = path_id(id)?;
    let key = idempotency_key(&headers)?;
    let request: CreateSessionRequest = parse_body(body)?;
    Ok(Json(
        connection
            .service
            .create_session(&id, &key, request)
            .await?,
    ))
}

async fn snapshot(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
) -> Reply<Snapshot> {
    let id = path_id(id)?;
    Ok(Json(connection.service.snapshot(&id).await?))
}

async fn show_query_policy(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
) -> Reply<ShowQueryPolicyResponse> {
    let id = path_id(id)?;
    Ok(Json(connection.service.show_query_policy(&id).await?))
}

async fn list_approvals(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
    RawQuery(query): RawQuery,
) -> Reply<ListApprovalsResponse> {
    let id = path_id(id)?;
    let pending_only = pending_only(query.as_deref())?;
    Ok(Json(
        connection.service.list_approvals(&id, pending_only).await?,
    ))
}

async fn show_approval_policy(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
) -> Reply<ShowApprovalPolicyResponse> {
    let id = path_id(id)?;
    Ok(Json(connection.service.show_approval_policy(&id).await?))
}

async fn close_session(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
) -> Reply<CloseSessionResponse> {
    let _admitted = connection.service.admit()?;
    let id = path_id(id)?;
    let key = idempotency_key(&headers)?;
    Ok(Json(connection.service.close_session(&id, &key).await?))
}

async fn attach(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
) -> Reply<AttachResponse> {
    let id = path_id(id)?;
    Ok(Json(
        connection.service.attach(&connection.client, &id).await?,
    ))
}

async fn detach(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
) -> Reply<DetachResponse> {
    let id = path_id(id)?;
    Ok(Json(
        connection.service.detach(&connection.client, &id).await?,
    ))
}

async fn list_sources(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
) -> Reply<ListSourcesResponse> {
    let id = path_id(id)?;
    Ok(Json(connection.service.list_sources(&id).await?))
}

async fn register_source(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Reply<RegisterSourceResponse> {
    let _admitted = connection.service.admit()?;
    let id = path_id(id)?;
    let key = idempotency_key(&headers)?;
    let request: RegisterSourceRequest = parse_body(body)?;
    Ok(Json(
        connection
            .service
            .register_source(&id, &key, request, connection.caller)
            .await?,
    ))
}

async fn show_source(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
) -> Reply<ShowSourceResponse> {
    let id = path_id(id)?;
    Ok(Json(connection.service.show_source(&id).await?))
}

async fn remove_source(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
) -> Reply<RemoveSourceResponse> {
    let _admitted = connection.service.admit()?;
    let id = path_id(id)?;
    let key = idempotency_key(&headers)?;
    Ok(Json(connection.service.remove_source(&id, &key).await?))
}

async fn discover_source(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Reply<DiscoverSourceResponse> {
    let _admitted = connection.service.admit()?;
    let id = path_id(id)?;
    let key = idempotency_key(&headers)?;
    let request: DiscoverSourceRequest = parse_body(body)?;
    Ok(Json(
        connection
            .service
            .discover_source(&id, &key, request)
            .await?,
    ))
}

async fn source_schema(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
) -> Reply<SourceSchemaResponse> {
    let id = path_id(id)?;
    Ok(Json(connection.service.source_schema(&id).await?))
}

async fn semantic_model(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
) -> Reply<SemanticModelResponse> {
    let id = path_id(id)?;
    Ok(Json(connection.service.semantic_model(&id).await?))
}

async fn resolve_terms(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
    body: Result<Bytes, BytesRejection>,
) -> Reply<ResolveTermsResponse> {
    let id = path_id(id)?;
    let request: ResolveTermsRequest = parse_body(body)?;
    Ok(Json(connection.service.resolve_terms(&id, request).await?))
}

async fn validate_statement(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
    body: Result<Bytes, BytesRejection>,
) -> Reply<ValidateStatementResponse> {
    let id = path_id(id)?;
    let request: ValidateStatementRequest = parse_body(body)?;
    Ok(Json(
        connection.service.validate_statement(&id, request).await?,
    ))
}

async fn verified_knowledge(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
) -> Reply<VerifiedKnowledgeResponse> {
    let id = path_id(id)?;
    Ok(Json(connection.service.verified_knowledge(&id).await?))
}

async fn create_sql_block(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Reply<CreateSqlBlockResponse> {
    let _admitted = connection.service.admit()?;
    let id = path_id(id)?;
    let key = idempotency_key(&headers)?;
    let request: CreateSqlBlockRequest = parse_body(body)?;
    Ok(Json(
        connection
            .service
            .create_sql_block(&id, &key, request)
            .await?,
    ))
}

async fn agent_query(
    State(connection): State<Connection>,
    device: Option<Extension<AuthenticatedDevice>>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Reply<AgentQueryResponse> {
    let _admitted = connection.service.admit()?;
    let id = path_id(id)?;
    let key = idempotency_key(&headers)?;
    let request: AgentQueryRequest = parse_body(body)?;
    let principal = principal(connection.caller, device)?;
    Ok(Json(
        connection
            .service
            .agent_query(&id, &key, request, principal)
            .await?,
    ))
}

async fn propose_correction(
    State(connection): State<Connection>,
    device: Option<Extension<AuthenticatedDevice>>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Reply<ProposeCorrectionResponse> {
    let _admitted = connection.service.admit()?;
    let id = path_id(id)?;
    let key = idempotency_key(&headers)?;
    let request: ProposeCorrectionRequest = parse_body(body)?;
    let principal = principal(connection.caller, device)?;
    Ok(Json(
        connection
            .service
            .propose_correction(&id, &key, request, principal)
            .await?,
    ))
}

async fn show_approval(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
) -> Reply<ShowApprovalResponse> {
    let id = path_id(id)?;
    Ok(Json(connection.service.show_approval(&id).await?))
}

async fn decide_approval(
    State(connection): State<Connection>,
    device: Option<Extension<AuthenticatedDevice>>,
    id: Result<Path<String>, PathRejection>,
    body: Result<Bytes, BytesRejection>,
) -> Reply<DecideApprovalResponse> {
    let _admitted = connection.service.admit()?;
    let id = path_id(id)?;
    let request: DecideApprovalRequest = parse_body(body)?;
    let principal = principal(connection.caller, device)?;
    Ok(Json(
        connection
            .service
            .decide_approval(&id, request, principal)
            .await?,
    ))
}

async fn execute_block(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
) -> Reply<ExecuteBlockResponse> {
    let _admitted = connection.service.admit()?;
    let id = path_id(id)?;
    let key = idempotency_key(&headers)?;
    Ok(Json(connection.service.execute_block(&id, &key).await?))
}

async fn show_query(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
) -> Reply<ShowQueryResponse> {
    let id = path_id(id)?;
    Ok(Json(connection.service.show_query(&id).await?))
}

async fn cancel_query(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
) -> Reply<CancelQueryResponse> {
    let _admitted = connection.service.admit()?;
    let id = path_id(id)?;
    let key = idempotency_key(&headers)?;
    Ok(Json(connection.service.cancel_query(&id, &key).await?))
}

async fn show_artifact(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
) -> Reply<ShowArtifactResponse> {
    let id = path_id(id)?;
    Ok(Json(connection.service.show_artifact(&id).await?))
}

async fn artifact_page(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
    RawQuery(query): RawQuery,
) -> Result<Response, Refusal> {
    let id = path_id(id)?;
    let (offset, limit) = page_range(query.as_deref())?;
    let page = connection.service.artifact_page(&id, offset, limit).await?;
    Ok((
        [(
            CONTENT_TYPE,
            HeaderValue::from_static(ARROW_STREAM_CONTENT_TYPE),
        )],
        page,
    )
        .into_response())
}

async fn delete_artifact(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
) -> Reply<DeleteArtifactResponse> {
    let _admitted = connection.service.admit()?;
    let id = path_id(id)?;
    let key = idempotency_key(&headers)?;
    Ok(Json(connection.service.delete_artifact(&id, &key).await?))
}

async fn create_terminal(
    State(connection): State<Connection>,
    device: Option<Extension<AuthenticatedDevice>>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Reply<CreateTerminalResponse> {
    let _admitted = connection.service.admit()?;
    let id = path_id(id)?;
    let key = idempotency_key(&headers)?;
    let request: CreateTerminalRequest = parse_body(body)?;
    let principal = principal(connection.caller, device)?;
    Ok(Json(
        connection
            .service
            .create_terminal(&id, &key, request, principal)
            .await?,
    ))
}

async fn show_terminal(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
) -> Reply<ShowTerminalResponse> {
    let id = path_id(id)?;
    Ok(Json(connection.service.show_terminal(&id).await?))
}

async fn terminal_snapshot(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
    RawQuery(query): RawQuery,
) -> Reply<TerminalSnapshotResponse> {
    let id = path_id(id)?;
    let scrollback = scrollback_rows(query.as_deref())?;
    Ok(Json(
        connection
            .service
            .terminal_snapshot(&id, scrollback)
            .await?,
    ))
}

async fn terminal_input(
    State(connection): State<Connection>,
    device: Option<Extension<AuthenticatedDevice>>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Reply<TerminalInputResponse> {
    let _admitted = connection.service.admit()?;
    let id = path_id(id)?;
    let key = idempotency_key(&headers)?;
    let request: TerminalInputRequest = parse_body(body)?;
    let principal = principal(connection.caller, device)?;
    Ok(Json(
        connection
            .service
            .terminal_input(&id, &key, request, principal)
            .await?,
    ))
}

async fn resize_terminal(
    State(connection): State<Connection>,
    device: Option<Extension<AuthenticatedDevice>>,
    id: Result<Path<String>, PathRejection>,
    body: Result<Bytes, BytesRejection>,
) -> Reply<ResizeTerminalResponse> {
    let _admitted = connection.service.admit()?;
    let id = path_id(id)?;
    let request: ResizeTerminalRequest = parse_body(body)?;
    let principal = principal(connection.caller, device)?;
    Ok(Json(
        connection
            .service
            .resize_terminal(&id, request, principal)
            .await?,
    ))
}

async fn signal_terminal(
    State(connection): State<Connection>,
    device: Option<Extension<AuthenticatedDevice>>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Reply<SignalTerminalResponse> {
    let _admitted = connection.service.admit()?;
    let id = path_id(id)?;
    let key = idempotency_key(&headers)?;
    let request: SignalTerminalRequest = parse_body(body)?;
    let principal = principal(connection.caller, device)?;
    Ok(Json(
        connection
            .service
            .signal_terminal(&id, &key, request, principal)
            .await?,
    ))
}

async fn create_agent(
    State(connection): State<Connection>,
    device: Option<Extension<AuthenticatedDevice>>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Reply<CreateAgentBlockResponse> {
    let _admitted = connection.service.admit()?;
    let id = path_id(id)?;
    let key = idempotency_key(&headers)?;
    let request: CreateAgentBlockRequest = parse_body(body)?;
    let principal = principal(connection.caller, device)?;
    Ok(Json(
        connection
            .service
            .create_agent(&id, &key, request, principal)
            .await?,
    ))
}

async fn show_agent(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
) -> Reply<ShowAgentBlockResponse> {
    let id = path_id(id)?;
    Ok(Json(connection.service.show_agent(&id).await?))
}

async fn send_agent_message(
    State(connection): State<Connection>,
    device: Option<Extension<AuthenticatedDevice>>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Reply<SendAgentMessageResponse> {
    let _admitted = connection.service.admit()?;
    let id = path_id(id)?;
    let key = idempotency_key(&headers)?;
    let request: SendAgentMessageRequest = parse_body(body)?;
    let principal = principal(connection.caller, device)?;
    Ok(Json(
        connection
            .service
            .send_agent_message(&id, &key, request, principal)
            .await?,
    ))
}

async fn resume_agent(
    State(connection): State<Connection>,
    device: Option<Extension<AuthenticatedDevice>>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Reply<ResumeAgentBlockResponse> {
    let _admitted = connection.service.admit()?;
    let id = path_id(id)?;
    let key = idempotency_key(&headers)?;
    let request: ResumeAgentBlockRequest = parse_body(body)?;
    let principal = principal(connection.caller, device)?;
    Ok(Json(
        connection
            .service
            .resume_agent(&id, &key, request, principal)
            .await?,
    ))
}

async fn agent_transcript(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
    RawQuery(query): RawQuery,
) -> Reply<AgentTranscriptResponse> {
    let id = path_id(id)?;
    let (after, limit) = transcript_range(query.as_deref())?;
    Ok(Json(
        connection
            .service
            .agent_transcript(&id, after, limit)
            .await?,
    ))
}

async fn request_agent_permission(
    State(connection): State<Connection>,
    device: Option<Extension<AuthenticatedDevice>>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Reply<AgentPermissionResponse> {
    let _admitted = connection.service.admit()?;
    let id = path_id(id)?;
    let key = idempotency_key(&headers)?;
    let request: AgentPermissionRequest = parse_body(body)?;
    let principal = principal(connection.caller, device)?;
    Ok(Json(
        connection
            .service
            .request_agent_permission(&id, &key, request, principal)
            .await?,
    ))
}

async fn enroll(
    State(connection): State<Connection>,
    body: Result<Bytes, BytesRejection>,
) -> Reply<EnrollResponse> {
    let _admitted = connection.service.admit()?;
    let request: EnrollRequest = parse_body(body)?;
    Ok(Json(connection.service.enroll_device(request).await?))
}

async fn list_devices(State(connection): State<Connection>) -> Reply<ListDevicesResponse> {
    Ok(Json(connection.service.list_devices().await?))
}

async fn revoke_device(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
) -> Reply<RevokeDeviceResponse> {
    let _admitted = connection.service.admit()?;
    let id = path_id(id)?;
    Ok(Json(connection.service.revoke_device(&id).await?))
}

/// The principal of a request of `caller`: the local owner on the local
/// listener, and on the remote listener the device the request
/// authenticated as, `device`.
fn principal(
    caller: Caller,
    device: Option<Extension<AuthenticatedDevice>>,
) -> Result<Principal, Refusal> {
    match (caller, device) {
        (Caller::Local, _) => Ok(Principal::LocalOwner),
        (Caller::Device, Some(Extension(AuthenticatedDevice(device)))) => Ok(Principal::Device {
            device_id: device.as_str().to_owned(),
        }),
        (Caller::Device, None) => Err(Refusal(ErrorBody::new(
            ErrorCode::Internal,
            "the request of the remote listener carries no authenticated device",
        ))),
    }
}

/// The `offset` and `limit` of a page request's query string, each a whole
/// number when present, else 0 and [`DEFAULT_PAGE_LIMIT`]; other parameters
/// are ignored.
fn page_range(query: Option<&str>) -> Result<(u64, u64), Refusal> {
    let mut offset = 0;
    let mut limit = DEFAULT_PAGE_LIMIT;
    for pair in query.unwrap_or_default().split('&') {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let target = match name {
            PAGE_OFFSET_PARAM => &mut offset,
            PAGE_LIMIT_PARAM => &mut limit,
            _ => continue,
        };
        *target = whole_number(value).ok_or_else(|| {
            Refusal(ErrorBody::new(
                ErrorCode::InvalidRequest,
                format!("the {name} of a page must be a whole number"),
            ))
        })?;
    }
    Ok((offset, limit))
}

/// The `after` and `limit` of a transcript page's query string: whole
/// numbers when present, else 0 and [`DEFAULT_TRANSCRIPT_PAGE_ITEMS`]; a
/// `limit` of 0 is refused and a greater one than
/// [`MAX_TRANSCRIPT_PAGE_ITEMS`] lowered to it; other parameters are
/// ignored.
fn transcript_range(query: Option<&str>) -> Result<(u64, u64), Refusal> {
    let mut after = 0;
    let mut limit = DEFAULT_TRANSCRIPT_PAGE_ITEMS;
    for pair in query.unwrap_or_default().split('&') {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let target = match name {
            TRANSCRIPT_AFTER_PARAM => &mut after,
            TRANSCRIPT_LIMIT_PARAM => &mut limit,
            _ => continue,
        };
        *target = whole_number(value).ok_or_else(|| {
            Refusal(ErrorBody::new(
                ErrorCode::InvalidRequest,
                format!("the {name} of a transcript page must be a whole number"),
            ))
        })?;
    }
    if limit == 0 {
        return Err(Refusal(ErrorBody::new(
            ErrorCode::InvalidRequest,
            format!("the {TRANSCRIPT_LIMIT_PARAM} of a transcript page is at least 1"),
        )));
    }
    Ok((after, limit.min(MAX_TRANSCRIPT_PAGE_ITEMS)))
}

/// Whether the query string of a list of approvals asks for the pending
/// ones only, with `state=pending`; another value of `state` is refused and
/// other parameters are ignored.
fn pending_only(query: Option<&str>) -> Result<bool, Refusal> {
    let mut pending_only = false;
    for pair in query.unwrap_or_default().split('&') {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        if name != APPROVAL_STATE_PARAM {
            continue;
        }
        if value != PENDING_APPROVAL_STATE {
            return Err(Refusal(ErrorBody::new(
                ErrorCode::InvalidRequest,
                format!(
                    "the {APPROVAL_STATE_PARAM} of a list of approvals is \
                     {PENDING_APPROVAL_STATE}, or absent for every approval"
                ),
            )));
        }
        pending_only = true;
    }
    Ok(pending_only)
}

/// The rows of history a terminal snapshot's query string asks for with
/// `scrollback`, a whole number lowered to [`MAX_SNAPSHOT_SCROLLBACK_ROWS`],
/// or `None` without it; other parameters are ignored.
fn scrollback_rows(query: Option<&str>) -> Result<Option<u64>, Refusal> {
    let mut rows = None;
    for pair in query.unwrap_or_default().split('&') {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        if name != TERMINAL_SCROLLBACK_PARAM {
            continue;
        }
        let asked = whole_number(value).ok_or_else(|| {
            Refusal(ErrorBody::new(
                ErrorCode::InvalidRequest,
                format!("the {TERMINAL_SCROLLBACK_PARAM} of a snapshot must be a whole number"),
            ))
        })?;
        rows = Some(asked.min(MAX_SNAPSHOT_SCROLLBACK_ROWS));
    }
    Ok(rows)
}

/// `text` as a whole number written with decimal digits only.
fn whole_number(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// The one ID of the path.
pub(super) fn path_id(id: Result<Path<String>, PathRejection>) -> Result<String, Refusal> {
    id.map(|Path(id)| id).map_err(|rejection| {
        Refusal(ErrorBody::new(
            ErrorCode::InvalidRequest,
            format!("the path is malformed: {}", rejection.body_text()),
        ))
    })
}

/// The idempotency key of a mutating request.
fn idempotency_key(headers: &HeaderMap) -> Result<IdempotencyKey, Refusal> {
    let Some(value) = headers.get(IDEMPOTENCY_KEY_HEADER) else {
        return Err(Refusal(ErrorBody::new(
            ErrorCode::MissingIdempotencyKey,
            "a mutating request needs an Idempotency-Key header",
        )));
    };
    value
        .to_str()
        .ok()
        .and_then(|text| IdempotencyKey::new(text).ok())
        .ok_or_else(|| Refusal(noetaxis_protocol::InvalidIdempotencyKey.to_error_body()))
}

/// The JSON body as `T`.
fn parse_body<T: DeserializeOwned>(body: Result<Bytes, BytesRejection>) -> Result<T, Refusal> {
    let body = body.map_err(|rejection| {
        Refusal(ErrorBody::new(
            ErrorCode::InvalidRequest,
            format!("the body cannot be read: {}", rejection.body_text()),
        ))
    })?;
    serde_json::from_slice(&body).map_err(|error| {
        Refusal(ErrorBody::new(
            ErrorCode::InvalidRequest,
            format!("the body is not the expected JSON: {error}"),
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_range_takes_whole_numbers_and_defaults() {
        assert_eq!(page_range(None).unwrap(), (0, DEFAULT_PAGE_LIMIT));
        assert_eq!(page_range(Some("")).unwrap(), (0, DEFAULT_PAGE_LIMIT));
        assert_eq!(
            page_range(Some("offset=16384&limit=100")).unwrap(),
            (16384, 100)
        );
        assert_eq!(page_range(Some("limit=7&other=x")).unwrap(), (0, 7));
        assert_eq!(page_range(Some("limit=0")).unwrap(), (0, 0));
        for query in [
            "offset=-1",
            "limit=",
            "limit=1.5",
            "offset=+3",
            "limit=ten",
            "offset",
        ] {
            let Refusal(refusal) = page_range(Some(query)).unwrap_err();
            assert_eq!(refusal.code, ErrorCode::InvalidRequest, "{query}");
        }
    }

    #[test]
    fn a_snapshot_takes_whole_rows_of_history_lowered_to_the_most() {
        for (query, rows) in [
            (None, None),
            (Some(""), None),
            (Some("other=x"), None),
            (Some("scrollback=0"), Some(0)),
            (Some("scrollback=200&other=x"), Some(200)),
            (
                Some("scrollback=99999999"),
                Some(MAX_SNAPSHOT_SCROLLBACK_ROWS),
            ),
        ] {
            assert_eq!(scrollback_rows(query).unwrap(), rows, "{query:?}");
        }
        for query in [
            "scrollback=",
            "scrollback=-1",
            "scrollback=1.5",
            "scrollback",
        ] {
            let Refusal(refusal) = scrollback_rows(Some(query)).unwrap_err();
            assert_eq!(refusal.code, ErrorCode::InvalidRequest, "{query}");
        }
    }

    #[test]
    fn a_transcript_page_takes_whole_numbers_a_positive_limit_and_defaults() {
        for (query, range) in [
            (None, (0, DEFAULT_TRANSCRIPT_PAGE_ITEMS)),
            (Some(""), (0, DEFAULT_TRANSCRIPT_PAGE_ITEMS)),
            (Some("after=7"), (7, DEFAULT_TRANSCRIPT_PAGE_ITEMS)),
            (Some("after=2&limit=3&other=x"), (2, 3)),
            (Some("limit=99999"), (0, MAX_TRANSCRIPT_PAGE_ITEMS)),
        ] {
            assert_eq!(transcript_range(query).unwrap(), range, "{query:?}");
        }
        for query in ["limit=0", "after=-1", "after=", "limit=1.5", "after"] {
            let Refusal(refusal) = transcript_range(Some(query)).unwrap_err();
            assert_eq!(refusal.code, ErrorCode::InvalidRequest, "{query}");
        }
    }

    #[test]
    fn a_list_of_approvals_is_narrowed_by_state_pending_only() {
        for (query, narrowed) in [
            (None, false),
            (Some(""), false),
            (Some("other=x"), false),
            (Some("state=pending"), true),
            (Some("other=x&state=pending"), true),
        ] {
            assert_eq!(pending_only(query).unwrap(), narrowed, "{query:?}");
        }
        for query in ["state=", "state=approved", "state=PENDING", "state"] {
            let Refusal(refusal) = pending_only(Some(query)).unwrap_err();
            assert_eq!(refusal.code, ErrorCode::InvalidRequest, "{query}");
        }
    }
}
