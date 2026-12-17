//! The local token check every request passes before its route runs.
//!
//! It is a layer over the whole router, the fallback and the WebSocket
//! upgrade of the event stream included, so a request or an upgrade without
//! the local token is answered with 401 and `unauthenticated` and nothing
//! else happens.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use noetaxis_protocol::local::{AUTHORIZATION_HEADER, bearer_token};
use noetaxis_protocol::{ErrorBody, ErrorCode};

use super::http::Refusal;
use crate::local_auth::LocalToken;

/// Passes `request` on when its `Authorization` header is `Bearer` with the
/// local token, and refuses it otherwise.
pub(super) async fn require_token(
    State(token): State<Arc<LocalToken>>,
    request: Request,
    next: Next,
) -> Response {
    let presented = request
        .headers()
        .get(AUTHORIZATION_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(bearer_token);
    match presented {
        Some(presented) if token.verify(presented) => next.run(request).await,
        _ => Refusal(ErrorBody::new(
            ErrorCode::Unauthenticated,
            "the request carries no valid local token",
        ))
        .into_response(),
    }
}
