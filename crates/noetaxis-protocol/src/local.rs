//! The local transport: how a client on the same machine finds, reaches and
//! authenticates to the daemon.
//!
//! The daemon listens on a loopback address and, once it is listening,
//! writes two owner-only files in its state directory: [`ADDRESS_FILE`], the
//! `host:port` it listens on, and [`TOKEN_FILE`], the local token.
//! A client reads both, sends the token as
//! `Authorization: Bearer <token>` ([`AUTHORIZATION_HEADER`],
//! [`BEARER_SCHEME`]) on every HTTP request and on the WebSocket upgrade of
//! the event stream and of a terminal's output stream, and calls the paths
//! below.
//!
//! Path templates name their parameters in braces, `{workspace_id}`,
//! `{session_id}`, `{source_id}`, `{block_id}`, `{query_id}`,
//! `{artifact_id}`, `{approval_id}` and `{terminal_id}`; the functions next
//! to them fill them in.
//! An Agent block is addressed by its `{block_id}`.
//! A page of an artifact takes its rows by the query parameters
//! [`PAGE_OFFSET_PARAM`] and [`PAGE_LIMIT_PARAM`] and answers
//! [`ARROW_STREAM_CONTENT_TYPE`]; the approvals of a workspace are narrowed
//! to the pending ones by [`APPROVAL_STATE_PARAM`], a terminal's snapshot
//! takes rows of history by [`TERMINAL_SCROLLBACK_PARAM`], and a page of an
//! Agent block's transcript takes its items by [`TRANSCRIPT_AFTER_PARAM`] and
//! [`TRANSCRIPT_LIMIT_PARAM`].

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

/// The query policy of a workspace's agent queries, `GET` shows the policy
/// in effect; no operation of the protocol changes it.
pub const QUERY_POLICY_PATH: &str = "/v1/workspaces/{workspace_id}/query-policy";

/// The approvals of a workspace, `GET` lists them, every one or, with the
/// query parameter [`APPROVAL_STATE_PARAM`], the pending ones.
pub const APPROVALS_PATH: &str = "/v1/workspaces/{workspace_id}/approvals";

/// The approval policy of a workspace, `GET` shows the policy in effect; no
/// operation of the protocol changes it.
pub const APPROVAL_POLICY_PATH: &str = "/v1/workspaces/{workspace_id}/approval-policy";

/// One approval, `GET` shows it.
pub const APPROVAL_PATH: &str = "/v1/approvals/{approval_id}";

/// Deciding an approval, `POST` with the decision; the decider is the
/// principal the daemon authenticated.
pub const DECIDE_APPROVAL_PATH: &str = "/v1/approvals/{approval_id}/decide";

/// The semantic correction proposals of a session, `POST` proposes one and
/// answers its approval, pending.
pub const CORRECTION_PROPOSALS_PATH: &str = "/v1/sessions/{session_id}/correction-proposals";

/// The query parameter of [`APPROVALS_PATH`] that narrows the list to the
/// approvals in one state; its one value is [`PENDING_APPROVAL_STATE`].
pub const APPROVAL_STATE_PARAM: &str = "state";

/// The value of [`APPROVAL_STATE_PARAM`] that lists the pending approvals.
pub const PENDING_APPROVAL_STATE: &str = "pending";

/// The terminals of a session, `POST` creates one and starts its process.
pub const TERMINALS_PATH: &str = "/v1/sessions/{session_id}/terminals";

/// One terminal, `GET` shows its status; its ID is its block's `blk_` ID.
pub const TERMINAL_PATH: &str = "/v1/terminals/{terminal_id}";

/// The snapshot of a terminal's screen, `GET`, with the query parameter
/// [`TERMINAL_SCROLLBACK_PARAM`] for rows of history.
pub const TERMINAL_SNAPSHOT_PATH: &str = "/v1/terminals/{terminal_id}/snapshot";

