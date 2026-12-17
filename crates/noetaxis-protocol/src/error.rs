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
    /// The request carried no local credential, or a wrong one.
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
    /// The daemon failed.
    /// A mutating request may or may not have taken effect; a retry with the
    /// same idempotency key settles which.
    Internal,
    /// A code this crate does not know.
    Unknown(String),
}

impl ErrorCode {
    /// Every code this crate knows, in declaration order.
    pub const KNOWN: [Self; 11] = [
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
    pub fn http_status(&self) -> u16 {
        match self {
            Self::Unauthenticated => 401,
            Self::UnsupportedVersion | Self::InvalidRequest | Self::MissingIdempotencyKey => 400,
            Self::UnknownWorkspace | Self::UnknownSession | Self::NotFound => 404,
            Self::IdempotencyKeyReused | Self::SessionClosed => 409,
            Self::ResnapshotRequired => 410,
            Self::Internal | Self::Unknown(_) => 500,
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
            serde_json::from_str(r#"{"code": "quota_exceeded", "message": "too many"}"#).unwrap();
        assert_eq!(body.code, ErrorCode::Unknown("quota_exceeded".to_owned()));
        assert_eq!(body.code.http_status(), 500);
        assert_eq!(
            serde_json::to_value(&body).unwrap(),
            serde_json::json!({"code": "quota_exceeded", "message": "too many"})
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
    }
}
