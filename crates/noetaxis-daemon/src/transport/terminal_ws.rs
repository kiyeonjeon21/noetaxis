//! The output stream of a terminal on a WebSocket:
//! `GET /v1/terminals/{terminal_id}/output` with an upgrade.
//!
//! The local token check of `auth`, or on the remote listener the device
//! credential check of `device`, runs before this route, as for the event
//! stream, so an upgrade without a valid credential is never upgraded; a
//! request to the route that is not a WebSocket upgrade is
//! `invalid_request`.
//! Following needs no terminal input grant: any client the listener admits
//! may follow any terminal.
//!
//! Once upgraded, each connection runs in its own task with its own
//! [`OutputStream`](crate::service::OutputStream) and queue, so a slow or
//! stuck client holds back nothing but itself:
//!
//! 1. The first message must be a `follow` within [`SUBSCRIBE_TIMEOUT`];
//!    its versions are negotiated as over HTTP.
//! 2. The service answers the offset: `following`, then the output as
//!    binary frames, each the 8-byte big-endian offset of its first byte and
//!    the bytes; or `resnapshot_required` and a close.
//! 3. The stream ends with a close whose code and reason are the
//!    [`DisconnectReason`] of the end, after the `ended`, `error` or
//!    `resnapshot_required` message that explains it, if any.
//!
//! A client that does not read cannot stall the stream: while a frame waits
//! for the socket, an end that wins over the queued output, such as the
//! client's queue filling up, still wins, and the close is written and its
//! reply awaited for at most [`WRITE_TIMEOUT`] before the connection is
//! dropped.
//! Messages from the client after the follow are ignored, except a close,
//! which ends the stream.
//!
//! On the remote listener, the stream also closes with `device_revoked` as
//! soon as the device it was opened with is revoked, like an event stream;
//! when the daemon shuts down it closes with `going_away`.
//! Each stream holds a [`Streaming`] ticket of the service until its close
//! is written and answered.

use std::sync::Arc;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::rejection::PathRejection;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use noetaxis_protocol::{
    DisconnectReason, ErrorBody, ErrorCode, Follow, Following, SUPPORTED_VERSIONS,
    TerminalClientMessage, TerminalServerMessage, encode_output_frame,
};
use tokio::time;

use super::Connection;
use super::device::AuthenticatedDevice;
use super::http::{Refusal, path_id};
use super::ws::{MAX_CLIENT_MESSAGE, SUBSCRIBE_TIMEOUT, WRITE_TIMEOUT, close, drain, revocation};
use crate::id::DeviceId;
use crate::service::{FollowAnswer, OutputEnd, OutputNext, Service, Streaming};