/// The output stream of a terminal, `GET` with a WebSocket upgrade.
pub const TERMINAL_OUTPUT_PATH: &str = "/v1/terminals/{terminal_id}/output";

/// Sending input to a terminal, `POST`.
pub const TERMINAL_INPUT_PATH: &str = "/v1/terminals/{terminal_id}/input";

/// Resizing a terminal, `POST`.
pub const TERMINAL_RESIZE_PATH: &str = "/v1/terminals/{terminal_id}/resize";

/// Sending a signal to a terminal's process, `POST`.
pub const TERMINAL_SIGNAL_PATH: &str = "/v1/terminals/{terminal_id}/signal";

/// The query parameter of [`TERMINAL_SNAPSHOT_PATH`] that holds how many rows
/// of history above the screen to answer, at most
/// [`MAX_SNAPSHOT_SCROLLBACK_ROWS`](crate::terminal::MAX_SNAPSHOT_SCROLLBACK_ROWS);
/// absent, none.
pub const TERMINAL_SCROLLBACK_PARAM: &str = "scrollback";

/// The Agent blocks of a session, `POST` creates one with its first user
/// message and starts its first turn.
pub const AGENT_BLOCKS_PATH: &str = "/v1/sessions/{session_id}/agent-blocks";

/// One Agent block, `GET` shows its status; its ID is its block's `blk_` ID.
pub const AGENT_BLOCK_PATH: &str = "/v1/agent-blocks/{block_id}";

/// Sending a user message to an Agent block, `POST`; it starts the block's
/// next turn.
pub const AGENT_MESSAGES_PATH: &str = "/v1/agent-blocks/{block_id}/messages";

/// Resuming an interrupted or failed Agent block, `POST`.
pub const AGENT_RESUME_PATH: &str = "/v1/agent-blocks/{block_id}/resume";

/// A page of an Agent block's transcript, `GET` with the query parameters
/// [`TRANSCRIPT_AFTER_PARAM`] and [`TRANSCRIPT_LIMIT_PARAM`].
pub const AGENT_TRANSCRIPT_PATH: &str = "/v1/agent-blocks/{block_id}/transcript";

/// The permission requests of an Agent block, `POST` asks whether Claude
/// Code may use a tool; the MCP server the daemon gives the block sends it.
pub const AGENT_PERMISSIONS_PATH: &str = "/v1/agent-blocks/{block_id}/permission-requests";

/// The query parameter of [`AGENT_TRANSCRIPT_PATH`] that holds the index of
/// the last item the client has, 0 for none; the page holds the items after
/// it. Absent, it is 0.
pub const TRANSCRIPT_AFTER_PARAM: &str = "after";

/// The query parameter of [`AGENT_TRANSCRIPT_PATH`] that holds the most
/// items of the page, at least 1; absent, it is
/// [`DEFAULT_TRANSCRIPT_PAGE_ITEMS`](crate::agent::DEFAULT_TRANSCRIPT_PAGE_ITEMS),
/// and above
/// [`MAX_TRANSCRIPT_PAGE_ITEMS`](crate::agent::MAX_TRANSCRIPT_PAGE_ITEMS) it
/// is lowered to it.
pub const TRANSCRIPT_LIMIT_PARAM: &str = "limit";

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

/// The schema of a source's latest recorded discovery, `GET`.
pub const SOURCE_SCHEMA_PATH: &str = "/v1/sources/{source_id}/schema";

/// The semantic model of a source's latest recorded discovery, `GET`.
pub const SEMANTIC_MODEL_PATH: &str = "/v1/sources/{source_id}/semantic-model";

/// Resolving a term against a source's semantic model, `POST`; it reads
/// only, so it takes no idempotency key.
pub const RESOLVE_TERMS_PATH: &str = "/v1/sources/{source_id}/resolve-terms";

