//! Events and the event stream of a workspace.
//!
//! Every committed state transition of a workspace, or of a session, block,
//! source, query, artifact, approval, terminal or Agent block in it, is one
//! [`Event`] with the next number of the workspace's sequence.
//! A terminal's output is never an event: it travels on the terminal's own
//! output stream ([`crate::terminal`]).
//! A client follows a workspace by opening its event stream, a WebSocket,
//! and sending [`ClientMessage::Subscribe`] with the versions it speaks and
//! the sequence number it has seen; the daemon answers
//! [`ServerMessage::Subscribed`], replays every later event it retains in
//! order and then sends new events as they commit.
//! A cursor outside the retained events is answered with
//! [`ServerMessage::ResnapshotRequired`], and a client that does not keep up
//! is disconnected with [`DisconnectReason::SlowConsumer`].
//! On the remote listener, the stream of a device that is revoked while it
//! is open is closed with [`DisconnectReason::DeviceRevoked`].
//! The output stream of a terminal closes with the same reasons, and with
//! [`DisconnectReason::UnknownTerminal`] and
//! [`DisconnectReason::TerminalEnded`] of its own.
//!
//! Compatibility: a message of a type this crate does not know parses as
//! [`ServerMessage::Unknown`] or [`ClientMessage::Unknown`], and an event of a
//! type it does not know parses with [`EventType::Unknown`]; a client skips
//! both and keeps reading.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{ErrorBody, ErrorCode};
use crate::version::ProtocolVersion;

/// What a state transition did.
///
/// A type this crate does not know, sent by a newer daemon, deserializes to
/// [`EventType::Unknown`] with its text kept.
///
/// The events of an agent query ([`AgentQueryRequest`]) carry one more
/// payload field, `attribution`, the query's
/// [`Attribution`](crate::message::Attribution): its SQL block's and its
/// Table block's `block.created`, each of its `query.*` events and its
/// `artifact.created`.
/// No event of any other request has the field.
///
/// [`AgentQueryRequest`]: crate::message::AgentQueryRequest
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum EventType {
    /// A workspace was created; the payload has its `name`.
    WorkspaceCreated,
    /// A workspace was renamed; the payload has the name `from` and `to`.
    WorkspaceRenamed,
    /// A session was created; the payload is empty.
    SessionCreated,
    /// A session was closed; the payload is empty.
    SessionClosed,
    /// A block was created; the payload has its `session_id`, `block_type`,
    /// `lifecycle` and `version`.
    BlockCreated,
    /// A block's configuration changed; the payload has the new `version`.
    BlockConfigUpdated,
    /// A block's lifecycle state changed; the payload has the state `from`
    /// and `to` and the new `version`.
    BlockStateChanged,
    /// A source was registered; the payload has its `name` and `kind`.
    SourceRegistered,
    /// A source was removed; the payload has its `name` and `kind`.
    SourceRemoved,
    /// A source was discovered; the payload has the recorded `revision` and
    /// the counts of `tables` and `relationships`.
    SourceDiscovered,
    /// A query was created in the `queued` state; the payload has its
    /// `block_id`, `source_id` and `state` and its SQL block's new
    /// `block_lifecycle` and `block_version`.
    QueryQueued,
    /// A query started running; the payload has its `block_id` and `state`
    /// and its SQL block's new `block_lifecycle` and `block_version`.
    QueryRunning,
    /// A query completed; the payload has its `block_id`, `state`,
    /// `block_lifecycle` and `block_version`, the `artifact_id` and
    /// `table_block_id` of its result and the result's `row_count`.
    QueryCompleted,
    /// A query failed; the payload has its `block_id`, `state`,
    /// `block_lifecycle` and `block_version` and the `error_code`.
    QueryFailed,
    /// A query was cancelled; the payload has its `block_id`, `state`,
    /// `block_lifecycle` and `block_version`.
    QueryCancelled,
    /// A query was interrupted by a stop of the daemon; the payload has its
    /// `block_id`, `state`, `block_lifecycle` and `block_version`.
    QueryInterrupted,
    /// An artifact was recorded; the payload has its `query_id`, `block_id`,
    /// `row_count`, `byte_size` and `truncated`.
    ArtifactCreated,
    /// An artifact was deleted; the payload has its `query_id` and the
    /// `table_block_id` and new `table_block_version` of the table block
    /// that showed it.
    ArtifactDeleted,
    /// An approval was requested; the payload has the `approval`, an
    /// [`Approval`](crate::message::Approval) in the `pending` state.
    ApprovalRequested,
    /// An approval was approved; the payload has the `approval` as it is
    /// after the decision, with its decider.
    ApprovalApproved,
    /// An approval was denied, by a person or by its timeout; the payload has
    /// the `approval` as it is after the decision, whose `decided_by` has the
    /// kind `timeout` for a timeout.
    ApprovalDenied,
    /// A terminal's process ended and was reaped; the payload has the
    /// terminal's `state`, `exit_status`, `exit_reason` and final
    /// `output_offset`, and its block's new `block_lifecycle` and
    /// `block_version`.
    TerminalExited,
    /// A stop of the daemon ended a terminal; the payload has the same
    /// fields as [`EventType::TerminalExited`], `exit_status` null when the
    /// daemon did not see the process end.
    TerminalInterrupted,
    /// A terminal took a new size; the payload has its `rows` and `cols`.
    TerminalResized,
    /// An Agent block started a turn for a message or a resume; the payload
    /// has the state it left as `from`, its `state`, `running`, and its
    /// block's new `block_lifecycle` and `block_version`.
    AgentTurnStarted,
    /// An item was appended to an Agent block's transcript; the payload has
    /// the `item`, an [`AgentTranscriptItem`](crate::agent::AgentTranscriptItem).
    AgentItemAppended,
    /// The daemon recorded the Claude Code session ID of an Agent block from
    /// Claude Code's output; the payload has the `claude_code_session_id`.
    AgentSessionRecorded,
    /// An Agent block's turn ended; the payload has the state it left as
    /// `from`, its `state`, `idle` or `failed`, its `state_reason`, the
    /// turn's `result`, an [`AgentTurnResult`](crate::agent::AgentTurnResult)
    /// or null when it ended without one, and its block's new
    /// `block_lifecycle` and `block_version`.
    AgentTurnEnded,
    /// A stop of the daemon ended an Agent block's turn; the payload has
    /// `from`, its `state`, `interrupted`, its `state_reason`,
    /// `daemon_shutdown` or `daemon_restart`, and its block's new
    /// `block_lifecycle` and `block_version`.
    AgentInterrupted,
    /// A type this crate does not know; a client skips the event.
    Unknown(String),
}