/// The upgrade of the output stream of the terminal in the path, for the
/// device the request authenticated as on the remote listener, if any.
pub(super) async fn output(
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
                    "the output stream needs a WebSocket upgrade: {}",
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

/// Serves one output stream to its end and closes it, holding `streaming`
/// until then.
async fn follow(
    mut socket: WebSocket,
    service: Arc<Service>,
    terminal_id: String,
    device: Option<DeviceId>,
    streaming: Streaming,
) {
    let revoked = revocation(&service, device.as_ref());
    tokio::pin!(revoked);
    let reason = tokio::select! {
        biased;
        () = &mut revoked => Some(DisconnectReason::DeviceRevoked),
        reason = stream(&mut socket, &service, &terminal_id) => reason,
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
    terminal_id: &str,
) -> Option<DisconnectReason> {
    let follow = match first_message(socket).await {
        First::Follow(follow) => follow,
        First::Invalid(message) => {
            let refusal = ErrorBody::new(ErrorCode::InvalidRequest, message);
            send(socket, &TerminalServerMessage::Error(refusal)).await?;
            return Some(DisconnectReason::InvalidRequest);
        }
        First::Gone => return None,
    };
    let version = match noetaxis_protocol::negotiate(&follow.versions, SUPPORTED_VERSIONS) {
        Ok(version) => version,
        Err(refused) => {
            send(
                socket,
                &TerminalServerMessage::Error(refused.to_error_body()),
            )
            .await?;
            return Some(DisconnectReason::UnsupportedVersion);
        }
    };
    let mut output = match service.follow_terminal(terminal_id, follow.from).await {
        Ok(FollowAnswer::Following(output)) => output,
        Ok(FollowAnswer::ResnapshotRequired(answer)) => {
            send(socket, &TerminalServerMessage::ResnapshotRequired(answer)).await?;
            return Some(DisconnectReason::ResnapshotRequired);
        }
        Err(refusal) => {
            let reason = if refusal.code == ErrorCode::UnknownTerminal {
                DisconnectReason::UnknownTerminal
            } else {
                DisconnectReason::Internal
            };
            send(socket, &TerminalServerMessage::Error(refusal)).await?;
            return Some(reason);
        }
    };
    let following = TerminalServerMessage::Following(Following {
        version,
        from: output.from(),
        output_offset: output.output_offset(),
    });
    send(socket, &following).await?;

    loop {
        let next = tokio::select! {
            biased;
            next = output.next() => next,
            message = socket.recv() => match message {
                Some(Ok(Message::Close(_)) | Err(_)) | None => return None,
                // Anything else from the client is ignored.
                Some(Ok(_)) => continue,
            },
        };
        let chunk = match next {
            OutputNext::Output(chunk) => chunk,
            OutputNext::End(end) => return explain(socket, end).await,
        };
        let frame = Message::Binary(Bytes::from(encode_output_frame(chunk.offset, &chunk.bytes)));
        tokio::select! {
            biased;
            // A frame the socket has taken stays queued in it and goes out
            // before the close.
            end = output.ended() => return explain(socket, end).await,
            sent = socket.send(frame) => sent.ok()?,
        }
    }
}

/// Sends the message that explains `end`, if it has one, and answers the
/// reason to close with.
async fn explain(socket: &mut WebSocket, end: OutputEnd) -> Option<DisconnectReason> {
    match end {
        OutputEnd::Ended(ended) => {
            send(socket, &TerminalServerMessage::Ended(ended)).await?;
            Some(DisconnectReason::TerminalEnded)
        }
        OutputEnd::ResnapshotRequired(answer) => {
            send(socket, &TerminalServerMessage::ResnapshotRequired(answer)).await?;
            Some(DisconnectReason::ResnapshotRequired)
        }
        OutputEnd::GoingAway => Some(DisconnectReason::GoingAway),
        OutputEnd::Failed(error) => {
            send(socket, &TerminalServerMessage::Error(error)).await?;
            Some(DisconnectReason::Internal)
        }
    }
}

/// What the first message of a stream was.
enum First {
    Follow(Follow),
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
                    Ok(TerminalClientMessage::Follow(follow)) => First::Follow(follow),
                    Ok(TerminalClientMessage::Unknown) => First::Invalid(
                        "the first message of the output stream must be a follow".to_owned(),
                    ),
                    Err(error) => First::Invalid(format!(
                        "the first message is not a follow message: {error}"
                    )),
                },
                Message::Binary(_) => First::Invalid(
                    "the output stream takes a JSON text message first, not a binary one"
                        .to_owned(),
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
                "no follow message arrived within {} seconds",
                SUBSCRIBE_TIMEOUT.as_secs()
            ))
        })
}

/// Sends `message` as a text frame within [`WRITE_TIMEOUT`]; `None` when it
/// does not serialize or the connection failed or did not take it.
async fn send(socket: &mut WebSocket, message: &TerminalServerMessage) -> Option<()> {
    let frame = Message::Text(Utf8Bytes::from(serde_json::to_string(message).ok()?));
    time::timeout(WRITE_TIMEOUT, socket.send(frame))
        .await
        .ok()?
        .ok()
}
