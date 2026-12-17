//! The local transport: how a client on the same machine finds, reaches and
//! authenticates to the daemon.
//!
//! The daemon listens on a loopback address and, once it is listening,
//! writes two owner-only files in its state directory: [`ADDRESS_FILE`], the
//! `host:port` it listens on, and [`TOKEN_FILE`], the local token.
//! A client reads both, sends the token as
//! `Authorization: Bearer <token>` ([`AUTHORIZATION_HEADER`],
//! [`BEARER_SCHEME`]) on every HTTP request and on the WebSocket upgrade of
//! the event stream, and calls the paths below.
//!
//! Path templates name their parameters in braces, `{workspace_id}`,
//! `{session_id}` and `{source_id}`; the functions next to them fill them in.

/// The file in the state directory that holds the daemon's listening address,
/// `host:port`, on one line.
pub const ADDRESS_FILE: &str = "listen-address";

/// The file in the state directory that holds the local token on one line.
pub const TOKEN_FILE: &str = "local-token";

/// The HTTP header that carries the local token.
pub const AUTHORIZATION_HEADER: &str = "authorization";

/// The authentication scheme of [`AUTHORIZATION_HEADER`]: its value is
/// `Bearer <token>`.
pub const BEARER_SCHEME: &str = "Bearer";

/// The HTTP header that carries a mutating request's idempotency key.
pub const IDEMPOTENCY_KEY_HEADER: &str = "idempotency-key";

/// Version negotiation, `POST`; outside the versioned prefix, since it is how
/// a client learns the version.
pub const NEGOTIATE_PATH: &str = "/negotiate";

/// The prefix of every path of version 1.
pub const V1_PREFIX: &str = "/v1";

/// Workspaces: `GET` lists them, `POST` creates one.
pub const WORKSPACES_PATH: &str = "/v1/workspaces";

/// One workspace, `GET` shows it with its sessions.
pub const WORKSPACE_PATH: &str = "/v1/workspaces/{workspace_id}";

/// Renaming a workspace, `POST`.
pub const RENAME_WORKSPACE_PATH: &str = "/v1/workspaces/{workspace_id}/rename";

/// The sessions of a workspace: `GET` lists them, `POST` creates one.
pub const SESSIONS_PATH: &str = "/v1/workspaces/{workspace_id}/sessions";

/// The snapshot of a workspace, `GET`.
pub const SNAPSHOT_PATH: &str = "/v1/workspaces/{workspace_id}/snapshot";

/// The event stream of a workspace, `GET` with a WebSocket upgrade.
pub const EVENTS_PATH: &str = "/v1/workspaces/{workspace_id}/events";

/// Closing a session, `POST`.
pub const CLOSE_SESSION_PATH: &str = "/v1/sessions/{session_id}/close";

/// Attaching to a session, `POST`.
pub const ATTACH_SESSION_PATH: &str = "/v1/sessions/{session_id}/attach";

/// Detaching from a session, `POST`.
pub const DETACH_SESSION_PATH: &str = "/v1/sessions/{session_id}/detach";

/// The sources of a workspace: `GET` lists them, `POST` registers one.
pub const SOURCES_PATH: &str = "/v1/workspaces/{workspace_id}/sources";

/// One source, `GET` shows it with its latest recorded discovery.
pub const SOURCE_PATH: &str = "/v1/sources/{source_id}";

/// Removing a source, `POST`.
pub const REMOVE_SOURCE_PATH: &str = "/v1/sources/{source_id}/remove";

/// Discovering a source, `POST`.
pub const DISCOVER_SOURCE_PATH: &str = "/v1/sources/{source_id}/discover";

/// The value of [`AUTHORIZATION_HEADER`] for `token`.
pub fn bearer(token: &str) -> String {
    format!("{BEARER_SCHEME} {token}")
}

/// The token of an [`AUTHORIZATION_HEADER`] value, if it uses
/// [`BEARER_SCHEME`]; the scheme is matched without regard to case.
pub fn bearer_token(value: &str) -> Option<&str> {
    let (scheme, token) = value.split_once(' ')?;
    (scheme.eq_ignore_ascii_case(BEARER_SCHEME) && !token.is_empty()).then_some(token)
}

/// [`WORKSPACE_PATH`] for `workspace_id`.
pub fn workspace_path(workspace_id: &str) -> String {
    WORKSPACE_PATH.replace("{workspace_id}", workspace_id)
}

/// [`RENAME_WORKSPACE_PATH`] for `workspace_id`.
pub fn rename_workspace_path(workspace_id: &str) -> String {
    RENAME_WORKSPACE_PATH.replace("{workspace_id}", workspace_id)
}

