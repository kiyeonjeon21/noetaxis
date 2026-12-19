//! The structured errors the daemon answers with.
//!
//! Every refused request is answered with an [`ErrorBody`]: a stable
//! [`ErrorCode`] a client can match on, a human-readable message a client
//! must not parse, and the details the code defines.
//! Over HTTP it is the response body, with the status of
//! [`ErrorCode::http_status`]; on the event stream it is an `error` message.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::version::ProtocolVersion;

/// The stable code of an error.
///
/// Codes are compared as their wire text, [`ErrorCode::as_str`].
/// A code this crate does not know, sent by a newer daemon, deserializes to
/// [`ErrorCode::Unknown`] with its text kept, so a client can still report it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum ErrorCode {
    /// The request carried no valid credential: on the local listener no
    /// local token or a wrong one; on the remote listener no device
    /// credential, a credential of an unknown device or a wrong secret.
    Unauthenticated,
    /// The client offered no protocol version the daemon speaks; the error
    /// carries `supported_versions`.
    UnsupportedVersion,
    /// The request is malformed: a body that is not the expected JSON, a
    /// malformed ID, an empty name or a message the daemon does not expect.
    InvalidRequest,
    /// A mutating request carried no idempotency key, or a malformed one.
    MissingIdempotencyKey,
    /// The idempotency key was already used for a different request.
    IdempotencyKeyReused,
    /// No workspace has the requested ID.
    UnknownWorkspace,
    /// No session has the requested ID.
    UnknownSession,
    /// The session is closed, so it can be neither closed again nor attached.
    SessionClosed,
    /// The event cursor is outside the events the daemon retains; the client
    /// has to take a new snapshot. The error carries `first_available_seq` and
    /// `latest_seq`.
    ResnapshotRequired,
    /// No route has the requested path and method.
    NotFound,
    /// No source has the requested ID, or it was removed.
    UnknownSource,
    /// The workspace already has a source with the requested name.
    SourceNameTaken,
    /// The requested source kind is not one the daemon supports.
    UnsupportedSourceKind,
    /// The source cannot be reached or opened read-only: a missing file, an
    /// unreachable server or a refused login.
    SourceUnavailable,
    /// The source's credential cannot be read or stored: an unset variable,
    /// an unreadable file or a secret backend that failed.
    SecretUnavailable,
    /// Discovery of a reachable source failed, or its result could not be
    /// recorded.
    DiscoveryFailed,
    /// The source has no recorded discovery yet, so there is no schema,
    /// semantic model or knowledge of it to read; discovering it first
    /// records one.
    SourceNotDiscovered,
    /// No block has the requested ID.
    UnknownBlock,
    /// No query has the requested ID.
    UnknownQuery,
    /// No artifact has the requested ID, or it was deleted.
    UnknownArtifact,
    /// The statement would write to its source or is more than one
    /// statement; the daemon only reads.
    ReadOnly,
    /// The result has more rows than the block's row limit.
    RowLimit,
    /// The statement ran longer than the block's statement timeout.
    StatementTimeout,
    /// The source or its engine refused or failed the statement.
    QueryFailed,
    /// Keeping the result would take the workspace's artifacts past its
    /// storage quota.
    QuotaExceeded,
    /// The daemon's policy does not allow the request, such as an agent
    /// query of a source outside the query policy's allowed sources, or a
    /// terminal input from a device without the terminal input grant;
    /// nothing was written.
    PolicyDenied,
    /// The daemon is stopping and accepts no new work.
    ShuttingDown,
    /// The enrollment token is not one the daemon issued: malformed, unknown
    /// or with a wrong secret. No device is created.
    EnrollmentTokenInvalid,
    /// The enrollment token was already used to enroll a device; a token
    /// enrolls one device only. No device is created.
    EnrollmentTokenUsed,
    /// The enrollment token is past its expiry. No device is created.
    EnrollmentTokenExpired,
    /// The device credential names a device that was revoked; it is refused
    /// on every later request, and its open event streams are closed.
    DeviceRevoked,
    /// No device has the requested ID, in the path of a device operation.
    /// A device credential with an unknown ID is refused as
    /// `unauthenticated` instead, so it does not tell which IDs exist.
    UnknownDevice,
    /// No approval has the requested ID.
    UnknownApproval,
    /// The approval was already settled with the other decision, by a
    /// person or by its timeout; nothing changed.
    /// The same decision repeated is answered with the approval instead.
    ApprovalSettled,
    /// The source's graph holds no relationship with the requested key.
    UnknownRelationship,
    /// No terminal has the requested ID: no block has it, or its block is
    /// not a terminal.
    UnknownTerminal,
    /// The terminal is no longer `running`, so it takes no input, resize or
    /// signal; its record and its final screen stay readable.
    TerminalNotRunning,
    /// The terminal's process could not be started: the command cannot be
    /// found or run, or the working directory is not one. No terminal is
    /// created.
    TerminalSpawnFailed,
    /// The screen the daemon persisted for a terminal that is no longer in
    /// its memory is missing or cannot be decoded, such as one written by
    /// another release of the terminal emulator.
    TerminalScreenUnavailable,
    /// No Agent block has the requested ID: no block has it, or its block is
    /// not an Agent block.
    UnknownAgentBlock,
    /// The Agent block runs a turn, so it takes no message or resume until
    /// the turn ends; nothing was written.
    AgentBlockBusy,
    /// The Agent block cannot be resumed: it is not `interrupted` or
    /// `failed`, or Claude Code never reported a session to resume; nothing
    /// was written.
    AgentBlockNotResumable,
    /// The Agent block runs no turn, so no tool call of it can ask for
    /// permission.
    AgentBlockNotRunning,
    /// Claude Code could not be started for the Agent block's turn: the
    /// daemon's configured executable cannot be found or run. Nothing was
    /// recorded.
    AgentSpawnFailed,
    /// The daemon failed.
    /// A mutating request may or may not have taken effect; a retry with the
    /// same idempotency key settles which.
    Internal,
    /// A code this crate does not know.
    Unknown(String),
}

