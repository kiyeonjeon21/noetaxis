//! The event stream on a WebSocket: `GET /v1/workspaces/{workspace_id}/events`
//! with an upgrade.
//! The output stream of a terminal, in `terminal_ws`, shares its timeouts,
//! its close and its revocation watch.
//!
//! The local token check of `auth`, or on the remote listener the device
//! credential check of `device`, runs before this route, so an upgrade
//! without a valid credential is answered 401 with `unauthenticated`, or
//! `device_revoked` for a revoked device, and never upgraded.
//! A request to the route that is not a WebSocket upgrade is
//! `invalid_request`.
//!
//! Once upgraded, each connection runs in its own task with its own
//! [`Subscription`](crate::service::Subscription) and queue, so a slow or
//! stuck client holds back nothing but itself:
//!
//! 1. The first message must be a `subscribe` within [`SUBSCRIBE_TIMEOUT`];
//!    its versions are negotiated as over HTTP.
//! 2. The service answers the cursor: `subscribed`, then every event as an
//!    `event` message in a text frame; or `resnapshot_required` and a close.
//! 3. The stream ends with a close whose code and reason are the
//!    [`DisconnectReason`] of the end, sent after the `error` or
//!    `resnapshot_required` message that explains it, if any.
//!
//! A client that does not read cannot stall the stream: while an event
//! frame waits for the socket, the end of the subscription, such as
//! [`StreamEnd::SlowConsumer`], still wins, and the close is written and its
//! reply awaited for at most [`WRITE_TIMEOUT`] before the connection is
//! dropped.
//! Messages from the client after the subscription are ignored, except a
//! close, which ends the stream.
//!
//! On the remote listener, the stream also waits on the revocation of the
//! device it was opened with (see "The revocation watch" in
//! [`crate::service::devices`]): once the device is revoked, by this daemon
//! or by `noetaxisd device revoke` beside it, the stream is closed at once
//! with the reason `device_revoked`, before any event still queued.
//! A stream of the local listener, or of another device, is not affected.
//!
//! When the daemon shuts down, the subscription sends every event committed
//! before it and then ends with [`StreamEnd::GoingAway`], which closes the
//! stream with the code 1001 and the reason `going_away`.
//! Each stream holds a [`Streaming`] ticket of the service until its close
//! is written and answered, so the shutdown waits for it.

use std::future::pending;
use std::sync::Arc;
use std::time::Duration;

use axum::Extension;
use axum::extract::rejection::PathRejection;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use noetaxis_protocol::{
    ClientMessage, DisconnectReason, ErrorBody, ErrorCode, EventFrame, SUPPORTED_VERSIONS,
    ServerMessage, Subscribe, Subscribed,
};
use tokio::time;

use super::Connection;
use super::device::AuthenticatedDevice;
use super::http::{Refusal, path_id};
use crate::id::DeviceId;
use crate::service::{Next, Service, StreamEnd, Streaming, SubscribeAnswer};

/// How long a new stream waits for its `subscribe` message.
pub const SUBSCRIBE_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the daemon waits for the socket to take a message other than an
/// event, and for a close to be written and answered, before it drops the
/// connection.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

/// The largest message a client may send; a subscription is a few dozen
/// bytes.
pub(super) const MAX_CLIENT_MESSAGE: usize = 64 * 1024;

/// The upgrade of the event stream of the workspace in the path, for the
/// device the request authenticated as on the remote listener, if any.
pub(super) async fn events(
    State(connection): State<Connection>,
    device: Option<Extension<AuthenticatedDevice>>,
    id: Result<Path<String>, PathRejection>,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let id = match path_id(id) {
        Ok(id) => id,
        Err(refusal) => return refusal.into_response(),
    };
    let upgrade = match upgrade {
        Ok(upgrade) => upgrade,
        Err(rejection) => {
            return Refusal(ErrorBody::new(
                ErrorCode::InvalidRequest,
                format!(
                    "the event stream needs a WebSocket upgrade: {}",
                    rejection.body_text()
                ),
            ))
            .into_response();
        }
    };
    let device = device.map(|Extension(AuthenticatedDevice(device))| device);
    let service = Arc::clone(&connection.service);
    let streaming = service.open_stream();
    upgrade
        .max_message_size(MAX_CLIENT_MESSAGE)
        .max_frame_size(MAX_CLIENT_MESSAGE)
        .on_upgrade(move |socket| follow(socket, service, id, device, streaming))
}

/// Serves one stream to its end and closes it, holding `streaming` until
/// then.
async fn follow(
    mut socket: WebSocket,
    service: Arc<Service>,
    workspace_id: String,
    device: Option<DeviceId>,
    streaming: Streaming,
) {
    let revoked = revocation(&service, device.as_ref());
    tokio::pin!(revoked);
    let reason = tokio::select! {
        biased;
        () = &mut revoked => Some(DisconnectReason::DeviceRevoked),
        reason = stream(&mut socket, &service, &workspace_id) => reason,
    };
    match reason {
        Some(reason) => close(&mut socket, reason).await,
        None => drain(&mut socket).await,
    }
    drop(streaming);
}