/// Validating a statement against a source without running it, `POST`; it
/// reads only, so it takes no idempotency key.
pub const VALIDATE_STATEMENT_PATH: &str = "/v1/sources/{source_id}/validate";

/// The verified knowledge of a source's graph, its declared and approved
/// items, `GET`.
pub const VERIFIED_KNOWLEDGE_PATH: &str = "/v1/sources/{source_id}/knowledge";

/// The SQL blocks of a session, `POST` creates one.
pub const BLOCKS_PATH: &str = "/v1/sessions/{session_id}/blocks";

/// The agent queries of a session, `POST` creates an SQL block, queues its
/// query as an agent request under the daemon's query policy and answers
/// both.
pub const AGENT_QUERIES_PATH: &str = "/v1/sessions/{session_id}/agent-queries";

/// Executing an SQL block, `POST`.
pub const EXECUTE_BLOCK_PATH: &str = "/v1/blocks/{block_id}/execute";

/// One query, `GET` shows it.
pub const QUERY_PATH: &str = "/v1/queries/{query_id}";

/// Cancelling a query, `POST`.
pub const CANCEL_QUERY_PATH: &str = "/v1/queries/{query_id}/cancel";

/// One artifact, `GET` shows its metadata.
pub const ARTIFACT_PATH: &str = "/v1/artifacts/{artifact_id}";

/// A page of an artifact's rows, `GET` with the query parameters
/// [`PAGE_OFFSET_PARAM`] and [`PAGE_LIMIT_PARAM`]; it answers an Arrow IPC
/// stream, [`ARROW_STREAM_CONTENT_TYPE`].
pub const ARTIFACT_PAGE_PATH: &str = "/v1/artifacts/{artifact_id}/page";

/// Deleting an artifact, `POST`.
pub const DELETE_ARTIFACT_PATH: &str = "/v1/artifacts/{artifact_id}/delete";

/// The query parameter of [`ARTIFACT_PAGE_PATH`] that holds the index of the
/// page's first row, from 0; absent, it is 0.
pub const PAGE_OFFSET_PARAM: &str = "offset";

/// The query parameter of [`ARTIFACT_PAGE_PATH`] that holds the most rows of
/// the page, at least 1; absent, it is [`DEFAULT_PAGE_LIMIT`].
pub const PAGE_LIMIT_PARAM: &str = "limit";

/// The most rows of a page whose request has no [`PAGE_LIMIT_PARAM`].
pub const DEFAULT_PAGE_LIMIT: u64 = 8192;

/// The content type of a page of an artifact: an Arrow IPC stream whose
/// first message is the schema.
pub const ARROW_STREAM_CONTENT_TYPE: &str = "application/vnd.apache.arrow.stream";

/// The content type of an artifact as the daemon keeps it: an Arrow IPC file.
pub const ARROW_FILE_CONTENT_TYPE: &str = "application/vnd.apache.arrow.file";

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

/// [`QUERY_POLICY_PATH`] for `workspace_id`.
pub fn query_policy_path(workspace_id: &str) -> String {
    QUERY_POLICY_PATH.replace("{workspace_id}", workspace_id)
}

/// [`APPROVALS_PATH`] for `workspace_id`, which lists every approval.
pub fn approvals_path(workspace_id: &str) -> String {
    APPROVALS_PATH.replace("{workspace_id}", workspace_id)
}

/// [`APPROVALS_PATH`] for `workspace_id` with the query parameter that lists
/// the pending approvals only.
pub fn pending_approvals_uri(workspace_id: &str) -> String {
    format!(
        "{}?{APPROVAL_STATE_PARAM}={PENDING_APPROVAL_STATE}",
        approvals_path(workspace_id)
    )
}

/// [`APPROVAL_POLICY_PATH`] for `workspace_id`.
pub fn approval_policy_path(workspace_id: &str) -> String {
    APPROVAL_POLICY_PATH.replace("{workspace_id}", workspace_id)
}

