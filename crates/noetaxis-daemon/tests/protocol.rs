//! The HTTP side of session protocol version 1 against a real `noetaxisd run`
//! over real sockets: the readiness line and its address, version
//! negotiation, local authentication, workspaces and sessions checked
//! against the store through `noetaxisd workspace show`, attach and detach,
//! idempotency across connections and a restart, snapshots, the refusal of a
//! non-loopback listener and a local token that never leaves the token file.
//!
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, listening on a port the operating system chose, so
//! test binaries and copies of them run side by side; no fixed sleep gates an
//! assertion (see `daemon_support`).

mod daemon_support;
mod scratch_support;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

use noetaxis_daemon::id::{SessionId, WorkspaceId};
use noetaxis_daemon::store::{BlockConfig, BlockLimits, SqlBlock, Store};
use noetaxis_protocol::local::{
    self, ADDRESS_FILE, NEGOTIATE_PATH, TOKEN_FILE, WORKSPACES_PATH, bearer,
};
use noetaxis_protocol::{
    AttachResponse, CloseSessionResponse, CreateSessionResponse, CreateWorkspaceResponse,
    DetachResponse, ErrorBody, ErrorCode, ListSessionsResponse, ListWorkspacesResponse,
    NegotiateResponse, RenameWorkspaceResponse, Session, SessionState, ShowWorkspaceResponse,
    Snapshot, Workspace,
};
use serde_json::json;

use daemon_support::{Client, Daemon, Reply, websocket_handshake};
use scratch_support::Scratch;

/// A fresh directory for one test; its state directory is `state` inside
/// it, which does not exist yet.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-protocol", test);
    fs::create_dir(&dir).unwrap();
    dir
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// The stdout lines of the administrative command `args` on `state_dir`,
/// which must succeed without writing to stderr.
fn admin(state_dir: &Path, args: &[&str]) -> Vec<String> {
    let output = noetaxisd(state_dir, args).output().unwrap();
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{args:?}: {stderr}");
    assert!(stderr.is_empty(), "{args:?}: {stderr}");
    text(&output.stdout).lines().map(str::to_owned).collect()
}

fn noetaxisd(state_dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_noetaxisd"));
    command
        .arg("--state-dir")
        .arg(state_dir)
        .args(args)
        .env_remove("NOETAXIS_STATE_DIR");
    command
}

/// `noetaxisd workspace show <id>`: the workspace, its sessions and its
/// events, as the store holds them.
fn show(state_dir: &Path, id: &str) -> Vec<String> {
    admin(state_dir, &["workspace", "show", id])
}

fn workspace_line(workspace: &Workspace) -> String {
    format!(
        "workspace {} seq={} name={}",
        workspace.id, workspace.last_seq, workspace.name
    )
}

