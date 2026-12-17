//! The records and the request and response bodies of the HTTP side of the
//! protocol.
//!
//! IDs are the daemon's opaque strings (`ws_...`, `ses_...`, `blk_...`),
//! sent and compared as given; a client never builds or interprets one.
//! Times are Unix milliseconds.
//! Every mutating request carries an [`IdempotencyKey`] in the
//! [`IDEMPOTENCY_KEY_HEADER`](crate::local::IDEMPOTENCY_KEY_HEADER) header.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::error::{ErrorBody, ErrorCode};

/// A workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspace {
    /// Its `ws_` ID.
    pub id: String,
    /// Its display name; several workspaces may share one.
    pub name: String,
    /// When it was created.
    pub created_at: i64,
    /// When its name last changed.
    pub updated_at: i64,
    /// The sequence number of its latest event.
    pub last_seq: u64,
}

/// Whether a session is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// Open.
    Open,
    /// Closed by an explicit close; it stays listed.
    Closed,
}

/// A session of a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    /// Its `ses_` ID.
    pub id: String,
    /// The workspace it belongs to.
    pub workspace_id: String,
    /// Whether it is open or closed.
    pub state: SessionState,
    /// When it was created.
    pub created_at: i64,
    /// When it was closed, if it is closed.
    #[serde(default)]
    pub closed_at: Option<i64>,
}

/// A block of a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Block {
    /// Its `blk_` ID.
    pub id: String,
    /// The workspace it belongs to.
    pub workspace_id: String,
    /// The session it was created in.
    pub session_id: String,
    /// Its type, fixed at creation: `sql` or `table`.
    #[serde(rename = "type")]
    pub block_type: String,
    /// Its configuration, a JSON object whose keys its type defines.
    pub config: Value,
    /// Its lifecycle state: `draft`, `queued`, `running`, `completed`,
    /// `failed`, `cancelled` or `interrupted`.
    pub lifecycle: String,
    /// Its version: 1 at creation, one more for every change.
    pub version: u64,
    /// When it was created.
    pub created_at: i64,
    /// When it last changed.
    pub updated_at: i64,
}

/// The state of a workspace at one sequence number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// The sequence number the snapshot reflects: every event up to it is in
    /// the snapshot, none after it.
    pub seq: u64,
    /// The workspace.
    pub workspace: Workspace,
    /// Its sessions, open and closed.
    pub sessions: Vec<Session>,
    /// Its blocks.
    pub blocks: Vec<Block>,
}

/// The answer to listing workspaces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListWorkspacesResponse {
    /// Every workspace.
    pub workspaces: Vec<Workspace>,
}

/// The answer to showing a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShowWorkspaceResponse {
    /// The workspace.
    pub workspace: Workspace,
    /// Its sessions, open and closed.
    pub sessions: Vec<Session>,
}

/// The body of creating a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateWorkspaceRequest {
    /// Its display name, not empty.
    pub name: String,
}

/// The answer to creating a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateWorkspaceResponse {
    /// The new workspace.
    pub workspace: Workspace,
    /// The sequence number of its `workspace.created` event.
    pub seq: u64,
}

/// The body of renaming a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameWorkspaceRequest {
    /// The new display name, not empty.
    pub name: String,
}

/// The answer to renaming a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameWorkspaceResponse {
    /// The workspace after the rename.
    pub workspace: Workspace,
    /// The sequence number of the `workspace.renamed` event, absent when the
    /// name was already the requested one and nothing changed.
    #[serde(default)]
    pub seq: Option<u64>,
}

/// The answer to listing the sessions of a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListSessionsResponse {
    /// Its sessions, open and closed.
    pub sessions: Vec<Session>,
}

/// The body of creating a session; it has no field in version 1.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSessionRequest {}

/// The answer to creating a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSessionResponse {
    /// The new session, open.
    pub session: Session,
    /// The sequence number of its `session.created` event.
    pub seq: u64,
}