impl ErrorCode {
    /// Every code this crate knows, in declaration order.
    pub const KNOWN: [Self; 45] = [
        Self::Unauthenticated,
        Self::UnsupportedVersion,
        Self::InvalidRequest,
        Self::MissingIdempotencyKey,
        Self::IdempotencyKeyReused,
        Self::UnknownWorkspace,
        Self::UnknownSession,
        Self::SessionClosed,
        Self::ResnapshotRequired,
        Self::NotFound,
        Self::UnknownSource,
        Self::SourceNameTaken,
        Self::UnsupportedSourceKind,
        Self::SourceUnavailable,
        Self::SecretUnavailable,
        Self::DiscoveryFailed,
        Self::SourceNotDiscovered,
        Self::UnknownBlock,
        Self::UnknownQuery,
        Self::UnknownArtifact,
        Self::ReadOnly,
        Self::RowLimit,
        Self::StatementTimeout,
        Self::QueryFailed,
        Self::QuotaExceeded,
        Self::PolicyDenied,
        Self::ShuttingDown,
        Self::EnrollmentTokenInvalid,
        Self::EnrollmentTokenUsed,
        Self::EnrollmentTokenExpired,
        Self::DeviceRevoked,
        Self::UnknownDevice,
        Self::UnknownApproval,
        Self::ApprovalSettled,
        Self::UnknownRelationship,
        Self::UnknownTerminal,
        Self::TerminalNotRunning,
        Self::TerminalSpawnFailed,
        Self::TerminalScreenUnavailable,
        Self::UnknownAgentBlock,
        Self::AgentBlockBusy,
        Self::AgentBlockNotResumable,
        Self::AgentBlockNotRunning,
        Self::AgentSpawnFailed,
        Self::Internal,
    ];