impl EventType {
    /// Every type this crate knows, in declaration order.
    pub const KNOWN: [Self; 29] = [
        Self::WorkspaceCreated,
        Self::WorkspaceRenamed,
        Self::SessionCreated,
        Self::SessionClosed,
        Self::BlockCreated,
        Self::BlockConfigUpdated,
        Self::BlockStateChanged,
        Self::SourceRegistered,
        Self::SourceRemoved,
        Self::SourceDiscovered,
        Self::QueryQueued,
        Self::QueryRunning,
        Self::QueryCompleted,
        Self::QueryFailed,
        Self::QueryCancelled,
        Self::QueryInterrupted,
        Self::ArtifactCreated,
        Self::ArtifactDeleted,
        Self::ApprovalRequested,
        Self::ApprovalApproved,
        Self::ApprovalDenied,
        Self::TerminalExited,
        Self::TerminalInterrupted,
        Self::TerminalResized,
        Self::AgentTurnStarted,
        Self::AgentItemAppended,
        Self::AgentSessionRecorded,
        Self::AgentTurnEnded,
        Self::AgentInterrupted,
    ];

    /// The type as it is written on the wire, the same text the daemon's
    /// store records.
    pub fn as_str(&self) -> &str {
        match self {
            Self::WorkspaceCreated => "workspace.created",
            Self::WorkspaceRenamed => "workspace.renamed",
            Self::SessionCreated => "session.created",
            Self::SessionClosed => "session.closed",
            Self::BlockCreated => "block.created",
            Self::BlockConfigUpdated => "block.config_updated",
            Self::BlockStateChanged => "block.state_changed",
            Self::SourceRegistered => "source.registered",
            Self::SourceRemoved => "source.removed",
            Self::SourceDiscovered => "source.discovered",
            Self::QueryQueued => "query.queued",
            Self::QueryRunning => "query.running",
            Self::QueryCompleted => "query.completed",
            Self::QueryFailed => "query.failed",
            Self::QueryCancelled => "query.cancelled",
            Self::QueryInterrupted => "query.interrupted",
            Self::ArtifactCreated => "artifact.created",
            Self::ArtifactDeleted => "artifact.deleted",
            Self::ApprovalRequested => "approval.requested",
            Self::ApprovalApproved => "approval.approved",
            Self::ApprovalDenied => "approval.denied",
            Self::TerminalExited => "terminal.exited",
            Self::TerminalInterrupted => "terminal.interrupted",
            Self::TerminalResized => "terminal.resized",
            Self::AgentTurnStarted => "agent.turn_started",
            Self::AgentItemAppended => "agent.item_appended",
            Self::AgentSessionRecorded => "agent.session_recorded",
            Self::AgentTurnEnded => "agent.turn_ended",
            Self::AgentInterrupted => "agent.interrupted",
            Self::Unknown(text) => text,
        }
    }