/// Serves the stream and answers the reason to close it with, or `None`
/// when the client closed it or the connection failed.
async fn stream(
    socket: &mut WebSocket,
    service: &Service,
    workspace_id: &str,
) -> Option<DisconnectReason> {
    let subscribe = match first_message(socket).await {
        First::Subscribe(subscribe) => subscribe,
        First::Invalid(message) => {
            let refusal = ErrorBody::new(ErrorCode::InvalidRequest, message);
            send(socket, &ServerMessage::Error(refusal)).await?;
            return Some(DisconnectReason::InvalidRequest);
        }
        First::Gone => return None,
    };
    let version = match noetaxis_protocol::negotiate(&subscribe.versions, SUPPORTED_VERSIONS) {
        Ok(version) => version,
        Err(refused) => {
            send(socket, &ServerMessage::Error(refused.to_error_body())).await?;
            return Some(DisconnectReason::UnsupportedVersion);
        }
    };
    let mut subscription = match service.subscribe(workspace_id, subscribe.after).await {
        Ok(SubscribeAnswer::Following(subscription)) => subscription,
        Ok(SubscribeAnswer::ResnapshotRequired(answer)) => {
            send(socket, &ServerMessage::ResnapshotRequired(answer)).await?;
            return Some(DisconnectReason::ResnapshotRequired);
        }
        Err(refusal) => {
            let reason = if refusal.code == ErrorCode::UnknownWorkspace {
                DisconnectReason::UnknownWorkspace
            } else {
                DisconnectReason::Internal
            };
            send(socket, &ServerMessage::Error(refusal)).await?;
            return Some(reason);
        }
    };
    let subscribed = ServerMessage::Subscribed(Subscribed {
        version,
        after: subscription.after(),
        latest_seq: subscription.latest_seq(),
    });
    send(socket, &subscribed).await?;

    loop {
        let next = tokio::select! {
            biased;
            next = subscription.next() => next,
            message = socket.recv() => match message {
                Some(Ok(Message::Close(_)) | Err(_)) | None => return None,
                // Anything else from the client is ignored.
                Some(Ok(_)) => continue,
            },
        };
        let event = match next {
            Next::Event(event) => event,
            Next::End(end) => return explain(socket, end).await,
        };
        let frame = text(&ServerMessage::Event(EventFrame { event }))?;
        tokio::select! {
            biased;
            // A frame the socket has taken stays queued in it and goes out
            // before the close.
            end = subscription.ended() => return explain(socket, end).await,
            sent = socket.send(frame) => sent.ok()?,
        }
    }
}

/// Resolves once `device`, the device the stream was opened with, is
/// revoked; never for a stream of the local listener.
pub(super) async fn revocation(service: &Service, device: Option<&DeviceId>) {
    match device {
        Some(device) => service.revoked(device).await,
        None => pending().await,
    }
}

/// Sends the message that explains `end`, if it has one, and answers the
/// reason to close with.
async fn explain(socket: &mut WebSocket, end: StreamEnd) -> Option<DisconnectReason> {
    let reason = end.reason();
    match end {
        // More frames would only wait behind the ones it does not read.
        StreamEnd::SlowConsumer => {}
        // Every event committed before it was sent.
        StreamEnd::GoingAway => {}
        StreamEnd::ResnapshotRequired(answer) => {
            send(socket, &ServerMessage::ResnapshotRequired(answer)).await?;
        }
        StreamEnd::Failed(error) => send(socket, &ServerMessage::Error(error)).await?,
    }
    Some(reason)
}

/// What the first message of a stream was.
enum First {
    Subscribe(Subscribe),
    Invalid(String),
    Gone,
}

/// Reads the first message, skipping pings and pongs.
async fn first_message(socket: &mut WebSocket) -> First {
    let read = async {
        loop {
            let message = match socket.recv().await {
                Some(Ok(message)) => message,
                Some(Err(_)) | None => return First::Gone,
            };
            return match message {
                Message::Text(text) => match serde_json::from_str(text.as_str()) {
                    Ok(ClientMessage::Subscribe(subscribe)) => First::Subscribe(subscribe),
                    Ok(_) => First::Invalid(
                        "the first message of the event stream must be a subscribe".to_owned(),
                    ),
                    Err(error) => First::Invalid(format!(
                        "the first message is not a subscribe message: {error}"
                    )),
                },
                Message::Binary(_) => First::Invalid(
                    "the event stream takes JSON text messages, not binary ones".to_owned(),
                ),
                Message::Ping(_) | Message::Pong(_) => continue,
                Message::Close(_) => First::Gone,
            };
        }
    };
    time::timeout(SUBSCRIBE_TIMEOUT, read)
        .await
        .unwrap_or_else(|_| {
            First::Invalid(format!(
                "no subscribe message arrived within {} seconds",
                SUBSCRIBE_TIMEOUT.as_secs()
            ))
        })
}

/// `message` as a text frame, or `None` when it does not serialize.
fn text(message: &ServerMessage) -> Option<Message> {
    serde_json::to_string(message)
        .ok()
        .map(|text| Message::Text(Utf8Bytes::from(text)))
}

/// Sends `message` within [`WRITE_TIMEOUT`]; `None` when the connection
/// failed or did not take it.
async fn send(socket: &mut WebSocket, message: &ServerMessage) -> Option<()> {
    let frame = text(message)?;
    time::timeout(WRITE_TIMEOUT, socket.send(frame))
        .await
        .ok()?
        .ok()
}

/// Closes the stream with `reason`: writes the close and reads until the
/// client's reply, for at most [`WRITE_TIMEOUT`].
pub(super) async fn close(socket: &mut WebSocket, reason: DisconnectReason) {
    let frame = CloseFrame {
        code: reason.close_code(),
        reason: Utf8Bytes::from_static(reason.as_str()),
    };
    // A client that does not take the close in time loses the connection
    // without it.
    let _ = time::timeout(WRITE_TIMEOUT, async {
        if socket.send(Message::Close(Some(frame))).await.is_ok() {
            while let Some(Ok(_)) = socket.recv().await {}
        }
    })
    .await;
}

/// Reads until the connection ends, which writes the reply to a client's
/// close, for at most [`WRITE_TIMEOUT`].
pub(super) async fn drain(socket: &mut WebSocket) {
    let _ = time::timeout(WRITE_TIMEOUT, async {
        while let Some(Ok(_)) = socket.recv().await {}
    })
    .await;
}