    /// The code as it is written on the wire.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Unauthenticated => "unauthenticated",
            Self::UnsupportedVersion => "unsupported_version",
            Self::InvalidRequest => "invalid_request",
            Self::MissingIdempotencyKey => "missing_idempotency_key",
            Self::IdempotencyKeyReused => "idempotency_key_reused",
            Self::UnknownWorkspace => "unknown_workspace",
            Self::UnknownSession => "unknown_session",
            Self::SessionClosed => "session_closed",
            Self::ResnapshotRequired => "resnapshot_required",
            Self::NotFound => "not_found",
            Self::UnknownSource => "unknown_source",
            Self::SourceNameTaken => "source_name_taken",
            Self::UnsupportedSourceKind => "unsupported_source_kind",
            Self::SourceUnavailable => "source_unavailable",
            Self::SecretUnavailable => "secret_unavailable",
            Self::DiscoveryFailed => "discovery_failed",
            Self::SourceNotDiscovered => "source_not_discovered",
            Self::UnknownBlock => "unknown_block",
            Self::UnknownQuery => "unknown_query",
            Self::UnknownArtifact => "unknown_artifact",
            Self::ReadOnly => "read_only",
            Self::RowLimit => "row_limit",
            Self::StatementTimeout => "statement_timeout",
            Self::QueryFailed => "query_failed",
            Self::QuotaExceeded => "quota_exceeded",
            Self::PolicyDenied => "policy_denied",
            Self::ShuttingDown => "shutting_down",
            Self::EnrollmentTokenInvalid => "enrollment_token_invalid",
            Self::EnrollmentTokenUsed => "enrollment_token_used",
            Self::EnrollmentTokenExpired => "enrollment_token_expired",
            Self::DeviceRevoked => "device_revoked",
            Self::UnknownDevice => "unknown_device",
            Self::UnknownApproval => "unknown_approval",
            Self::ApprovalSettled => "approval_settled",
            Self::UnknownRelationship => "unknown_relationship",
            Self::UnknownTerminal => "unknown_terminal",
            Self::TerminalNotRunning => "terminal_not_running",
            Self::TerminalSpawnFailed => "terminal_spawn_failed",
            Self::TerminalScreenUnavailable => "terminal_screen_unavailable",
            Self::UnknownAgentBlock => "unknown_agent_block",
            Self::AgentBlockBusy => "agent_block_busy",
            Self::AgentBlockNotResumable => "agent_block_not_resumable",
            Self::AgentBlockNotRunning => "agent_block_not_running",
            Self::AgentSpawnFailed => "agent_spawn_failed",
            Self::Internal => "internal",
            Self::Unknown(code) => code,
        }
    }

    /// The code written on the wire as `text`, or [`ErrorCode::Unknown`].
    pub fn parse(text: &str) -> Self {
        Self::KNOWN
            .into_iter()
            .find(|code| code.as_str() == text)
            .unwrap_or_else(|| Self::Unknown(text.to_owned()))
    }

    /// The HTTP status the daemon answers this code with.
    ///
    /// `unauthenticated`, the three enrollment token codes and
    /// `device_revoked` are 401; `policy_denied` is 403; `unknown_device`,
    /// `unknown_approval`, `unknown_relationship`, `unknown_terminal` and
    /// `unknown_agent_block` are 404; `approval_settled`,
    /// `terminal_not_running`, `agent_block_busy`,
    /// `agent_block_not_resumable` and `agent_block_not_running` are 409;
    /// `terminal_spawn_failed` and `agent_spawn_failed` are 422;
    /// `terminal_screen_unavailable` is 500.
    pub fn http_status(&self) -> u16 {
        match self {
            Self::Unauthenticated
            | Self::EnrollmentTokenInvalid
            | Self::EnrollmentTokenUsed
            | Self::EnrollmentTokenExpired
            | Self::DeviceRevoked => 401,
            Self::PolicyDenied => 403,
            Self::UnsupportedVersion
            | Self::InvalidRequest
            | Self::MissingIdempotencyKey
            | Self::UnsupportedSourceKind => 400,
            Self::UnknownWorkspace
            | Self::UnknownSession
            | Self::UnknownSource
            | Self::UnknownBlock
            | Self::UnknownQuery
            | Self::UnknownArtifact
            | Self::UnknownDevice
            | Self::UnknownApproval
            | Self::UnknownRelationship
            | Self::UnknownTerminal
            | Self::UnknownAgentBlock
            | Self::NotFound => 404,
            Self::IdempotencyKeyReused
            | Self::SessionClosed
            | Self::SourceNameTaken
            | Self::SourceNotDiscovered
            | Self::ApprovalSettled
            | Self::TerminalNotRunning
            | Self::AgentBlockBusy
            | Self::AgentBlockNotResumable
            | Self::AgentBlockNotRunning => 409,
            Self::ResnapshotRequired => 410,
            Self::SourceUnavailable
            | Self::SecretUnavailable
            | Self::ReadOnly
            | Self::RowLimit
            | Self::StatementTimeout
            | Self::QueryFailed
            | Self::TerminalSpawnFailed
            | Self::AgentSpawnFailed => 422,
            Self::DiscoveryFailed
            | Self::TerminalScreenUnavailable
            | Self::Internal
            | Self::Unknown(_) => 500,
            Self::ShuttingDown => 503,
            Self::QuotaExceeded => 507,
        }
    }
}

