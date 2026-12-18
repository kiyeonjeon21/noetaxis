//! The one error shape of every failed tool call ([ADR 0033]).
//!
//! A tool that fails answers a `tools/call` result with `isError: true` whose
//! structured content, and the JSON text of its one text block, is
//! `{"error":{"code":<CODE>,"message":<MESSAGE>}}`.
//! `code` is stable: the wire code of the daemon's refusal when the daemon
//! refused the request, such as `unknown_source`, `source_not_discovered`,
//! `source_unavailable` or `policy_denied` for a request the workspace's
//! query policy does not allow, the error code a failed query ended with,
//! such as `read_only` or `statement_timeout` ([ADR 0038]), the refusal of a
//! correction proposal, such as `unknown_relationship`, the same
//! protocol code for what the server refuses itself as the daemon would
//! (`unknown_source` for a source of another workspace, `unknown_artifact`
//! for an artifact of another workspace, `internal` for a bug), or one of
//! this module's codes for a failure only the server has.
//! `message` is for a person and is never parsed; it holds what the daemon
//! said or what went wrong reaching it, never a token, a device secret or a
//! password: the daemon's messages hold no credential by the protocol's rule,
//! and the client's own messages name addresses and files, never their
//! secret content.
//!
//! `permission_prompt` never answers this shape: every failure of it is a
//! denial whose message is the error's code and message
//! ([`ToolError::describe`]), so Claude Code reads deny, never an error it
//! could take for anything else.
//!
//! [ADR 0033]: ../../../../docs/decisions/0033-mcp-read-tools-and-output-bounds.md
//! [ADR 0038]: ../../../../docs/decisions/0038-mcp-query-tools.md

use std::borrow::Cow;

use noetaxis_protocol::ErrorCode;
use rmcp::model::CallToolResult;
use serde_json::json;

use crate::daemon_client::ClientError;

/// The daemon could not be found, reached or understood: its address or
/// token file is missing, nothing listens at its address, or the connection
/// failed or answered something that is not the protocol.
pub(crate) const DAEMON_UNREACHABLE: &str = "daemon_unreachable";

/// The arguments of the call do not have the shape of the tool's input
/// schema.
pub(crate) const INVALID_ARGUMENTS: &str = "invalid_arguments";

/// The source has no table of the name given.
pub(crate) const UNKNOWN_TABLE: &str = "unknown_table";

/// More than one table of the source has the name given, in different
/// schemas, and no schema was given.
pub(crate) const AMBIGUOUS_TABLE: &str = "ambiguous_table";

/// Even the result without any item is larger than the byte cap.
pub(crate) const RESULT_TOO_LARGE: &str = "result_too_large";

/// The query `execute_query` asked for did not reach a final state within
/// the server's wait; it keeps running in the daemon, and a call with the
/// same idempotency key and arguments waits for the same query again.
pub(crate) const QUERY_STILL_RUNNING: &str = "query_still_running";

/// The query ended without a result and without an error code of its own:
/// it was cancelled, or interrupted because the daemon stopped, or it is in
/// a state this server does not know.
pub(crate) const QUERY_NOT_COMPLETED: &str = "query_not_completed";

/// The approval of a correction `propose_semantic_correction` proposed was
/// still pending past the server's wait, which outlasts the approval's own
/// timeout, so the daemon did not settle it in time; it stays pending in the
/// daemon, and a call with the same idempotency key and arguments waits for
/// the same approval again.
pub(crate) const APPROVAL_STILL_PENDING: &str = "approval_still_pending";

/// The rows of an artifact cannot be written as JSON: the page is not a
/// readable Arrow IPC stream, or a column has a type or a value the server
/// cannot convert.
pub(crate) const RESULT_UNREADABLE: &str = "result_unreadable";

/// A failed tool call: a stable code and a message for a person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ToolError {
    code: Cow<'static, str>,
    message: String,
}