/// [`APPROVAL_PATH`] for `approval_id`.
pub fn approval_path(approval_id: &str) -> String {
    APPROVAL_PATH.replace("{approval_id}", approval_id)
}

/// [`DECIDE_APPROVAL_PATH`] for `approval_id`.
pub fn decide_approval_path(approval_id: &str) -> String {
    DECIDE_APPROVAL_PATH.replace("{approval_id}", approval_id)
}

/// [`CORRECTION_PROPOSALS_PATH`] for `session_id`.
pub fn correction_proposals_path(session_id: &str) -> String {
    CORRECTION_PROPOSALS_PATH.replace("{session_id}", session_id)
}

/// [`TERMINALS_PATH`] for `session_id`.
pub fn terminals_path(session_id: &str) -> String {
    TERMINALS_PATH.replace("{session_id}", session_id)
}

/// [`TERMINAL_PATH`] for `terminal_id`.
pub fn terminal_path(terminal_id: &str) -> String {
    TERMINAL_PATH.replace("{terminal_id}", terminal_id)
}

/// [`TERMINAL_SNAPSHOT_PATH`] for `terminal_id`, without rows of history.
pub fn terminal_snapshot_path(terminal_id: &str) -> String {
    TERMINAL_SNAPSHOT_PATH.replace("{terminal_id}", terminal_id)
}

/// [`TERMINAL_SNAPSHOT_PATH`] for `terminal_id` with at most `rows` rows of
/// history.
pub fn terminal_snapshot_uri(terminal_id: &str, rows: u64) -> String {
    format!(
        "{}?{TERMINAL_SCROLLBACK_PARAM}={rows}",
        terminal_snapshot_path(terminal_id)
    )
}

/// [`TERMINAL_OUTPUT_PATH`] for `terminal_id`.
pub fn terminal_output_path(terminal_id: &str) -> String {
    TERMINAL_OUTPUT_PATH.replace("{terminal_id}", terminal_id)
}

/// [`TERMINAL_INPUT_PATH`] for `terminal_id`.
pub fn terminal_input_path(terminal_id: &str) -> String {
    TERMINAL_INPUT_PATH.replace("{terminal_id}", terminal_id)
}

/// [`TERMINAL_RESIZE_PATH`] for `terminal_id`.
pub fn terminal_resize_path(terminal_id: &str) -> String {
    TERMINAL_RESIZE_PATH.replace("{terminal_id}", terminal_id)
}

/// [`TERMINAL_SIGNAL_PATH`] for `terminal_id`.
pub fn terminal_signal_path(terminal_id: &str) -> String {
    TERMINAL_SIGNAL_PATH.replace("{terminal_id}", terminal_id)
}

/// [`AGENT_BLOCKS_PATH`] for `session_id`.
pub fn agent_blocks_path(session_id: &str) -> String {
    AGENT_BLOCKS_PATH.replace("{session_id}", session_id)
}

/// [`AGENT_BLOCK_PATH`] for `block_id`.
pub fn agent_block_path(block_id: &str) -> String {
    AGENT_BLOCK_PATH.replace("{block_id}", block_id)
}

/// [`AGENT_MESSAGES_PATH`] for `block_id`.
pub fn agent_messages_path(block_id: &str) -> String {
    AGENT_MESSAGES_PATH.replace("{block_id}", block_id)
}

/// [`AGENT_RESUME_PATH`] for `block_id`.
pub fn agent_resume_path(block_id: &str) -> String {
    AGENT_RESUME_PATH.replace("{block_id}", block_id)
}

/// [`AGENT_TRANSCRIPT_PATH`] for `block_id`, without its query parameters.
pub fn agent_transcript_path(block_id: &str) -> String {
    AGENT_TRANSCRIPT_PATH.replace("{block_id}", block_id)
}

