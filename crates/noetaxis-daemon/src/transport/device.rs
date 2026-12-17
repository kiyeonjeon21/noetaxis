//! The device credential check every request of the remote listener passes
//! before its route runs.
//!
//! It is a layer over the whole remote router, the fallback and the
//! WebSocket upgrade of the event stream included.
//! Only two requests pass without a credential: `POST` of the negotiation
//! path and `POST` of the enrollment path, whose body carries the
//! enrollment token instead.
//! Every other request must carry `Authorization: Device <id>.<secret>`,
//! which the service checks against the store on every request:
//!
//! - no `Authorization` header, another scheme (the local token's `Bearer`
//!   included), a malformed credential, an unknown device ID or a wrong
//!   secret is answered with 401 and `unauthenticated`, with
//!   `WWW-Authenticate: Device`;
//! - the right secret of a revoked device is answered with 401 and
//!   `device_revoked`;
//! - an accepted credential puts its [`AuthenticatedDevice`] into the
//!   request's extensions, where the event stream finds the device whose
//!   revocation ends it.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::header::WWW_AUTHENTICATE;
use axum::http::{HeaderValue, Method};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use noetaxis_protocol::local::{AUTHORIZATION_HEADER, NEGOTIATE_PATH};
use noetaxis_protocol::remote::{DEVICE_SCHEME, ENROLL_PATH, device_credential};
use noetaxis_protocol::{ErrorBody, ErrorCode};

use super::http::Refusal;
use crate::id::DeviceId;
use crate::service::Service;

/// The device a request of the remote listener authenticated as.
#[derive(Debug, Clone)]
pub(super) struct AuthenticatedDevice(pub(super) DeviceId);

/// Passes `request` on when it needs no credential or carries the valid
/// credential of an unrevoked device, and refuses it otherwise.
pub(super) async fn require_device(
    State(service): State<Arc<Service>>,
    mut request: Request,
    next: Next,
) -> Response {
    if needs_no_credential(&request) {
        return next.run(request).await;
    }
    let presented = request
        .headers()
        .get(AUTHORIZATION_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(device_credential)
        .map(|credential| {
            (
                credential.device_id.to_owned(),
                credential.secret.to_owned(),
            )
        });
    let authenticated = match presented {
        Some((device_id, secret)) => service.authenticate_device(&device_id, &secret).await,
        None => Err(ErrorBody::new(
            ErrorCode::Unauthenticated,
            "the request carries no valid device credential",
        )),
    };
    match authenticated {
        Ok(device) => {
            request.extensions_mut().insert(AuthenticatedDevice(device));
            next.run(request).await
        }
        Err(refusal) => {
            let unauthenticated = refusal.code == ErrorCode::Unauthenticated;
            let mut response = Refusal(refusal).into_response();
            if unauthenticated {
                response
                    .headers_mut()
                    .insert(WWW_AUTHENTICATE, HeaderValue::from_static(DEVICE_SCHEME));
            }
            response
        }
    }
}

/// Whether `request` is one of the two that pass without a credential.
fn needs_no_credential(request: &Request) -> bool {
    let path = request.uri().path();
    request.method() == Method::POST && (path == NEGOTIATE_PATH || path == ENROLL_PATH)
}

#[cfg(test)]
mod tests {
    use axum::body::Body;

    use super::*;

    fn request(method: Method, path: &str) -> Request {
        Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .unwrap()
    }

    #[test]
    fn only_the_negotiation_and_the_enrollment_pass_without_a_credential() {
        assert!(needs_no_credential(&request(Method::POST, NEGOTIATE_PATH)));
        assert!(needs_no_credential(&request(Method::POST, ENROLL_PATH)));
        for (method, path) in [
            (Method::GET, NEGOTIATE_PATH),
            (Method::GET, ENROLL_PATH),
            (Method::POST, "/v1/devices"),
            (Method::POST, "/v1/devices/enroll/"),
            (Method::POST, "/v1/workspaces"),
            (Method::GET, "/v1/workspaces"),
            (Method::GET, "/v1/workspaces/ws_x/events"),
        ] {
            assert!(
                !needs_no_credential(&request(method.clone(), path)),
                "{method} {path}"
            );
        }
    }
}