/// [`SESSIONS_PATH`] for `workspace_id`.
pub fn sessions_path(workspace_id: &str) -> String {
    SESSIONS_PATH.replace("{workspace_id}", workspace_id)
}

/// [`SNAPSHOT_PATH`] for `workspace_id`.
pub fn snapshot_path(workspace_id: &str) -> String {
    SNAPSHOT_PATH.replace("{workspace_id}", workspace_id)
}

/// [`EVENTS_PATH`] for `workspace_id`.
pub fn events_path(workspace_id: &str) -> String {
    EVENTS_PATH.replace("{workspace_id}", workspace_id)
}

/// [`CLOSE_SESSION_PATH`] for `session_id`.
pub fn close_session_path(session_id: &str) -> String {
    CLOSE_SESSION_PATH.replace("{session_id}", session_id)
}

/// [`ATTACH_SESSION_PATH`] for `session_id`.
pub fn attach_session_path(session_id: &str) -> String {
    ATTACH_SESSION_PATH.replace("{session_id}", session_id)
}

/// [`DETACH_SESSION_PATH`] for `session_id`.
pub fn detach_session_path(session_id: &str) -> String {
    DETACH_SESSION_PATH.replace("{session_id}", session_id)
}

/// [`SOURCES_PATH`] for `workspace_id`.
pub fn sources_path(workspace_id: &str) -> String {
    SOURCES_PATH.replace("{workspace_id}", workspace_id)
}

/// [`SOURCE_PATH`] for `source_id`.
pub fn source_path(source_id: &str) -> String {
    SOURCE_PATH.replace("{source_id}", source_id)
}

/// [`REMOVE_SOURCE_PATH`] for `source_id`.
pub fn remove_source_path(source_id: &str) -> String {
    REMOVE_SOURCE_PATH.replace("{source_id}", source_id)
}

/// [`DISCOVER_SOURCE_PATH`] for `source_id`.
pub fn discover_source_path(source_id: &str) -> String {
    DISCOVER_SOURCE_PATH.replace("{source_id}", source_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versioned_paths_sit_under_the_v1_prefix_and_fill_their_parameters() {
        for template in [
            WORKSPACES_PATH,
            WORKSPACE_PATH,
            RENAME_WORKSPACE_PATH,
            SESSIONS_PATH,
            SNAPSHOT_PATH,
            EVENTS_PATH,
            CLOSE_SESSION_PATH,
            ATTACH_SESSION_PATH,
            DETACH_SESSION_PATH,
            SOURCES_PATH,
            SOURCE_PATH,
            REMOVE_SOURCE_PATH,
            DISCOVER_SOURCE_PATH,
        ] {
            assert!(template.starts_with(&format!("{V1_PREFIX}/")));
        }
        assert!(!NEGOTIATE_PATH.starts_with(V1_PREFIX));
        assert_eq!(workspace_path("ws_a"), "/v1/workspaces/ws_a");
        assert_eq!(rename_workspace_path("ws_a"), "/v1/workspaces/ws_a/rename");
        assert_eq!(sessions_path("ws_a"), "/v1/workspaces/ws_a/sessions");
        assert_eq!(snapshot_path("ws_a"), "/v1/workspaces/ws_a/snapshot");
        assert_eq!(events_path("ws_a"), "/v1/workspaces/ws_a/events");
        assert_eq!(close_session_path("ses_b"), "/v1/sessions/ses_b/close");
        assert_eq!(attach_session_path("ses_b"), "/v1/sessions/ses_b/attach");
        assert_eq!(detach_session_path("ses_b"), "/v1/sessions/ses_b/detach");
        assert_eq!(sources_path("ws_a"), "/v1/workspaces/ws_a/sources");
        assert_eq!(source_path("src_c"), "/v1/sources/src_c");
        assert_eq!(remove_source_path("src_c"), "/v1/sources/src_c/remove");
        assert_eq!(discover_source_path("src_c"), "/v1/sources/src_c/discover");
    }

    #[test]
    fn bearer_values_round_trip() {
        assert_eq!(bearer("abc"), "Bearer abc");
        assert_eq!(bearer_token(&bearer("abc")), Some("abc"));
        assert_eq!(bearer_token("bearer abc"), Some("abc"));
        assert_eq!(bearer_token("Basic abc"), None);
        assert_eq!(bearer_token("Bearer "), None);
        assert_eq!(bearer_token("Bearer"), None);
    }
}
