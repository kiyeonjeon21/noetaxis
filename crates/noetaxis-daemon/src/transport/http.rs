//! The HTTP routes of protocol version 1: each one reads the path IDs, the
//! idempotency key of a mutating request and the JSON body, calls the
//! service, and answers its response as JSON or its refusal as an
//! [`ErrorBody`] with the status of the error's code.
//!
//! A body that is not the expected JSON is `invalid_request`, a mutating
//! request without a valid `Idempotency-Key` header is
//! `missing_idempotency_key`, and a path or a method the protocol does not
//! define is `not_found`, so every refusal is a structured error.

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{Path, State};
use axum::http::header::WWW_AUTHENTICATE;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use noetaxis_protocol::local::{
    ATTACH_SESSION_PATH, BEARER_SCHEME, CLOSE_SESSION_PATH, DETACH_SESSION_PATH,
    DISCOVER_SOURCE_PATH, EVENTS_PATH, IDEMPOTENCY_KEY_HEADER, NEGOTIATE_PATH, REMOVE_SOURCE_PATH,
    RENAME_WORKSPACE_PATH, SESSIONS_PATH, SNAPSHOT_PATH, SOURCE_PATH, SOURCES_PATH, WORKSPACE_PATH,
    WORKSPACES_PATH,
};
use noetaxis_protocol::{
    AttachResponse, CloseSessionResponse, CreateSessionRequest, CreateSessionResponse,
    CreateWorkspaceRequest, CreateWorkspaceResponse, DetachResponse, DiscoverSourceRequest,
    DiscoverSourceResponse, ErrorBody, ErrorCode, IdempotencyKey, ListSessionsResponse,
    ListSourcesResponse, ListWorkspacesResponse, NegotiateRequest, NegotiateResponse,
    RegisterSourceRequest, RegisterSourceResponse, RemoveSourceResponse, RenameWorkspaceRequest,
    RenameWorkspaceResponse, ShowSourceResponse, ShowWorkspaceResponse, Snapshot,
};
use serde::de::DeserializeOwned;

use super::Connection;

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

/// The routes of protocol version 1, the event stream of `ws` included,
/// without the local token check.
pub(super) fn router() -> Router<Connection> {
    Router::new()
        .route(NEGOTIATE_PATH, post(negotiate))
        .route(WORKSPACES_PATH, get(list_workspaces).post(create_workspace))
        .route(WORKSPACE_PATH, get(show_workspace))
        .route(RENAME_WORKSPACE_PATH, post(rename_workspace))
        .route(SESSIONS_PATH, get(list_sessions).post(create_session))
        .route(SNAPSHOT_PATH, get(snapshot))
        .route(EVENTS_PATH, get(super::ws::events))
        .route(CLOSE_SESSION_PATH, post(close_session))
        .route(ATTACH_SESSION_PATH, post(attach))
        .route(DETACH_SESSION_PATH, post(detach))
        .route(SOURCES_PATH, get(list_sources).post(register_source))
        .route(SOURCE_PATH, get(show_source))
        .route(REMOVE_SOURCE_PATH, post(remove_source))
        .route(DISCOVER_SOURCE_PATH, post(discover_source))
        .fallback(not_found)
        .method_not_allowed_fallback(not_found)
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

async fn close_session(
    State(connection): State<Connection>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
) -> Reply<CloseSessionResponse> {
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
    let id = path_id(id)?;
    let key = idempotency_key(&headers)?;
    let request: RegisterSourceRequest = parse_body(body)?;
    Ok(Json(
        connection
            .service
            .register_source(&id, &key, request)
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