fn session_line(session: &Session) -> String {
    let state = match session.state {
        SessionState::Open => "open",
        SessionState::Closed => "closed",
    };
    format!("session {} {state}", session.id)
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn create_workspace(client: &mut Client, key: &str, name: &str) -> CreateWorkspaceResponse {
    client
        .post(
            WORKSPACES_PATH,
            Some(key),
            &json!({ "name": name }).to_string(),
        )
        .json()
}

fn create_session(client: &mut Client, key: &str, workspace_id: &str) -> CreateSessionResponse {
    client
        .post(&local::sessions_path(workspace_id), Some(key), "{}")
        .json()
}

fn close_session(client: &mut Client, key: &str, session_id: &str) -> Reply {
    client.post(&local::close_session_path(session_id), Some(key), "")
}

fn assert_refused(reply: &Reply, status: u16, code: ErrorCode) -> ErrorBody {
    let error = reply.error(status);
    assert_eq!(error.code, code, "{}", reply.body);
    assert!(!error.message.is_empty(), "{}", reply.body);
    error
}

#[test]
fn the_readiness_line_names_a_loopback_address_that_accepts_protocol_connections() {
    let dir = scratch("readiness-address");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);

    let address = daemon.address();
    assert!(address.ip().is_loopback(), "{address}");
    assert_ne!(address.port(), 0);
    assert_eq!(
        daemon.readiness(),
        format!(
            "noetaxisd ready listen={address} state-dir={}",
            state_dir.display()
        )
    );
    for file in [ADDRESS_FILE, TOKEN_FILE] {
        assert_eq!(mode(&state_dir.join(file)), 0o600, "{file}");
    }
    let token = daemon.token();
    assert_eq!(token.len(), 64, "a 256-bit token in hexadecimal");
    assert!(
        token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    );

    let mut client = daemon.client();
    let listed: ListWorkspacesResponse = client.get(WORKSPACES_PATH).json();
    assert!(listed.workspaces.is_empty());
    let negotiated: NegotiateResponse = client
        .post(NEGOTIATE_PATH, None, r#"{"versions": [1]}"#)
        .json();
    assert_eq!(negotiated.version, 1);
}

#[test]
fn negotiation_chooses_version_1_from_an_offer_that_includes_it() {
    let dir = scratch("negotiate-accepted");
    let daemon = Daemon::start(&dir.join("state"));
    let mut client = daemon.client();
    for offer in [
        r#"{"versions": [1]}"#,
        r#"{"versions": [0, 1, 7]}"#,
        r#"{"versions": [7, 1], "client": "a later client", "extra": {"x": 1}}"#,
    ] {
        let reply = client.post(NEGOTIATE_PATH, None, offer);
        assert_eq!(reply.json::<NegotiateResponse>().version, 1, "{offer}");
        assert_eq!(reply.body, r#"{"version":1}"#);
    }
}

#[test]
fn negotiation_refuses_an_offer_of_only_unsupported_versions_with_the_supported_ones() {
    let dir = scratch("negotiate-refused");
    let daemon = Daemon::start(&dir.join("state"));
    let mut client = daemon.client();
    for offer in [r#"{"versions": [2, 3]}"#, r#"{"versions": []}"#] {
        let error = assert_refused(
            &client.post(NEGOTIATE_PATH, None, offer),
            400,
            ErrorCode::UnsupportedVersion,
        );
        assert_eq!(error.supported_versions, Some(vec![1]), "{offer}");
    }
    assert_refused(
        &client.post(NEGOTIATE_PATH, None, r#"{"version": "one"}"#),
        400,
        ErrorCode::InvalidRequest,
    );
}

#[test]
fn requests_and_upgrades_without_a_valid_local_token_are_refused_and_succeed_with_it() {
    let dir = scratch("authentication");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let token = daemon.token().to_owned();
    let mut client = daemon.client();
    let workspace = create_workspace(&mut client, "setup-workspace", "Guarded").workspace;
    let session = create_session(&mut client, "setup-session", &workspace.id).session;
    let shown = show(&state_dir, &workspace.id);
    let listed = admin(&state_dir, &["workspace", "list"]);

    // Every route, the negotiation and the mutations with their keys
    // included, and a path no route has.
    let requests: Vec<(&str, String, Option<&str>, Option<String>)> = vec![
        (
            "POST",
            NEGOTIATE_PATH.to_owned(),
            None,
            Some(r#"{"versions":[1]}"#.to_owned()),
        ),
        ("GET", WORKSPACES_PATH.to_owned(), None, None),
        (
            "POST",
            WORKSPACES_PATH.to_owned(),
            Some("create"),
            Some(r#"{"name":"x"}"#.to_owned()),
        ),
        ("GET", local::workspace_path(&workspace.id), None, None),
        (
            "POST",
            local::rename_workspace_path(&workspace.id),
            Some("rename"),
            Some(r#"{"name":"y"}"#.to_owned()),
        ),
        ("GET", local::sessions_path(&workspace.id), None, None),
        (
            "POST",
            local::sessions_path(&workspace.id),
            Some("session"),
            Some("{}".to_owned()),
        ),
        ("GET", local::snapshot_path(&workspace.id), None, None),
        ("POST", local::attach_session_path(&session.id), None, None),
        ("POST", local::detach_session_path(&session.id), None, None),
        (
            "POST",
            local::close_session_path(&session.id),
            Some("close"),
            None,
        ),
        ("GET", "/v1/no-such-path".to_owned(), None, None),
    ];
    let send =
        |client: &mut Client,
         (method, path, key, body): &(&str, String, Option<&str>, Option<String>)| {
            let headers: Vec<(&str, &str)> = key
                .map(|key| (local::IDEMPOTENCY_KEY_HEADER, key))
                .into_iter()
                .collect();
            client.send(method, path, &headers, body.as_deref())
        };

    let mut wrong = token.clone().into_bytes();
    wrong[0] = if wrong[0] == b'0' { b'1' } else { b'0' };
    let wrong = String::from_utf8(wrong).unwrap();
    for authorization in [
        None,
        Some(bearer(&wrong)),
        Some(bearer(&token[1..])),
        Some(bearer(&format!("{token}0"))),
        Some(format!("Basic {token}")),
        Some(token.clone()),
        Some("Bearer".to_owned()),
    ] {
        let what = format!("{authorization:?}");
        let mut refused = Client::connect(daemon.address(), authorization.as_deref());
        for request in &requests {
            let reply = send(&mut refused, request);
            assert_eq!(
                reply.error(401),
                ErrorBody::new(
                    ErrorCode::Unauthenticated,
                    "the request carries no valid local token"
                ),
                "{what} {} {}",
                request.0,
                request.1
            );
        }
        let events = local::events_path(&workspace.id);
        assert_refused(&refused.upgrade(&events), 401, ErrorCode::Unauthenticated);
        let handshake = websocket_handshake(daemon.address(), &events, authorization.as_deref());
        assert_eq!(handshake.status, 401, "{what}: {}", handshake.body);
    }
    // Nothing a refused request asked for happened.
    assert_eq!(show(&state_dir, &workspace.id), shown);
    assert_eq!(admin(&state_dir, &["workspace", "list"]), listed);

    // The same requests with the token succeed, except the path no route
    // has, which is not found once the request is authenticated.
    let (last, routes) = requests.split_last().unwrap();
    for request in routes {
        let reply = send(&mut client, request);
        assert_eq!(
            reply.status, 200,
            "{} {}: {}",
            request.0, request.1, reply.body
        );
    }
    assert_refused(&send(&mut client, last), 404, ErrorCode::NotFound);
    let workspaces: ListWorkspacesResponse = client.get(WORKSPACES_PATH).json();
    assert_eq!(workspaces.workspaces.len(), 2);
}

#[test]
fn workspaces_and_sessions_made_over_the_protocol_match_what_the_store_holds() {
    let dir = scratch("operations");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut client = daemon.client();

    let created = create_workspace(&mut client, "create-sales", "sales");
    assert_eq!(created.seq, 1);
    assert_eq!(created.workspace.name, "sales");
    assert_eq!(created.workspace.last_seq, 1);
    assert!(created.workspace.id.starts_with("ws_"));
    let id = created.workspace.id.clone();
    let other = create_workspace(&mut client, "create-other", "two  words").workspace;

    let renamed: RenameWorkspaceResponse = client
        .post(
            &local::rename_workspace_path(&id),
            Some("rename-revenue"),
            r#"{"name":"revenue"}"#,
        )
        .json();
    assert_eq!(renamed.seq, Some(2));
    assert_eq!(renamed.workspace.id, id);
    assert_eq!(renamed.workspace.name, "revenue");
    let unchanged: RenameWorkspaceResponse = client
        .post(
            &local::rename_workspace_path(&id),
            Some("rename-again"),
            r#"{"name":"revenue"}"#,
        )
        .json();
    assert_eq!(unchanged.seq, None);
    assert_eq!(unchanged.workspace.last_seq, 2);

    let first = create_session(&mut client, "session-1", &id);
    assert_eq!(first.seq, 3);
    assert_eq!(first.session.state, SessionState::Open);
    assert_eq!(first.session.workspace_id, id);
    assert_eq!(first.session.closed_at, None);
    let second = create_session(&mut client, "session-2", &id);
    assert_eq!(second.seq, 4);
    let closed: CloseSessionResponse =
        close_session(&mut client, "close-1", &first.session.id).json();
    assert_eq!(closed.seq, 5);
    assert_eq!(closed.session.id, first.session.id);
    assert_eq!(closed.session.state, SessionState::Closed);
    assert!(closed.session.closed_at.is_some());

    let workspaces: ListWorkspacesResponse = client.get(WORKSPACES_PATH).json();
    assert_eq!(
        workspaces
            .workspaces
            .iter()
            .map(|w| w.id.as_str())
            .collect::<Vec<_>>(),
        [id.as_str(), other.id.as_str()]
    );
    let shown: ShowWorkspaceResponse = client.get(&local::workspace_path(&id)).json();
    assert_eq!(shown.workspace.name, "revenue");
    assert_eq!(shown.workspace.last_seq, 5);
    assert_eq!(
        shown.sessions,
        [closed.session.clone(), second.session.clone()]
    );
    let sessions: ListSessionsResponse = client.get(&local::sessions_path(&id)).json();
    assert_eq!(sessions.sessions, shown.sessions);

    // The store agrees, as the administrative commands read it.
    assert_eq!(
        admin(&state_dir, &["workspace", "list"]),
        workspaces
            .workspaces
            .iter()
            .map(workspace_line)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        show(&state_dir, &id),
        [
            workspace_line(&shown.workspace),
            session_line(&shown.sessions[0]),
            session_line(&shown.sessions[1]),
            format!("event 1 workspace.created {id}"),
            format!("event 2 workspace.renamed {id}"),
            format!("event 3 session.created {}", first.session.id),
            format!("event 4 session.created {}", second.session.id),
            format!("event 5 session.closed {}", first.session.id),
        ]
    );
    assert_eq!(
        admin(&state_dir, &["session", "list", &id]),
        sessions
            .sessions
            .iter()
            .map(session_line)
            .collect::<Vec<_>>()
    );

    // Refused requests change nothing.
    let before = show(&state_dir, &id);
    let unknown_workspace = WorkspaceId::mint().unwrap().to_string();
    let unknown_session = SessionId::mint().unwrap().to_string();
    assert_refused(
        &client.post(WORKSPACES_PATH, Some("empty"), r#"{"name":""}"#),
        400,
        ErrorCode::InvalidRequest,
    );
    assert_refused(
        &client.post(WORKSPACES_PATH, Some("not-json"), "{name"),
        400,
        ErrorCode::InvalidRequest,
    );
    assert_refused(
        &client.post(
            &local::rename_workspace_path(&id),
            Some("empty-rename"),
            r#"{"name":""}"#,
        ),
        400,
        ErrorCode::InvalidRequest,
    );
    for path in [
        local::workspace_path(&unknown_workspace),
        local::sessions_path(&unknown_workspace),
        local::snapshot_path(&unknown_workspace),
        local::workspace_path(&first.session.id),
        local::workspace_path("not-an-id"),
    ] {
        assert_refused(&client.get(&path), 404, ErrorCode::UnknownWorkspace);
    }
    assert_refused(
        &client.post(
            &local::sessions_path(&unknown_workspace),
            Some("lost"),
            "{}",
        ),
        404,
        ErrorCode::UnknownWorkspace,
    );
    assert_refused(
        &close_session(&mut client, "close-again", &first.session.id),
        409,
        ErrorCode::SessionClosed,
    );
    assert_refused(
        &close_session(&mut client, "close-unknown", &unknown_session),
        404,
        ErrorCode::UnknownSession,
    );
    assert_refused(&client.get("/v1/nothing"), 404, ErrorCode::NotFound);
    assert_refused(
        &client.send("DELETE", WORKSPACES_PATH, &[], None),
        404,
        ErrorCode::NotFound,
    );
    assert_eq!(show(&state_dir, &id), before);
}

#[test]
fn attach_and_detach_leave_every_session_and_event_unchanged_even_when_a_connection_drops() {
    let dir = scratch("attach-detach");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut client = daemon.client();
    let id = create_workspace(&mut client, "workspace", "attached")
        .workspace
        .id;
    let open = create_session(&mut client, "open", &id).session;
    let closed = create_session(&mut client, "closed", &id).session;
    close_session(&mut client, "close", &closed.id).json::<CloseSessionResponse>();

    let sessions_before = client.get(&local::sessions_path(&id)).body;
    let snapshot_before = client.get(&local::snapshot_path(&id)).body;
    let shown_before = show(&state_dir, &id);
    let snapshot: Snapshot = serde_json::from_str(&snapshot_before).unwrap();
    assert_eq!(snapshot.seq, 4);

    for round in 0..3 {
        let mut first = daemon.client();
        for _ in 0..2 {
            let attached: AttachResponse = first
                .post(&local::attach_session_path(&open.id), None, "")
                .json();
            assert_eq!(attached.session, open, "round {round}");
            assert_eq!(attached.snapshot, snapshot, "round {round}");
        }
        let detached: DetachResponse = first
            .post(&local::detach_session_path(&open.id), None, "")
            .json();
        assert_eq!(detached.session, open);

        // A connection that ends without detaching.
        let mut dropped = daemon.client();
        let attached: AttachResponse = dropped
            .post(&local::attach_session_path(&open.id), None, "")
            .json();
        assert_eq!(attached.session, open);
        drop(dropped);
    }

    assert_refused(
        &client.post(&local::attach_session_path(&closed.id), None, ""),
        409,
        ErrorCode::SessionClosed,
    );
    let detached: DetachResponse = client
        .post(&local::detach_session_path(&closed.id), None, "")
        .json();
    assert_eq!(detached.session.state, SessionState::Closed);
    let unknown = SessionId::mint().unwrap().to_string();
    for path in [
        local::attach_session_path(&unknown),
        local::detach_session_path(&unknown),
        local::attach_session_path(&id),
    ] {
        assert_refused(
            &client.post(&path, None, ""),
            404,
            ErrorCode::UnknownSession,
        );
    }

    let mut after = daemon.client();
    assert_eq!(after.get(&local::sessions_path(&id)).body, sessions_before);
    assert_eq!(after.get(&local::snapshot_path(&id)).body, snapshot_before);
    assert_eq!(show(&state_dir, &id), shown_before);
}

#[test]
fn a_key_retried_on_the_same_connection_answers_the_first_response_and_changes_once() {
    let dir = scratch("idempotency-same-connection");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut client = daemon.client();

    let created = client.post(WORKSPACES_PATH, Some("ws-key"), r#"{"name":"once"}"#);
    let retried = client.post(WORKSPACES_PATH, Some("ws-key"), r#"{ "name" : "once" }"#);
    assert_eq!(retried, created);
    let id = created.json::<CreateWorkspaceResponse>().workspace.id;

    let renamed = client.post(
        &local::rename_workspace_path(&id),
        Some("rename-key"),
        r#"{"name":"twice"}"#,
    );
    assert_eq!(
        client.post(
            &local::rename_workspace_path(&id),
            Some("rename-key"),
            r#"{"name":"twice"}"#
        ),
        renamed
    );
    let session = client.post(&local::sessions_path(&id), Some("session-key"), "{}");
    assert_eq!(
        client.post(&local::sessions_path(&id), Some("session-key"), "{}"),
        session
    );
    let session_id = session.json::<CreateSessionResponse>().session.id;
    let closed = close_session(&mut client, "close-key", &session_id);
    assert_eq!(close_session(&mut client, "close-key", &session_id), closed);
    assert_eq!(closed.json::<CloseSessionResponse>().seq, 4);

    // One record and one event per key.
    assert_eq!(
        admin(&state_dir, &["workspace", "list"]),
        [format!("workspace {id} seq=4 name=twice")]
    );
    assert_eq!(
        show(&state_dir, &id),
        [
            format!("workspace {id} seq=4 name=twice"),
            format!("session {session_id} closed"),
            format!("event 1 workspace.created {id}"),
            format!("event 2 workspace.renamed {id}"),
            format!("event 3 session.created {session_id}"),
            format!("event 4 session.closed {session_id}"),
        ]
    );
}

#[test]
fn a_key_retried_on_a_new_connection_answers_the_first_response_and_changes_once() {
    let dir = scratch("idempotency-reconnect");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);

    let mut first = daemon.client();
    let created = first.post(WORKSPACES_PATH, Some("reconnect-ws"), r#"{"name":"kept"}"#);
    let id = created.json::<CreateWorkspaceResponse>().workspace.id;
    let session = first.post(&local::sessions_path(&id), Some("reconnect-session"), "{}");
    drop(first);

    let mut second = daemon.client();
    assert_eq!(
        second.post(WORKSPACES_PATH, Some("reconnect-ws"), r#"{"name":"kept"}"#),
        created
    );
    assert_eq!(
        second.post(&local::sessions_path(&id), Some("reconnect-session"), "{}"),
        session
    );
    let session_id = session.json::<CreateSessionResponse>().session.id;
    assert_eq!(
        admin(&state_dir, &["workspace", "list"]),
        [format!("workspace {id} seq=2 name=kept")]
    );
    assert_eq!(
        show(&state_dir, &id),
        [
            format!("workspace {id} seq=2 name=kept"),
            format!("session {session_id} open"),
            format!("event 1 workspace.created {id}"),
            format!("event 2 session.created {session_id}"),
        ]
    );
}

#[test]
fn a_key_retried_after_the_daemon_restarts_answers_the_first_response_and_changes_once() {
    let dir = scratch("idempotency-restart");
    let state_dir = dir.join("state");

    let daemon = Daemon::start(&state_dir);
    let mut client = daemon.client();
    let created = client.post(WORKSPACES_PATH, Some("restart-ws"), r#"{"name":"durable"}"#);
    let id = created.json::<CreateWorkspaceResponse>().workspace.id;
    let session = client.post(&local::sessions_path(&id), Some("restart-session"), "{}");
    let session_id = session.json::<CreateSessionResponse>().session.id;
    let closed = close_session(&mut client, "restart-close", &session_id);
    drop(client);
    let first_token = daemon.token().to_owned();
    daemon.stop();

    let restarted = Daemon::start(&state_dir);
    assert_ne!(
        restarted.token(),
        first_token,
        "every run draws a new token"
    );
    let mut client = restarted.client();
    assert_eq!(
        client.post(WORKSPACES_PATH, Some("restart-ws"), r#"{"name":"durable"}"#),
        created
    );
    assert_eq!(
        client.post(&local::sessions_path(&id), Some("restart-session"), "{}"),
        session
    );
    assert_eq!(
        close_session(&mut client, "restart-close", &session_id),
        closed
    );
    assert_eq!(
        admin(&state_dir, &["workspace", "list"]),
        [format!("workspace {id} seq=3 name=durable")]
    );
    assert_eq!(
        show(&state_dir, &id),
        [
            format!("workspace {id} seq=3 name=durable"),
            format!("session {session_id} closed"),
            format!("event 1 workspace.created {id}"),
            format!("event 2 session.created {session_id}"),
            format!("event 3 session.closed {session_id}"),
        ]
    );
}

/// A block ID no block has.
const UNKNOWN_BLOCK: &str = "blk_01jfz92a3b4c5d6e7f8g9h0j1k";

#[test]
fn a_mutating_request_without_a_valid_idempotency_key_is_refused_and_changes_nothing() {
    let dir = scratch("idempotency-missing");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut client = daemon.client();
    let id = create_workspace(&mut client, "setup", "keyed").workspace.id;
    let session_id = create_session(&mut client, "setup-session", &id).session.id;
    let before = show(&state_dir, &id);

    let too_long = "k".repeat(129);
    for key in [None, Some(""), Some("has space"), Some(too_long.as_str())] {
        for (path, body) in [
            (WORKSPACES_PATH.to_owned(), r#"{"name":"x"}"#),
            (local::rename_workspace_path(&id), r#"{"name":"y"}"#),
            (local::sessions_path(&id), "{}"),
            (local::close_session_path(&session_id), ""),
            (local::agent_blocks_path(&session_id), r#"{"message":"x"}"#),
            (
                local::agent_messages_path(UNKNOWN_BLOCK),
                r#"{"message":"x"}"#,
            ),
            (local::agent_resume_path(UNKNOWN_BLOCK), "{}"),
        ] {
            assert_refused(
                &client.post(&path, key, body),
                400,
                ErrorCode::MissingIdempotencyKey,
            );
        }
    }
    assert_eq!(show(&state_dir, &id), before);
    assert_eq!(admin(&state_dir, &["workspace", "list"]).len(), 1);
}

#[test]
fn a_key_reused_for_another_request_is_refused_and_changes_nothing() {
    let dir = scratch("idempotency-reused");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut client = daemon.client();
    let created = client.post(WORKSPACES_PATH, Some("one-key"), r#"{"name":"first"}"#);
    let id = created.json::<CreateWorkspaceResponse>().workspace.id;
    let before = show(&state_dir, &id);

    assert_refused(
        &client.post(WORKSPACES_PATH, Some("one-key"), r#"{"name":"second"}"#),
        409,
        ErrorCode::IdempotencyKeyReused,
    );
    assert_refused(
        &client.post(
            &local::rename_workspace_path(&id),
            Some("one-key"),
            r#"{"name":"first"}"#,
        ),
        409,
        ErrorCode::IdempotencyKeyReused,
    );
    assert_refused(
        &client.post(&local::sessions_path(&id), Some("one-key"), "{}"),
        409,
        ErrorCode::IdempotencyKeyReused,
    );
    assert_eq!(show(&state_dir, &id), before);
    assert_eq!(admin(&state_dir, &["workspace", "list"]).len(), 1);
    // The first request still answers with its first response.
    assert_eq!(
        client.post(WORKSPACES_PATH, Some("one-key"), r#"{"name":"first"}"#),
        created
    );
}

#[test]
fn a_snapshot_answers_the_state_with_the_sequence_number_it_reflects() {
    let dir = scratch("snapshot");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut client = daemon.client();
    let id = create_workspace(&mut client, "workspace", "snapped")
        .workspace
        .id;
    let session = create_session(&mut client, "session", &id).session;

    // A block written to the store beside the daemon, as an administrative
    // command would, shows in the snapshot.
    let store = Store::open(&state_dir).unwrap();
    let statement = "SELECT region, sum(amount) FROM orders GROUP BY region";
    let block = store
        .create_block(
            &WorkspaceId::parse(&id).unwrap(),
            &SessionId::parse(&session.id).unwrap(),
            BlockConfig::Sql(SqlBlock {
                statement: statement.to_owned(),
                source_id: None,
                route: None,
                limits: BlockLimits {
                    max_rows: Some(1000),
                    ..BlockLimits::default()
                },
            }),
        )
        .unwrap()
        .record;
    drop(store);
    let closed: CloseSessionResponse = close_session(&mut client, "close", &session.id).json();

    let snapshot: Snapshot = client.get(&local::snapshot_path(&id)).json();
    assert_eq!(snapshot.seq, 4);
    assert_eq!(snapshot.workspace.last_seq, snapshot.seq);
    assert_eq!(snapshot.sessions, [closed.session]);
    assert_eq!(snapshot.blocks.len(), 1);
    let snapped = &snapshot.blocks[0];
    assert_eq!(snapped.id, block.id.to_string());
    assert_eq!(snapped.session_id, session.id);
    assert_eq!(snapped.block_type, "sql");
    assert_eq!(snapped.lifecycle, "draft");
    assert_eq!(snapped.version, 1);
    assert_eq!(
        snapped.config,
        json!({
            "statement": statement,
            "source_id": null,
            "route": null,
            "max_rows": 1000,
            "max_batch_rows": null,
            "statement_timeout_ms": null,
        })
    );
    assert_eq!(
        show(&state_dir, &id)[0],
        format!("workspace {id} seq={} name=snapped", snapshot.seq)
    );
}

#[test]
fn run_refuses_a_non_loopback_listen_address_before_it_touches_the_state_directory() {
    let dir = scratch("non-loopback");
    let state_dir = dir.join("state");
    for address in ["0.0.0.0:0", "[::]:0"] {
        let output: Output = noetaxisd(&state_dir, &["run", "--listen", address])
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let stderr = text(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(output.stdout.is_empty(), "{}", text(&output.stdout));
        assert_eq!(stderr.lines().count(), 1, "{stderr}");
        assert!(stderr.starts_with("error: "), "{stderr}");
        assert!(stderr.contains("loopback"), "{stderr}");
        assert!(stderr.contains(address), "{stderr}");
        assert!(!state_dir.exists());
    }
}

#[test]
fn the_local_token_appears_in_no_output_and_no_response_body() {
    let dir = scratch("token-secrecy");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let token = daemon.token().to_owned();
    let mut bodies = Vec::new();

    let mut client = daemon.client();
    let created = client.post(WORKSPACES_PATH, Some("secret-ws"), r#"{"name":"secret"}"#);
    let id = created.json::<CreateWorkspaceResponse>().workspace.id;
    bodies.push(created.body);
    for reply in [
        client.get(WORKSPACES_PATH),
        client.get(&local::snapshot_path(&id)),
        client.post(NEGOTIATE_PATH, None, r#"{"versions":[9]}"#),
        client.post(WORKSPACES_PATH, None, r#"{"name":"x"}"#),
        client.post(WORKSPACES_PATH, Some("secret-ws"), r#"{"name":"other"}"#),
        client.get("/v1/unknown"),
    ] {
        bodies.push(reply.body);
    }
    // A token presented with a wrong scheme or a wrong value is not echoed.
    let mut refused = Client::connect(daemon.address(), Some(&format!("Basic {token}")));
    bodies.push(refused.get(WORKSPACES_PATH).body);
    let mut refused = Client::connect(daemon.address(), Some(&bearer(&format!("{token}x"))));
    bodies.push(refused.get(WORKSPACES_PATH).body);
    let handshake = websocket_handshake(
        daemon.address(),
        &local::events_path(&id),
        Some(&bearer(&format!("x{token}"))),
    );
    bodies.push(handshake.body);

    let stopped = daemon.stop();
    assert!(
        stopped.stdout.starts_with("noetaxisd ready listen="),
        "{}",
        stopped.stdout
    );
    assert!(!stopped.stdout.contains(&token));
    assert!(!stopped.stderr.contains(&token));
    for body in &bodies {
        assert!(!body.contains(&token), "{body}");
    }
}