/// The answer to closing a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloseSessionResponse {
    /// The session, closed.
    pub session: Session,
    /// The sequence number of its `session.closed` event.
    pub seq: u64,
}

/// The answer to attaching to a session: the session and the snapshot of its
/// workspace to follow from.
///
/// Attaching changes no state and records no event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachResponse {
    /// The session, open.
    pub session: Session,
    /// The snapshot of the session's workspace.
    pub snapshot: Snapshot,
}

/// The answer to detaching from a session.
///
/// Detaching changes no state and records no event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetachResponse {
    /// The session, as it stands.
    pub session: Session,
}

/// A client-chosen key that makes a mutating request safe to retry.
///
/// It is 1 to [`IdempotencyKey::MAX_LEN`] printable ASCII characters
/// without spaces; a client draws a fresh random one per change it means to
/// make and reuses it only to retry that change.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct IdempotencyKey(String);

/// A text that is not a valid idempotency key.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error(
    "an idempotency key is 1 to {max} printable ASCII characters without spaces",
    max = IdempotencyKey::MAX_LEN
)]
pub struct InvalidIdempotencyKey;

impl InvalidIdempotencyKey {
    /// The structured error that refuses a request with this key.
    pub fn to_error_body(&self) -> ErrorBody {
        ErrorBody::new(ErrorCode::MissingIdempotencyKey, self.to_string())
    }
}

impl IdempotencyKey {
    /// The longest key, in bytes.
    pub const MAX_LEN: usize = 128;

    /// `key` as an idempotency key, if it is a valid one.
    pub fn new(key: impl Into<String>) -> Result<Self, InvalidIdempotencyKey> {
        let key = key.into();
        let valid = !key.is_empty()
            && key.len() <= Self::MAX_LEN
            && key.bytes().all(|byte| byte.is_ascii_graphic());
        if valid {
            Ok(Self(key))
        } else {
            Err(InvalidIdempotencyKey)
        }
    }

    /// The key's text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for IdempotencyKey {
    type Error = InvalidIdempotencyKey;

    fn try_from(key: String) -> Result<Self, Self::Error> {
        Self::new(key)
    }
}

impl From<IdempotencyKey> for String {
    fn from(key: IdempotencyKey) -> Self {
        key.0
    }
}