impl From<String> for ErrorCode {
    fn from(text: String) -> Self {
        Self::parse(&text)
    }
}

impl From<ErrorCode> for String {
    fn from(code: ErrorCode) -> Self {
        match code {
            ErrorCode::Unknown(text) => text,
            known => known.as_str().to_owned(),
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A structured error.
///
/// The detail fields are present only for the codes that define them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    /// The stable code.
    pub code: ErrorCode,
    /// What went wrong, for a person; never parsed and never holding a
    /// credential.
    pub message: String,
    /// For `unsupported_version`: the versions the daemon speaks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported_versions: Option<Vec<ProtocolVersion>>,
    /// For `resnapshot_required`: the lowest sequence number the daemon
    /// still holds an event for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_available_seq: Option<u64>,
    /// For `resnapshot_required`: the workspace's latest sequence number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_seq: Option<u64>,
}

impl ErrorBody {
    /// An error with `code` and `message` and no details.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            supported_versions: None,
            first_available_seq: None,
            latest_seq: None,
        }
    }

    /// The error with the versions the daemon speaks.
    pub fn with_supported_versions(mut self, versions: Vec<ProtocolVersion>) -> Self {
        self.supported_versions = Some(versions);
        self
    }

    /// The error with the retained range of a `resnapshot_required` answer.
    pub fn with_retained_range(mut self, first_available_seq: u64, latest_seq: u64) -> Self {
        self.first_available_seq = Some(first_available_seq);
        self.latest_seq = Some(latest_seq);
        self
    }
}

impl fmt::Display for ErrorBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ErrorBody {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_codes_round_trip_and_are_distinct() {
        let mut seen = std::collections::HashSet::new();
        for code in ErrorCode::KNOWN {
            assert!(seen.insert(code.as_str().to_owned()));
            let wire = serde_json::to_string(&code).unwrap();
            assert_eq!(wire, format!("\"{}\"", code.as_str()));
            assert_eq!(serde_json::from_str::<ErrorCode>(&wire).unwrap(), code);
            assert!(!matches!(
                ErrorCode::parse(code.as_str()),
                ErrorCode::Unknown(_)
            ));
        }
    }

    #[test]
    fn an_unknown_code_deserializes_to_the_catch_all_and_keeps_its_text() {
        let body: ErrorBody =
            serde_json::from_str(r#"{"code": "rate_limited", "message": "too many"}"#).unwrap();
        assert_eq!(body.code, ErrorCode::Unknown("rate_limited".to_owned()));
        assert_eq!(body.code.http_status(), 500);
        assert_eq!(
            serde_json::to_value(&body).unwrap(),
            serde_json::json!({"code": "rate_limited", "message": "too many"})
        );
    }

    #[test]
    fn error_bodies_ignore_unknown_fields_and_omit_absent_details() {
        let body: ErrorBody = serde_json::from_str(
            r#"{"code": "resnapshot_required", "message": "m", "first_available_seq": 5,
                "latest_seq": 9, "hint": "take a snapshot", "retry_after": 3}"#,
        )
        .unwrap();
        assert_eq!(
            body,
            ErrorBody::new(ErrorCode::ResnapshotRequired, "m").with_retained_range(5, 9)
        );
        let plain = serde_json::to_value(ErrorBody::new(ErrorCode::Internal, "x")).unwrap();
        assert_eq!(
            plain,
            serde_json::json!({"code": "internal", "message": "x"})
        );
    }