    /// The type written on the wire as `text`, or [`EventType::Unknown`].
    pub fn parse(text: &str) -> Self {
        Self::KNOWN
            .into_iter()
            .find(|event_type| event_type.as_str() == text)
            .unwrap_or_else(|| Self::Unknown(text.to_owned()))
    }

    /// Whether this crate knows the type; a client skips an event whose type
    /// it does not know.
    pub fn is_known(&self) -> bool {
        !matches!(self, Self::Unknown(_))
    }
}

impl From<String> for EventType {
    fn from(text: String) -> Self {
        Self::parse(&text)
    }
}

impl From<EventType> for String {
    fn from(event_type: EventType) -> Self {
        match event_type {
            EventType::Unknown(text) => text,
            known => known.as_str().to_owned(),
        }
    }
}

impl fmt::Display for EventType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The record of one committed state transition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    /// Its number in the workspace's sequence: 1 for the workspace's
    /// creation, one more for each next event, with no gap.
    pub seq: u64,
    /// Its `evt_` ID.
    pub id: String,
    /// What the transition did.
    #[serde(rename = "type")]
    pub event_type: EventType,
    /// The ID of the workspace, session, block, source, query, artifact,
    /// approval, terminal or Agent block the transition changed.
    pub subject_id: String,
    /// The details of the transition, a JSON object whose keys the type
    /// defines.
    pub payload: Value,
    /// When it was recorded, in Unix milliseconds.
    pub recorded_at: i64,
}

/// The body of a subscription: the first message a client sends on the
/// event stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subscribe {
    /// The versions the client speaks, negotiated as over HTTP.
    pub versions: Vec<ProtocolVersion>,
    /// The cursor: the sequence number of the last event the client has, 0
    /// for none. The daemon sends the events after it.
    pub after: u64,
}

/// A message a client sends on the event stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    /// Starts the stream from a cursor.
    Subscribe(Subscribe),
    /// A message type this crate does not know.
    #[serde(other)]
    Unknown,
}

/// The daemon's acknowledgement of a subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subscribed {
    /// The negotiated version.
    pub version: ProtocolVersion,
    /// The cursor the stream starts after, as subscribed.
    pub after: u64,
    /// The workspace's latest sequence number when the subscription was
    /// accepted: the events up to it are replayed, the later ones are live.
    pub latest_seq: u64,
}

/// One event on the stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventFrame {
    /// The event.
    pub event: Event,
}

/// The answer to a cursor outside the retained events: the client has to
/// take a new snapshot and follow from its sequence number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResnapshotRequired {
    /// The lowest sequence number the daemon still holds an event for; a
    /// cursor of at least one less than it can be followed.
    pub first_available_seq: u64,
    /// The workspace's latest sequence number.
    pub latest_seq: u64,
}

impl ResnapshotRequired {
    /// The same answer as a structured error, for a client that reports it.
    pub fn to_error_body(&self) -> ErrorBody {
        ErrorBody::new(
            ErrorCode::ResnapshotRequired,
            format!(
                "the cursor is outside the retained events {}..={}; take a new snapshot",
                self.first_available_seq, self.latest_seq
            ),
        )
        .with_retained_range(self.first_available_seq, self.latest_seq)
    }
}