impl fmt::Display for IdempotencyKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use serde::de::DeserializeOwned;
    use serde_json::json;

    use super::*;

    fn workspace() -> Value {
        json!({
            "id": "ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
            "name": "sales",
            "created_at": 1,
            "updated_at": 2,
            "last_seq": 3,
        })
    }

    fn session() -> Value {
        json!({
            "id": "ses_01jfz8m7r1n5c2h3k4p5q6r7s9",
            "workspace_id": "ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
            "state": "closed",
            "created_at": 1,
            "closed_at": 4,
        })
    }

    fn block() -> Value {
        json!({
            "id": "blk_01jfz8m7r1n5c2h3k4p5q6r7sa",
            "workspace_id": "ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
            "session_id": "ses_01jfz8m7r1n5c2h3k4p5q6r7s9",
            "type": "sql",
            "config": {"statement": "SELECT 1"},
            "lifecycle": "draft",
            "version": 1,
            "created_at": 1,
            "updated_at": 1,
        })
    }

    fn snapshot() -> Value {
        json!({
            "seq": 3,
            "workspace": workspace(),
            "sessions": [session()],
            "blocks": [block()],
        })
    }

    /// Adds unknown fields to `value` and every object nested in it, except
    /// inside the opaque `config` and `payload` objects.
    fn with_unknown_fields(value: Value) -> Value {
        match value {
            Value::Object(object) => {
                let mut extended: serde_json::Map<String, Value> = object
                    .into_iter()
                    .map(|(key, value)| {
                        let value = if key == "config" || key == "payload" {
                            value
                        } else {
                            with_unknown_fields(value)
                        };
                        (key, value)
                    })
                    .collect();
                extended.insert("added_in_a_later_version".to_owned(), json!({"x": [1]}));
                extended.insert("another_unknown".to_owned(), json!("text"));
                Value::Object(extended)
            }
            Value::Array(items) => {
                Value::Array(items.into_iter().map(with_unknown_fields).collect())
            }
            other => other,
        }
    }

    fn parses_ignoring_unknown_fields<T>(value: Value)
    where
        T: DeserializeOwned + Serialize + PartialEq + fmt::Debug,
    {
        let plain: T = serde_json::from_value(value.clone()).unwrap();
        let extended: T = serde_json::from_value(with_unknown_fields(value.clone())).unwrap();
        assert_eq!(plain, extended);
        assert_eq!(serde_json::to_value(&plain).unwrap(), value);
    }

    #[test]
    fn every_record_and_body_ignores_unknown_fields() {
        parses_ignoring_unknown_fields::<Workspace>(workspace());
        parses_ignoring_unknown_fields::<Session>(session());
        parses_ignoring_unknown_fields::<Block>(block());
        parses_ignoring_unknown_fields::<Snapshot>(snapshot());
        parses_ignoring_unknown_fields::<ListWorkspacesResponse>(
            json!({"workspaces": [workspace()]}),
        );
        parses_ignoring_unknown_fields::<ShowWorkspaceResponse>(
            json!({"workspace": workspace(), "sessions": [session()]}),
        );
        parses_ignoring_unknown_fields::<CreateWorkspaceRequest>(json!({"name": "sales"}));
        parses_ignoring_unknown_fields::<CreateWorkspaceResponse>(
            json!({"workspace": workspace(), "seq": 1}),
        );
        parses_ignoring_unknown_fields::<RenameWorkspaceRequest>(json!({"name": "revenue"}));
        parses_ignoring_unknown_fields::<RenameWorkspaceResponse>(
            json!({"workspace": workspace(), "seq": 2}),
        );
        parses_ignoring_unknown_fields::<RenameWorkspaceResponse>(
            json!({"workspace": workspace(), "seq": null}),
        );
        parses_ignoring_unknown_fields::<ListSessionsResponse>(json!({"sessions": [session()]}));
        parses_ignoring_unknown_fields::<CreateSessionRequest>(json!({}));
        parses_ignoring_unknown_fields::<CreateSessionResponse>(
            json!({"session": session(), "seq": 2}),
        );
        parses_ignoring_unknown_fields::<CloseSessionResponse>(
            json!({"session": session(), "seq": 3}),
        );
        parses_ignoring_unknown_fields::<AttachResponse>(
            json!({"session": session(), "snapshot": snapshot()}),
        );
        parses_ignoring_unknown_fields::<DetachResponse>(json!({"session": session()}));
    }

    #[test]
    fn idempotency_keys_are_validated() {
        let key = IdempotencyKey::new("create-sales-7f3a9c").unwrap();
        assert_eq!(key.as_str(), "create-sales-7f3a9c");
        assert_eq!(
            serde_json::to_value(&key).unwrap(),
            json!("create-sales-7f3a9c")
        );
        assert!(IdempotencyKey::new("k".repeat(IdempotencyKey::MAX_LEN)).is_ok());
        for invalid in [
            String::new(),
            "k".repeat(IdempotencyKey::MAX_LEN + 1),
            "with space".to_owned(),
            "tab\there".to_owned(),
            "caf\u{e9}".to_owned(),
        ] {
            assert_eq!(
                IdempotencyKey::new(invalid.clone()),
                Err(InvalidIdempotencyKey)
            );
            assert!(serde_json::from_value::<IdempotencyKey>(json!(invalid)).is_err());
        }
        assert_eq!(
            InvalidIdempotencyKey.to_error_body().code,
            ErrorCode::MissingIdempotencyKey
        );
    }
}