/// [`AGENT_TRANSCRIPT_PATH`] for `block_id` with the page of at most `limit`
/// items after the index `after`.
pub fn agent_transcript_uri(block_id: &str, after: u64, limit: u64) -> String {
    format!(
        "{}?{TRANSCRIPT_AFTER_PARAM}={after}&{TRANSCRIPT_LIMIT_PARAM}={limit}",
        agent_transcript_path(block_id)
    )
}

/// [`AGENT_PERMISSIONS_PATH`] for `block_id`.
pub fn agent_permissions_path(block_id: &str) -> String {
    AGENT_PERMISSIONS_PATH.replace("{block_id}", block_id)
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

/// [`SOURCE_SCHEMA_PATH`] for `source_id`.
pub fn source_schema_path(source_id: &str) -> String {
    SOURCE_SCHEMA_PATH.replace("{source_id}", source_id)
}

/// [`SEMANTIC_MODEL_PATH`] for `source_id`.
pub fn semantic_model_path(source_id: &str) -> String {
    SEMANTIC_MODEL_PATH.replace("{source_id}", source_id)
}

/// [`RESOLVE_TERMS_PATH`] for `source_id`.
pub fn resolve_terms_path(source_id: &str) -> String {
    RESOLVE_TERMS_PATH.replace("{source_id}", source_id)
}

/// [`VALIDATE_STATEMENT_PATH`] for `source_id`.
pub fn validate_statement_path(source_id: &str) -> String {
    VALIDATE_STATEMENT_PATH.replace("{source_id}", source_id)
}

/// [`VERIFIED_KNOWLEDGE_PATH`] for `source_id`.
pub fn verified_knowledge_path(source_id: &str) -> String {
    VERIFIED_KNOWLEDGE_PATH.replace("{source_id}", source_id)
}

/// [`BLOCKS_PATH`] for `session_id`.
pub fn blocks_path(session_id: &str) -> String {
    BLOCKS_PATH.replace("{session_id}", session_id)
}

/// [`AGENT_QUERIES_PATH`] for `session_id`.
pub fn agent_queries_path(session_id: &str) -> String {
    AGENT_QUERIES_PATH.replace("{session_id}", session_id)
}

/// [`EXECUTE_BLOCK_PATH`] for `block_id`.
pub fn execute_block_path(block_id: &str) -> String {
    EXECUTE_BLOCK_PATH.replace("{block_id}", block_id)
}

/// [`QUERY_PATH`] for `query_id`.
pub fn query_path(query_id: &str) -> String {
    QUERY_PATH.replace("{query_id}", query_id)
}

/// [`CANCEL_QUERY_PATH`] for `query_id`.
pub fn cancel_query_path(query_id: &str) -> String {
    CANCEL_QUERY_PATH.replace("{query_id}", query_id)
}

/// [`ARTIFACT_PATH`] for `artifact_id`.
pub fn artifact_path(artifact_id: &str) -> String {
    ARTIFACT_PATH.replace("{artifact_id}", artifact_id)
}

/// [`ARTIFACT_PAGE_PATH`] for `artifact_id`, without its query parameters.
pub fn artifact_page_path(artifact_id: &str) -> String {
    ARTIFACT_PAGE_PATH.replace("{artifact_id}", artifact_id)
}

/// [`ARTIFACT_PAGE_PATH`] for `artifact_id` with the page of at most `limit`
/// rows from the row `offset`.
pub fn artifact_page_uri(artifact_id: &str, offset: u64, limit: u64) -> String {
    format!(
        "{}?{PAGE_OFFSET_PARAM}={offset}&{PAGE_LIMIT_PARAM}={limit}",
        artifact_page_path(artifact_id)
    )
}

/// [`DELETE_ARTIFACT_PATH`] for `artifact_id`.
pub fn delete_artifact_path(artifact_id: &str) -> String {
    DELETE_ARTIFACT_PATH.replace("{artifact_id}", artifact_id)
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
            QUERY_POLICY_PATH,
            APPROVALS_PATH,
            APPROVAL_POLICY_PATH,
            APPROVAL_PATH,
            DECIDE_APPROVAL_PATH,
            CORRECTION_PROPOSALS_PATH,
            CLOSE_SESSION_PATH,
            ATTACH_SESSION_PATH,
            DETACH_SESSION_PATH,
            SOURCES_PATH,
            SOURCE_PATH,
            REMOVE_SOURCE_PATH,
            DISCOVER_SOURCE_PATH,
            SOURCE_SCHEMA_PATH,
            SEMANTIC_MODEL_PATH,
            RESOLVE_TERMS_PATH,
            VALIDATE_STATEMENT_PATH,
            VERIFIED_KNOWLEDGE_PATH,
            BLOCKS_PATH,
            AGENT_QUERIES_PATH,
            EXECUTE_BLOCK_PATH,
            QUERY_PATH,
            CANCEL_QUERY_PATH,
            ARTIFACT_PATH,
            ARTIFACT_PAGE_PATH,
            DELETE_ARTIFACT_PATH,
            TERMINALS_PATH,
            TERMINAL_PATH,
            TERMINAL_SNAPSHOT_PATH,
            TERMINAL_OUTPUT_PATH,
            TERMINAL_INPUT_PATH,
            TERMINAL_RESIZE_PATH,
            TERMINAL_SIGNAL_PATH,
            AGENT_BLOCKS_PATH,
            AGENT_BLOCK_PATH,
            AGENT_MESSAGES_PATH,
            AGENT_RESUME_PATH,
            AGENT_TRANSCRIPT_PATH,
            AGENT_PERMISSIONS_PATH,
        ] {
            assert!(template.starts_with(&format!("{V1_PREFIX}/")));
        }
        assert!(!NEGOTIATE_PATH.starts_with(V1_PREFIX));
        assert_eq!(workspace_path("ws_a"), "/v1/workspaces/ws_a");
        assert_eq!(rename_workspace_path("ws_a"), "/v1/workspaces/ws_a/rename");
        assert_eq!(sessions_path("ws_a"), "/v1/workspaces/ws_a/sessions");
        assert_eq!(snapshot_path("ws_a"), "/v1/workspaces/ws_a/snapshot");
        assert_eq!(events_path("ws_a"), "/v1/workspaces/ws_a/events");
        assert_eq!(
            query_policy_path("ws_a"),
            "/v1/workspaces/ws_a/query-policy"
        );
        assert_eq!(close_session_path("ses_b"), "/v1/sessions/ses_b/close");
        assert_eq!(attach_session_path("ses_b"), "/v1/sessions/ses_b/attach");
        assert_eq!(detach_session_path("ses_b"), "/v1/sessions/ses_b/detach");
        assert_eq!(sources_path("ws_a"), "/v1/workspaces/ws_a/sources");
        assert_eq!(source_path("src_c"), "/v1/sources/src_c");
        assert_eq!(remove_source_path("src_c"), "/v1/sources/src_c/remove");
        assert_eq!(discover_source_path("src_c"), "/v1/sources/src_c/discover");
        assert_eq!(source_schema_path("src_c"), "/v1/sources/src_c/schema");
        assert_eq!(
            semantic_model_path("src_c"),
            "/v1/sources/src_c/semantic-model"
        );
        assert_eq!(
            resolve_terms_path("src_c"),
            "/v1/sources/src_c/resolve-terms"
        );
        assert_eq!(
            validate_statement_path("src_c"),
            "/v1/sources/src_c/validate"
        );
        assert_eq!(
            verified_knowledge_path("src_c"),
            "/v1/sources/src_c/knowledge"
        );
        assert_eq!(blocks_path("ses_b"), "/v1/sessions/ses_b/blocks");
        assert_eq!(
            agent_queries_path("ses_b"),
            "/v1/sessions/ses_b/agent-queries"
        );
        assert_eq!(execute_block_path("blk_d"), "/v1/blocks/blk_d/execute");
        assert_eq!(query_path("qry_e"), "/v1/queries/qry_e");
        assert_eq!(cancel_query_path("qry_e"), "/v1/queries/qry_e/cancel");
        assert_eq!(artifact_path("art_f"), "/v1/artifacts/art_f");
        assert_eq!(artifact_page_path("art_f"), "/v1/artifacts/art_f/page");
        assert_eq!(
            artifact_page_uri("art_f", 16384, 100),
            "/v1/artifacts/art_f/page?offset=16384&limit=100"
        );
        assert_eq!(delete_artifact_path("art_f"), "/v1/artifacts/art_f/delete");
        assert_eq!(approvals_path("ws_a"), "/v1/workspaces/ws_a/approvals");
        assert_eq!(
            pending_approvals_uri("ws_a"),
            "/v1/workspaces/ws_a/approvals?state=pending"
        );
        assert_eq!(
            approval_policy_path("ws_a"),
            "/v1/workspaces/ws_a/approval-policy"
        );
        assert_eq!(approval_path("apr_g"), "/v1/approvals/apr_g");
        assert_eq!(decide_approval_path("apr_g"), "/v1/approvals/apr_g/decide");
        assert_eq!(
            correction_proposals_path("ses_b"),
            "/v1/sessions/ses_b/correction-proposals"
        );
        assert_eq!(terminals_path("ses_b"), "/v1/sessions/ses_b/terminals");
        assert_eq!(terminal_path("blk_d"), "/v1/terminals/blk_d");
        assert_eq!(
            terminal_snapshot_path("blk_d"),
            "/v1/terminals/blk_d/snapshot"
        );
        assert_eq!(
            terminal_snapshot_uri("blk_d", 200),
            "/v1/terminals/blk_d/snapshot?scrollback=200"
        );
        assert_eq!(terminal_output_path("blk_d"), "/v1/terminals/blk_d/output");
        assert_eq!(terminal_input_path("blk_d"), "/v1/terminals/blk_d/input");
        assert_eq!(terminal_resize_path("blk_d"), "/v1/terminals/blk_d/resize");
        assert_eq!(terminal_signal_path("blk_d"), "/v1/terminals/blk_d/signal");
        assert_eq!(
            agent_blocks_path("ses_b"),
            "/v1/sessions/ses_b/agent-blocks"
        );
        assert_eq!(agent_block_path("blk_h"), "/v1/agent-blocks/blk_h");
        assert_eq!(
            agent_messages_path("blk_h"),
            "/v1/agent-blocks/blk_h/messages"
        );
        assert_eq!(agent_resume_path("blk_h"), "/v1/agent-blocks/blk_h/resume");
        assert_eq!(
            agent_transcript_path("blk_h"),
            "/v1/agent-blocks/blk_h/transcript"
        );
        assert_eq!(
            agent_transcript_uri("blk_h", 40, 100),
            "/v1/agent-blocks/blk_h/transcript?after=40&limit=100"
        );
        assert_eq!(
            agent_permissions_path("blk_h"),
            "/v1/agent-blocks/blk_h/permission-requests"
        );
        assert_eq!(
            (TRANSCRIPT_AFTER_PARAM, TRANSCRIPT_LIMIT_PARAM),
            ("after", "limit")
        );
    }

    #[test]
    fn arrow_content_types_name_the_ipc_formats() {
        assert_eq!(
            ARROW_STREAM_CONTENT_TYPE,
            "application/vnd.apache.arrow.stream"
        );
        assert_eq!(ARROW_FILE_CONTENT_TYPE, "application/vnd.apache.arrow.file");
        assert_eq!((PAGE_OFFSET_PARAM, PAGE_LIMIT_PARAM), ("offset", "limit"));
        assert_eq!(DEFAULT_PAGE_LIMIT, 8192);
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