/// A message the daemon sends on the event stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    /// The subscription was accepted.
    Subscribed(Subscribed),
    /// The next event.
    Event(EventFrame),
    /// The cursor is outside the retained events; the stream closes next.
    ResnapshotRequired(ResnapshotRequired),
    /// The subscription was refused; the stream closes next.
    Error(ErrorBody),
    /// A message type this crate does not know; a client skips it.
    #[serde(other)]
    Unknown,
}

/// Why the daemon closed an event stream or a terminal's output stream, sent
/// as the WebSocket close code and, as [`DisconnectReason::as_str`], the
/// close reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisconnectReason {
    /// The client did not read its events fast enough and its buffer filled.
    SlowConsumer,
    /// The cursor is outside the retained events, or, on a terminal's output
    /// stream, the offset is outside the retained output or the client did
    /// not keep up.
    ResnapshotRequired,
    /// The client offered no supported protocol version.
    UnsupportedVersion,
    /// The workspace does not exist.
    UnknownWorkspace,
    /// The client sent a message the daemon does not expect.
    InvalidRequest,
    /// The daemon is stopping; it sent every event it committed before the
    /// close.
    GoingAway,
    /// The daemon failed.
    Internal,
    /// The device the stream was opened with was revoked; the stream is
    /// closed without a restart of the daemon, and every later request with
    /// the device's credential is refused with `device_revoked`.
    DeviceRevoked,
    /// The terminal of an output stream does not exist.
    UnknownTerminal,
    /// The terminal of an output stream left `running`, and every byte of
    /// its output was sent.
    TerminalEnded,
}

impl DisconnectReason {
    /// Every reason, in declaration order.
    pub const ALL: [Self; 10] = [
        Self::SlowConsumer,
        Self::ResnapshotRequired,
        Self::UnsupportedVersion,
        Self::UnknownWorkspace,
        Self::InvalidRequest,
        Self::GoingAway,
        Self::Internal,
        Self::DeviceRevoked,
        Self::UnknownTerminal,
        Self::TerminalEnded,
    ];

    /// The WebSocket close code: the standard `1001` and `1011` where they
    /// fit, otherwise a code of the private range 4000 to 4999, from `4000`
    /// for `slow_consumer` to `4007` for `terminal_ended`.
    pub fn close_code(self) -> u16 {
        match self {
            Self::SlowConsumer => 4000,
            Self::ResnapshotRequired => 4001,
            Self::UnsupportedVersion => 4002,
            Self::UnknownWorkspace => 4003,
            Self::InvalidRequest => 4004,
            Self::GoingAway => 1001,
            Self::Internal => 1011,
            Self::DeviceRevoked => 4005,
            Self::UnknownTerminal => 4006,
            Self::TerminalEnded => 4007,
        }
    }

    /// The reason the close code stands for, if it is one of this crate's.
    pub fn from_close_code(code: u16) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|reason| reason.close_code() == code)
    }

    /// The close reason text.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SlowConsumer => "slow_consumer",
            Self::ResnapshotRequired => "resnapshot_required",
            Self::UnsupportedVersion => "unsupported_version",
            Self::UnknownWorkspace => "unknown_workspace",
            Self::InvalidRequest => "invalid_request",
            Self::GoingAway => "going_away",
            Self::Internal => "internal",
            Self::DeviceRevoked => "device_revoked",
            Self::UnknownTerminal => "unknown_terminal",
            Self::TerminalEnded => "terminal_ended",
        }
    }
}