    #[test]
    fn statuses_follow_the_kind_of_error() {
        assert_eq!(ErrorCode::Unauthenticated.http_status(), 401);
        assert_eq!(ErrorCode::MissingIdempotencyKey.http_status(), 400);
        assert_eq!(ErrorCode::UnknownSession.http_status(), 404);
        assert_eq!(ErrorCode::IdempotencyKeyReused.http_status(), 409);
        assert_eq!(ErrorCode::ResnapshotRequired.http_status(), 410);
        assert_eq!(ErrorCode::UnknownSource.http_status(), 404);
        assert_eq!(ErrorCode::SourceNameTaken.http_status(), 409);
        assert_eq!(ErrorCode::UnsupportedSourceKind.http_status(), 400);
        assert_eq!(ErrorCode::SourceUnavailable.http_status(), 422);
        assert_eq!(ErrorCode::SecretUnavailable.http_status(), 422);
        assert_eq!(ErrorCode::DiscoveryFailed.http_status(), 500);
        assert_eq!(ErrorCode::SourceNotDiscovered.http_status(), 409);
        assert_eq!(ErrorCode::UnknownBlock.http_status(), 404);
        assert_eq!(ErrorCode::UnknownQuery.http_status(), 404);
        assert_eq!(ErrorCode::UnknownArtifact.http_status(), 404);
        assert_eq!(ErrorCode::ReadOnly.http_status(), 422);
        assert_eq!(ErrorCode::RowLimit.http_status(), 422);
        assert_eq!(ErrorCode::StatementTimeout.http_status(), 422);
        assert_eq!(ErrorCode::QueryFailed.http_status(), 422);
        assert_eq!(ErrorCode::QuotaExceeded.http_status(), 507);
        assert_eq!(ErrorCode::PolicyDenied.http_status(), 403);
        assert_eq!(ErrorCode::ShuttingDown.http_status(), 503);
        assert_eq!(ErrorCode::EnrollmentTokenInvalid.http_status(), 401);
        assert_eq!(ErrorCode::EnrollmentTokenUsed.http_status(), 401);
        assert_eq!(ErrorCode::EnrollmentTokenExpired.http_status(), 401);
        assert_eq!(ErrorCode::DeviceRevoked.http_status(), 401);
        assert_eq!(ErrorCode::UnknownDevice.http_status(), 404);
        assert_eq!(ErrorCode::UnknownApproval.http_status(), 404);
        assert_eq!(ErrorCode::ApprovalSettled.http_status(), 409);
        assert_eq!(ErrorCode::UnknownRelationship.http_status(), 404);
        assert_eq!(ErrorCode::UnknownTerminal.http_status(), 404);
        assert_eq!(ErrorCode::TerminalNotRunning.http_status(), 409);
        assert_eq!(ErrorCode::TerminalSpawnFailed.http_status(), 422);
        assert_eq!(ErrorCode::TerminalScreenUnavailable.http_status(), 500);
        assert_eq!(ErrorCode::UnknownAgentBlock.http_status(), 404);
        assert_eq!(ErrorCode::AgentBlockBusy.http_status(), 409);
        assert_eq!(ErrorCode::AgentBlockNotResumable.http_status(), 409);
        assert_eq!(ErrorCode::AgentBlockNotRunning.http_status(), 409);
        assert_eq!(ErrorCode::AgentSpawnFailed.http_status(), 422);
    }

    #[test]
    fn source_codes_have_their_wire_names() {
        for (code, name) in [
            (ErrorCode::UnknownSource, "unknown_source"),
            (ErrorCode::SourceNameTaken, "source_name_taken"),
            (ErrorCode::UnsupportedSourceKind, "unsupported_source_kind"),
            (ErrorCode::SourceUnavailable, "source_unavailable"),
            (ErrorCode::SecretUnavailable, "secret_unavailable"),
            (ErrorCode::DiscoveryFailed, "discovery_failed"),
            (ErrorCode::SourceNotDiscovered, "source_not_discovered"),
        ] {
            assert!(ErrorCode::KNOWN.contains(&code));
            assert_eq!(code.as_str(), name);
            assert_eq!(ErrorCode::parse(name), code);
            assert_eq!(
                serde_json::from_str::<ErrorCode>(&format!("\"{name}\"")).unwrap(),
                code
            );
        }
    }