impl ToolError {
    /// The error with `code` and `message`.
    pub(crate) fn new(code: impl Into<Cow<'static, str>>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    /// The error of the daemon's refusal with `code`, for a failure the
    /// server finds itself that the daemon would refuse with that code, such
    /// as a source of another workspace (`unknown_source`).
    pub(crate) fn protocol(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::new(code.as_str().to_owned(), message)
    }

    /// The error of arguments that do not fit the tool's input schema.
    pub(crate) fn invalid_arguments(tool: &str, reason: impl std::fmt::Display) -> Self {
        Self::new(
            INVALID_ARGUMENTS,
            format!("the arguments of {tool} do not fit its input schema: {reason}"),
        )
    }

    /// The error of a result that cannot be serialized, which is a bug; its
    /// code is the protocol's `internal`.
    pub(crate) fn internal(reason: impl std::fmt::Display) -> Self {
        Self::protocol(
            ErrorCode::Internal,
            format!("cannot write the result: {reason}"),
        )
    }

    /// Its code.
    #[cfg(test)]
    pub(crate) fn code(&self) -> &str {
        &self.code
    }

    /// Its message.
    #[cfg(test)]
    pub(crate) fn message(&self) -> &str {
        &self.message
    }

    /// The error as one text, `<CODE>: <MESSAGE>`, for the message of a
    /// denial `permission_prompt` answers instead of a tool error.
    pub(crate) fn describe(&self) -> String {
        format!("{}: {}", self.code, self.message)
    }

    /// The tool result of this error: `isError: true` with
    /// `{"error":{"code","message"}}` as structured content and as text.
    pub(crate) fn into_result(self) -> CallToolResult {
        CallToolResult::structured_error(json!({
            "error": {
                "code": self.code,
                "message": self.message,
            }
        }))
    }
}

impl From<ClientError> for ToolError {
    /// The daemon's refusal keeps its code and message; a daemon that could
    /// not be found, reached or understood, or a stream the daemon closed, is
    /// [`DAEMON_UNREACHABLE`] with the client's message.
    fn from(error: ClientError) -> Self {
        match error {
            ClientError::Refused(body) => Self::new(body.code.as_str().to_owned(), body.message),
            other @ (ClientError::Local(_) | ClientError::Closed { .. }) => Self::new(
                DAEMON_UNREACHABLE,
                format!("cannot reach the daemon: {other}"),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use noetaxis_protocol::ErrorBody;

    use super::*;

    #[test]
    fn a_refusal_keeps_the_daemons_code_and_message() {
        let error = ToolError::from(ClientError::Refused(ErrorBody::new(
            ErrorCode::UnknownSource,
            "no source has the ID src_x",
        )));
        assert_eq!(error.code(), "unknown_source");
        assert_eq!(error.message(), "no source has the ID src_x");
        let error = ToolError::from(ClientError::Refused(ErrorBody::new(
            ErrorCode::SourceNotDiscovered,
            "the source shop has no recorded discovery",
        )));
        assert_eq!(error.code(), "source_not_discovered");
        let denied = ToolError::from(ClientError::Refused(ErrorBody::new(
            ErrorCode::PolicyDenied,
            "the query policy of workspace ws_x does not allow source src_x",
        )));
        assert_eq!(denied.code(), "policy_denied");
        assert_eq!(
            denied.message(),
            "the query policy of workspace ws_x does not allow source src_x"
        );
        for code in [
            ErrorCode::UnknownRelationship,
            ErrorCode::ShuttingDown,
            ErrorCode::SessionClosed,
        ] {
            let refused = ToolError::from(ClientError::Refused(ErrorBody::new(
                code.clone(),
                "refused",
            )));
            assert_eq!(refused.code(), code.as_str());
        }
    }

    #[test]
    fn a_daemon_that_cannot_be_reached_is_daemon_unreachable() {
        let error = ToolError::from(ClientError::Local(
            "cannot talk to the daemon at 127.0.0.1:9: connection refused".to_owned(),
        ));
        assert_eq!(error.code(), DAEMON_UNREACHABLE);
        assert!(
            error.message().starts_with("cannot reach the daemon: "),
            "{error:?}"
        );
        assert!(error.message().contains("127.0.0.1:9"), "{error:?}");
        let closed = ToolError::from(ClientError::Closed {
            reason: None,
            last_seq: 3,
        });
        assert_eq!(closed.code(), DAEMON_UNREACHABLE);
    }

    #[test]
    fn the_result_is_a_tool_error_with_one_error_object() {
        let result =
            ToolError::new(UNKNOWN_TABLE, "the source shop has no table nope").into_result();
        assert_eq!(result.is_error, Some(true));
        let expected = json!({
            "error": {"code": "unknown_table", "message": "the source shop has no table nope"}
        });
        assert_eq!(result.structured_content.as_ref(), Some(&expected));
        let [content] = result.content.as_slice() else {
            panic!("expected one content block: {result:?}");
        };
        let text = content.as_text().map(|text| text.text.as_str());
        assert_eq!(text, Some(expected.to_string().as_str()));
    }

    #[test]
    fn protocol_codes_and_the_servers_own_codes_are_distinct_and_stable() {
        let own = [
            DAEMON_UNREACHABLE,
            INVALID_ARGUMENTS,
            UNKNOWN_TABLE,
            AMBIGUOUS_TABLE,
            RESULT_TOO_LARGE,
            QUERY_STILL_RUNNING,
            QUERY_NOT_COMPLETED,
            APPROVAL_STILL_PENDING,
            RESULT_UNREADABLE,
        ];
        for (index, code) in own.iter().enumerate() {
            assert!(
                ErrorCode::KNOWN.iter().all(|known| known.as_str() != *code),
                "{code} is also a protocol code"
            );
            assert!(!own[..index].contains(code), "{code} twice");
        }
        assert_eq!(
            ToolError::protocol(ErrorCode::UnknownSource, "x").code(),
            "unknown_source"
        );
        assert_eq!(ToolError::internal("x").code(), "internal");
        let invalid = ToolError::invalid_arguments("describe_table", "missing field `table`");
        assert_eq!(invalid.code(), INVALID_ARGUMENTS);
        assert!(invalid.message().contains("describe_table"));
    }
}