impl fmt::Display for DisconnectReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn event(event_type: &str) -> Value {
        json!({
            "seq": 3,
            "id": "evt_01jfz8m7r1n5c2h3k4p5q6r7s8",
            "type": event_type,
            "subject_id": "ses_01jfz8m7r1n5c2h3k4p5q6r7s9",
            "payload": {},
            "recorded_at": 1_766_000_000_000_i64,
        })
    }

    #[test]
    fn known_event_types_round_trip_with_the_store_names() {
        let names = [
            "workspace.created",
            "workspace.renamed",
            "session.created",
            "session.closed",
            "block.created",
            "block.config_updated",
            "block.state_changed",
            "source.registered",
            "source.removed",
            "source.discovered",
            "query.queued",
            "query.running",
            "query.completed",
            "query.failed",
            "query.cancelled",
            "query.interrupted",
            "artifact.created",
            "artifact.deleted",
            "approval.requested",
            "approval.approved",
            "approval.denied",
            "terminal.exited",
            "terminal.interrupted",
            "terminal.resized",
            "agent.turn_started",
            "agent.item_appended",
            "agent.session_recorded",
            "agent.turn_ended",
            "agent.interrupted",
        ];
        assert_eq!(names.len(), EventType::KNOWN.len());
        for (event_type, name) in EventType::KNOWN.into_iter().zip(names) {
            assert_eq!(event_type.as_str(), name);
            assert!(event_type.is_known());
            let parsed: Event = serde_json::from_value(event(name)).unwrap();
            assert_eq!(parsed.event_type, event_type);
            assert_eq!(serde_json::to_value(&parsed).unwrap(), event(name));
        }
    }

    #[test]
    fn a_timeout_denial_is_an_approval_denied_event_whose_approval_names_the_timeout() {
        use crate::message::{Approval, ApprovalDecider, ApprovalState};

        let mut denied = event("approval.denied");
        denied["subject_id"] = json!("apr_01jfz8m7r1n5c2h3k4p5q6r7sh");
        denied["payload"] = json!({"approval": {
            "id": "apr_01jfz8m7r1n5c2h3k4p5q6r7sh",
            "workspace_id": "ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
            "session_id": "ses_01jfz8m7r1n5c2h3k4p5q6r7s9",
            "requester": {
                "kind": "agent",
                "principal": {"type": "local_owner"},
                "workspace_id": "ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
                "session_id": "ses_01jfz8m7r1n5c2h3k4p5q6r7s9",
                "client": null,
            },
            "block_id": null,
            "action": {
                "kind": "semantic_correction",
                "source_id": "src_01jfz8m7r1n5c2h3k4p5q6r7sb",
                "relationship_key": "payments.user_id->users.id",
                "verdict": "rejected",
                "reason": null,
            },
            "state": "denied",
            "decided_by": {"kind": "timeout"},
            "requested_at": 10,
            "expires_at": 310,
            "decided_at": 310,
        }});
        let parsed: Event = serde_json::from_value(denied.clone()).unwrap();
        assert_eq!(parsed.event_type, EventType::ApprovalDenied);
        assert_eq!(serde_json::to_value(&parsed).unwrap(), denied);
        let approval: Approval =
            serde_json::from_value(parsed.payload["approval"].clone()).unwrap();
        assert_eq!(approval.state, ApprovalState::Denied);
        assert_eq!(approval.decided_by, Some(ApprovalDecider::Timeout));
        assert_eq!(approval.decided_at, Some(approval.expires_at));
    }

    #[test]
    fn an_unknown_event_type_deserializes_to_the_skip_variant_and_round_trips() {
        let parsed: Event = serde_json::from_value(event("block.archived")).unwrap();
        assert_eq!(
            parsed.event_type,
            EventType::Unknown("block.archived".to_owned())
        );
        assert!(!parsed.event_type.is_known());
        assert_eq!(
            serde_json::to_value(&parsed).unwrap(),
            event("block.archived")
        );
    }

    #[test]
    fn a_stream_with_unknown_messages_and_event_types_keeps_the_known_events() {
        let frames = [
            json!({"type": "subscribed", "version": 1, "after": 2, "latest_seq": 5}),
            json!({"type": "event", "event": event("session.created")}),
            json!({"type": "heartbeat", "at": 17}),
            json!({"type": "event", "event": event("block.archived")}),
            json!({"type": "event", "event": event("session.closed"), "trace": "x"}),
        ];
        let mut kept = Vec::new();
        for frame in frames {
            match serde_json::from_value::<ServerMessage>(frame).unwrap() {
                ServerMessage::Event(EventFrame { event }) if event.event_type.is_known() => {
                    kept.push(event.event_type);
                }
                ServerMessage::Subscribed(subscribed) => assert_eq!(subscribed.latest_seq, 5),
                ServerMessage::Event(_) | ServerMessage::Unknown => {}
                other => panic!("unexpected message {other:?}"),
            }
        }
        assert_eq!(kept, [EventType::SessionCreated, EventType::SessionClosed]);
    }

    #[test]
    fn stream_messages_ignore_unknown_fields() {
        let event: Event = serde_json::from_value(json!({
            "seq": 1, "id": "evt_x", "type": "workspace.created", "subject_id": "ws_x",
            "payload": {"name": "a"}, "recorded_at": 5, "workspace_id": "ws_x", "actor": "y",
        }))
        .unwrap();
        assert_eq!(event.seq, 1);
        let subscribe: ClientMessage = serde_json::from_value(
            json!({"type": "subscribe", "versions": [1], "after": 4, "filter": "all"}),
        )
        .unwrap();
        assert_eq!(
            subscribe,
            ClientMessage::Subscribe(Subscribe {
                versions: vec![1],
                after: 4
            })
        );
        let unknown: ClientMessage =
            serde_json::from_value(json!({"type": "pause", "until": 3})).unwrap();
        assert_eq!(unknown, ClientMessage::Unknown);
        let resnapshot: ServerMessage = serde_json::from_value(json!({
            "type": "resnapshot_required", "first_available_seq": 40, "latest_seq": 90,
            "retention": 50,
        }))
        .unwrap();
        assert_eq!(
            resnapshot,
            ServerMessage::ResnapshotRequired(ResnapshotRequired {
                first_available_seq: 40,
                latest_seq: 90
            })
        );
        let error: ServerMessage = serde_json::from_value(json!({
            "type": "error", "code": "unsupported_version", "message": "m",
            "supported_versions": [1], "extra": true,
        }))
        .unwrap();
        assert_eq!(
            error,
            ServerMessage::Error(
                ErrorBody::new(ErrorCode::UnsupportedVersion, "m").with_supported_versions(vec![1])
            )
        );
    }

    #[test]
    fn stream_messages_carry_their_type_tag() {
        let message = ServerMessage::Subscribed(Subscribed {
            version: 1,
            after: 0,
            latest_seq: 2,
        });
        assert_eq!(
            serde_json::to_value(message).unwrap(),
            json!({"type": "subscribed", "version": 1, "after": 0, "latest_seq": 2})
        );
        let answer = ResnapshotRequired {
            first_available_seq: 7,
            latest_seq: 9,
        };
        assert_eq!(answer.to_error_body().code, ErrorCode::ResnapshotRequired);
        assert_eq!(
            serde_json::to_value(ServerMessage::ResnapshotRequired(answer)).unwrap(),
            json!({"type": "resnapshot_required", "first_available_seq": 7, "latest_seq": 9})
        );
    }

    #[test]
    fn disconnect_reasons_have_distinct_close_codes_that_map_back() {
        let mut codes = std::collections::HashSet::new();
        for reason in DisconnectReason::ALL {
            assert!(codes.insert(reason.close_code()));
            assert_eq!(
                DisconnectReason::from_close_code(reason.close_code()),
                Some(reason)
            );
            assert_eq!(
                serde_json::to_value(reason).unwrap(),
                json!(reason.as_str())
            );
        }
        assert_eq!(DisconnectReason::SlowConsumer.close_code(), 4000);
        assert_eq!(DisconnectReason::from_close_code(1000), None);
    }

    #[test]
    fn a_revoked_device_is_closed_with_its_own_private_close_code() {
        let reason = DisconnectReason::DeviceRevoked;
        assert!(DisconnectReason::ALL.contains(&reason));
        assert_eq!(reason.close_code(), 4005);
        assert!((4000..5000).contains(&reason.close_code()));
        assert_eq!(reason.as_str(), "device_revoked");
        assert_eq!(reason.to_string(), "device_revoked");
        assert_eq!(DisconnectReason::from_close_code(4005), Some(reason));
        assert_eq!(
            serde_json::to_value(reason).unwrap(),
            json!("device_revoked")
        );
        assert_eq!(
            serde_json::from_value::<DisconnectReason>(json!("device_revoked")).unwrap(),
            reason
        );
        assert_eq!(reason.as_str(), ErrorCode::DeviceRevoked.as_str());
    }

    #[test]
    fn terminal_events_carry_no_output_and_their_close_reasons_have_private_codes() {
        let mut exited = event("terminal.exited");
        exited["subject_id"] = json!("blk_01jfz8m7r1n5c2h3k4p5q6r7sa");
        exited["payload"] = json!({
            "state": "exited",
            "exit_status": {"kind": "code", "code": 0},
            "exit_reason": "process_exited",
            "output_offset": 512,
            "block_lifecycle": "exited",
            "block_version": 2,
        });
        let parsed: Event = serde_json::from_value(exited.clone()).unwrap();
        assert_eq!(parsed.event_type, EventType::TerminalExited);
        assert_eq!(serde_json::to_value(&parsed).unwrap(), exited);
        let status: crate::terminal::TerminalExitStatus =
            serde_json::from_value(parsed.payload["exit_status"].clone()).unwrap();
        assert_eq!(
            status,
            crate::terminal::TerminalExitStatus::Code { code: 0 }
        );
        assert_eq!(
            EventType::parse("terminal.interrupted"),
            EventType::TerminalInterrupted
        );
        assert_eq!(
            EventType::parse("terminal.resized"),
            EventType::TerminalResized
        );

        for (reason, code, name) in [
            (DisconnectReason::UnknownTerminal, 4006, "unknown_terminal"),
            (DisconnectReason::TerminalEnded, 4007, "terminal_ended"),
        ] {
            assert!(DisconnectReason::ALL.contains(&reason));
            assert_eq!(reason.close_code(), code);
            assert_eq!(reason.as_str(), name);
            assert_eq!(DisconnectReason::from_close_code(code), Some(reason));
            assert_eq!(serde_json::to_value(reason).unwrap(), json!(name));
        }
        assert_eq!(
            DisconnectReason::UnknownTerminal.as_str(),
            ErrorCode::UnknownTerminal.as_str()
        );
    }

    #[test]
    fn agent_events_carry_transcript_items_and_their_states_parse() {
        use crate::agent::{
            AgentState, AgentStateReason, AgentTranscriptEntry, AgentTranscriptItem,
        };

        let mut appended = event("agent.item_appended");
        appended["subject_id"] = json!("blk_01jfz8m7r1n5c2h3k4p5q6r7sa");
        appended["payload"] = json!({"item": {
            "index": 3,
            "recorded_at": 5,
            "entry": {
                "kind": "tool_call",
                "tool_use_id": "toolu_01",
                "tool": "mcp__noetaxis__execute_query",
                "input": {"text": "{\"statement\":\"SELECT 1\"}", "truncated": false},
            },
        }});
        let parsed: Event = serde_json::from_value(appended.clone()).unwrap();
        assert_eq!(parsed.event_type, EventType::AgentItemAppended);
        assert_eq!(serde_json::to_value(&parsed).unwrap(), appended);
        let item: AgentTranscriptItem =
            serde_json::from_value(parsed.payload["item"].clone()).unwrap();
        assert_eq!(item.index, 3);
        assert!(matches!(item.entry, AgentTranscriptEntry::ToolCall { .. }));

        let mut interrupted = event("agent.interrupted");
        interrupted["payload"] = json!({
            "from": "running",
            "state": "interrupted",
            "state_reason": "daemon_restart",
            "block_lifecycle": "interrupted",
            "block_version": 4,
        });
        let parsed: Event = serde_json::from_value(interrupted).unwrap();
        assert_eq!(parsed.event_type, EventType::AgentInterrupted);
        let state: AgentState = serde_json::from_value(parsed.payload["state"].clone()).unwrap();
        assert_eq!(state, AgentState::Interrupted);
        let reason: AgentStateReason =
            serde_json::from_value(parsed.payload["state_reason"].clone()).unwrap();
        assert_eq!(reason, AgentStateReason::DaemonRestart);
        for (name, event_type) in [
            ("agent.turn_started", EventType::AgentTurnStarted),
            ("agent.session_recorded", EventType::AgentSessionRecorded),
            ("agent.turn_ended", EventType::AgentTurnEnded),
        ] {
            assert_eq!(EventType::parse(name), event_type);
        }
    }
}