    #[test]
    fn query_and_artifact_codes_have_their_wire_names() {
        for (code, name) in [
            (ErrorCode::UnknownBlock, "unknown_block"),
            (ErrorCode::UnknownQuery, "unknown_query"),
            (ErrorCode::UnknownArtifact, "unknown_artifact"),
            (ErrorCode::ReadOnly, "read_only"),
            (ErrorCode::RowLimit, "row_limit"),
            (ErrorCode::StatementTimeout, "statement_timeout"),
            (ErrorCode::QueryFailed, "query_failed"),
            (ErrorCode::QuotaExceeded, "quota_exceeded"),
            (ErrorCode::PolicyDenied, "policy_denied"),
            (ErrorCode::ShuttingDown, "shutting_down"),
        ] {
            assert!(ErrorCode::KNOWN.contains(&code));
            assert_eq!(code.as_str(), name);
            assert_eq!(ErrorCode::parse(name), code);
            assert_eq!(
                serde_json::from_str::<ErrorCode>(&format!("\"{name}\"")).unwrap(),
                code
            );
        }
    }

    #[test]
    fn device_codes_have_their_wire_names_and_differ_from_internal() {
        for (code, name) in [
            (
                ErrorCode::EnrollmentTokenInvalid,
                "enrollment_token_invalid",
            ),
            (ErrorCode::EnrollmentTokenUsed, "enrollment_token_used"),
            (
                ErrorCode::EnrollmentTokenExpired,
                "enrollment_token_expired",
            ),
            (ErrorCode::DeviceRevoked, "device_revoked"),
            (ErrorCode::UnknownDevice, "unknown_device"),
        ] {
            assert!(ErrorCode::KNOWN.contains(&code));
            assert_ne!(code, ErrorCode::Internal);
            assert_ne!(code.http_status(), ErrorCode::Internal.http_status());
            assert_eq!(code.as_str(), name);
            assert_eq!(ErrorCode::parse(name), code);
            assert_eq!(
                serde_json::from_str::<ErrorCode>(&format!("\"{name}\"")).unwrap(),
                code
            );
        }
    }

    #[test]
    fn approval_codes_have_their_wire_names_and_differ_from_internal() {
        for (code, name) in [
            (ErrorCode::UnknownApproval, "unknown_approval"),
            (ErrorCode::ApprovalSettled, "approval_settled"),
            (ErrorCode::UnknownRelationship, "unknown_relationship"),
        ] {
            assert!(ErrorCode::KNOWN.contains(&code));
            assert_ne!(code.http_status(), ErrorCode::Internal.http_status());
            assert_eq!(code.as_str(), name);
            assert_eq!(ErrorCode::parse(name), code);
            assert_eq!(
                serde_json::from_str::<ErrorCode>(&format!("\"{name}\"")).unwrap(),
                code
            );
        }
    }

    #[test]
    fn terminal_codes_have_their_wire_names_and_differ_from_internal() {
        for (code, name) in [
            (ErrorCode::UnknownTerminal, "unknown_terminal"),
            (ErrorCode::TerminalNotRunning, "terminal_not_running"),
            (ErrorCode::TerminalSpawnFailed, "terminal_spawn_failed"),
            (
                ErrorCode::TerminalScreenUnavailable,
                "terminal_screen_unavailable",
            ),
        ] {
            assert!(ErrorCode::KNOWN.contains(&code));
            assert_ne!(code, ErrorCode::Internal);
            assert_eq!(code.as_str(), name);
            assert_eq!(ErrorCode::parse(name), code);
            assert_eq!(
                serde_json::from_str::<ErrorCode>(&format!("\"{name}\"")).unwrap(),
                code
            );
        }
    }

    #[test]
    fn agent_block_codes_have_their_wire_names_and_differ_from_internal() {
        for (code, name) in [
            (ErrorCode::UnknownAgentBlock, "unknown_agent_block"),
            (ErrorCode::AgentBlockBusy, "agent_block_busy"),
            (
                ErrorCode::AgentBlockNotResumable,
                "agent_block_not_resumable",
            ),
            (ErrorCode::AgentBlockNotRunning, "agent_block_not_running"),
            (ErrorCode::AgentSpawnFailed, "agent_spawn_failed"),
        ] {
            assert!(ErrorCode::KNOWN.contains(&code));
            assert_ne!(code.http_status(), ErrorCode::Internal.http_status());
            assert_eq!(code.as_str(), name);
            assert_eq!(ErrorCode::parse(name), code);
            assert_eq!(
                serde_json::from_str::<ErrorCode>(&format!("\"{name}\"")).unwrap(),
                code
            );
        }
    }
}
