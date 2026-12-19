//! Graceful shutdown of a real `noetaxisd run` on SIGTERM and on SIGINT,
//! with a WebSocket client attached and a slow query running: the process
//! exits with status 0, the client receives the query's `query.interrupted`
//! event and then a close frame with the code 1001 and the reason
//! `going_away`, a request sent after the signal is refused or finds no
//! listener and creates nothing, the listen-address and local-token files
//! are removed, and the query stays interrupted with one event, as the
//! administrative commands and a restarted daemon show; a second signal
//! during the shutdown keeps the exit status 0.
//! The service's shutdown is also checked in process: new work is refused
//! with `shutting_down`, a subscription yields every queued event before
//! it ends going away, and a live terminal is recorded `interrupted` with
//! the reason `daemon_shutdown`, the `SIGKILL` the service reaped, its final
//! screen persisted and one event, while its output stream ends going away.
//!
//! Each test runs its own daemons on its own state directory under
//! `CARGO_TARGET_TMPDIR`, so test binaries and copies of them run side by
//! side.
//! A slow statement is slow by construction (a count over a recursive
//! sequence of a billion rows in SQLite), and every wait is for a message, a
//! state the daemon reports or an exit, never for a fixed time.

mod daemon_support;

#[path = "daemon_support/queries.rs"]
mod query_support;

#[path = "daemon_support/signals.rs"]
mod signal_support;

mod scratch_support;

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use noetaxis_daemon::artifact::{ArtifactDir, Caps, DEFAULT_WORKSPACE_QUOTA_BYTES};
use noetaxis_daemon::execution::{ExecutionHost, Limits};
use noetaxis_daemon::id::BlockId;
use noetaxis_daemon::logging::Redactor;
use noetaxis_daemon::secret::{self, BackendKind, Resolver};
use noetaxis_daemon::service::{
    FollowAnswer, Next, OutputEnd, OutputNext, Phase, QueryHost, Service, ShutDown, SourceHost,
    StreamEnd, SubscribeAnswer,
};
use noetaxis_daemon::store::{Store, TerminalExitReason, TerminalExitStatus, TerminalState};
use noetaxis_protocol::local::{
    self, ADDRESS_FILE, AUTHORIZATION_HEADER, IDEMPOTENCY_KEY_HEADER, TOKEN_FILE, bearer,
};
use noetaxis_protocol::{
    CancelQueryResponse, CreateSessionRequest, CreateTerminalRequest, CreateWorkspaceRequest,
    DeleteArtifactResponse, ErrorCode, Event, EventType, ExecutionState, IdempotencyKey, Principal,
    ServerMessage,
};
use serde_json::json;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{self, Message, WebSocket};

use daemon_support::{Client, DEADLINE, Daemon, websocket_handshake};
use query_support::{Desk, key, replay};
use scratch_support::Scratch;

/// Counts a billion rows inside SQLite and returns nothing until it is done:
/// minutes of engine work, finite.
const SQLITE_LONG: &str = "WITH RECURSIVE n(x) AS \
     (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 1000000000) SELECT count(*) AS n FROM n";

/// The SQLite query over the sample database.
const CUSTOMERS: &str =
    "SELECT \"Customer ID\" AS id, email FROM Customers ORDER BY \"Customer ID\"";

/// A fresh directory for one test; its state directory is `state` inside
/// it, which does not exist yet.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-shutdown", test);
    fs::create_dir(&dir).unwrap();
    dir
}

/// The absolute, canonical path of the SQLite fixture of the core.
fn sample_db() -> PathBuf {
    fs::canonicalize(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../noetaxis-core/tests/fixtures/sample.db"),
    )
    .unwrap()
}

fn sqlite_source(desk: &mut Desk) -> String {
    desk.register(
        &json!({ "name": "shop", "kind": "sqlite", "location": sample_db().to_str().unwrap() }),
    )
}

/// One event stream of a workspace that also reads how it is closed.
struct Stream {
    socket: WebSocket<TcpStream>,
}

impl Stream {
    /// Subscribes to the events of `workspace_id` of `daemon` after `after`.
    fn subscribe(daemon: &Daemon, workspace_id: &str, after: u64) -> Self {
        let stream = TcpStream::connect(daemon.address()).unwrap();
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        stream.set_write_timeout(Some(DEADLINE)).unwrap();
        let mut request = format!(
            "ws://{}{}",
            daemon.address(),
            local::events_path(workspace_id)
        )
        .into_client_request()
        .unwrap();
        request.headers_mut().insert(
            AUTHORIZATION_HEADER,
            HeaderValue::from_str(&bearer(daemon.token())).unwrap(),
        );
        let (socket, response) = tungstenite::client(request, stream).unwrap();
        assert_eq!(response.status().as_u16(), 101);
        let mut stream = Self { socket };
        stream
            .socket
            .send(Message::text(
                json!({ "type": "subscribe", "versions": [1], "after": after }).to_string(),
            ))
            .unwrap();
        match stream.message() {
            Message::Text(text) => match serde_json::from_str(text.as_str()).unwrap() {
                ServerMessage::Subscribed(subscribed) => assert_eq!(subscribed.after, after),
                other => panic!("expected subscribed, got {other:?}"),
            },
            other => panic!("expected subscribed, got {other:?}"),
        }
        stream
    }

    /// The next message that is not a ping or a pong.
    fn message(&mut self) -> Message {
        loop {
            match self.socket.read() {
                Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => {}
                Ok(message) => return message,
                Err(error) => panic!("no message within {DEADLINE:?}: {error}"),
            }
        }
    }

    /// The next event of the stream.
    fn event(&mut self) -> Event {
        match self.message() {
            Message::Text(text) => match serde_json::from_str(text.as_str()).unwrap() {
                ServerMessage::Event(frame) => frame.event,
                other => panic!("expected an event, got {other:?}"),
            },
            other => panic!("expected an event, got {other:?}"),
        }
    }

    /// The code and reason of the close frame the daemon sends next, after
    /// which the close is answered and the connection ends.
    fn close(mut self) -> (u16, String) {
        let Message::Close(Some(frame)) = self.message() else {
            panic!("expected a close frame with a reason");
        };
        // Reading on writes the answer to the close and then finds the end.
        loop {
            match self.socket.read() {
                Ok(_) => {}
                Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                    break;
                }
                Err(error) => panic!("the stream did not end with its close: {error}"),
            }
        }
        (u16::from(frame.code), frame.reason.as_str().to_owned())
    }
}

/// Sends the creation of a workspace named `late` on a new connection to
/// `address`, after the signal: it finds no listener, its connection is
/// closed without an answer, or it is refused with 503 and `shutting_down`.
fn late_request(address: SocketAddr, token: &str) {
    let Ok(mut stream) = TcpStream::connect(address) else {
        return;
    };
    stream.set_read_timeout(Some(DEADLINE)).unwrap();
    let body = json!({ "name": "late" }).to_string();
    let request = format!(
        "POST {} HTTP/1.1\r\nhost: localhost\r\n{AUTHORIZATION_HEADER}: {}\r\n\
         {IDEMPOTENCY_KEY_HEADER}: late\r\ncontent-type: application/json\r\n\
         content-length: {}\r\nconnection: close\r\n\r\n{body}",
        local::WORKSPACES_PATH,
        bearer(token),
        body.len()
    );
    if stream.write_all(request.as_bytes()).is_err() {
        return;
    }
    let mut response = Vec::new();
    // A reset connection answered nothing, or what it read so far.
    let _ = stream.read_to_end(&mut response);
    let response = String::from_utf8_lossy(&response);
    if response.is_empty() {
        return;
    }
    assert!(response.starts_with("HTTP/1.1 503"), "{response}");
    assert!(
        response.contains("\"code\":\"shutting_down\""),
        "{response}"
    );
}

/// The lines `noetaxisd <args>` prints on `state_dir`, which must succeed.
fn admin(state_dir: &Path, args: &[&str]) -> Vec<String> {
    let output = Command::new(env!("CARGO_BIN_EXE_noetaxisd"))
        .arg("--state-dir")
        .arg(state_dir)
        .args(args)
        .env_remove("NOETAXIS_STATE_DIR")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// The types of the events of the query `query_id` among `events`.
fn types_of(events: &[Event], query_id: &str) -> Vec<EventType> {
    events
        .iter()
        .filter(|event| event.subject_id == query_id)
        .map(|event| event.event_type.clone())
        .collect()
}

/// Checks that `daemon`, restarted on a state directory, refuses `token`,
/// the local token of the run before it, on a request, an upgrade and a
/// WebSocket handshake of the events of `workspace_id`.
fn refuses_the_earlier_token(daemon: &Daemon, token: &str, workspace_id: &str) {
    assert_ne!(daemon.token(), token);
    let authorization = bearer(token);
    let events = local::events_path(workspace_id);
    let mut client = Client::connect(daemon.address(), Some(&authorization));
    let refusal = client.get(local::WORKSPACES_PATH).error(401);
    assert_eq!(refusal.code, ErrorCode::Unauthenticated);
    assert_eq!(
        client.upgrade(&events).error(401).code,
        ErrorCode::Unauthenticated
    );
    let handshake = websocket_handshake(daemon.address(), &events, Some(&authorization));
    assert_eq!(handshake.status, 401);
}

/// Sends `signal` to a daemon with a stream attached and a slow query
/// running, and checks the graceful shutdown and what a restart finds.
fn shuts_down_gracefully_on(signal: &str, test: &str) {
    let dir = scratch(test);
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let readiness = daemon.readiness().to_owned();
    let token = daemon.token().to_owned();
    let mut desk = Desk::open(&daemon, test);
    let shop = sqlite_source(&mut desk);
    let done = desk.run(&shop, CUSTOMERS, &json!({}));
    let artifact_id = done.artifact_id.clone().unwrap();
    let metadata = desk.artifact(&artifact_id);
    let (_, rows_before) = desk.read_all(&artifact_id, 2);

    let after = desk.last_seq();
    let mut stream = Stream::subscribe(&daemon, &desk.workspace_id, after);
    let block = desk.sql_block(&shop, SQLITE_LONG, &json!({}));
    let long = desk.execute(&block.id);
    desk.wait_for(&long.id, ExecutionState::Running);
    let seen: Vec<EventType> = (0..3).map(|_| stream.event().event_type).collect();
    assert_eq!(
        seen,
        [
            EventType::BlockCreated,
            EventType::QueryQueued,
            EventType::QueryRunning
        ]
    );
    let seq = desk.last_seq();

    signal_support::send(&daemon, signal);
    let interrupted = stream.event();
    assert_eq!(interrupted.event_type, EventType::QueryInterrupted);
    assert_eq!(interrupted.subject_id, long.id);
    assert_eq!(interrupted.seq, seq + 1);
    assert_eq!(interrupted.payload["from"], json!("running"));
    assert_eq!(stream.close(), (1001, "going_away".to_owned()));
    late_request(daemon.address(), &token);

    let exited = signal_support::exit(daemon);
    assert_eq!(exited.status.code(), Some(0), "{}", exited.stderr);
    assert_eq!(exited.stdout, format!("{readiness}\n"));
    assert_eq!(exited.stderr, "");
    assert!(!state_dir.join(ADDRESS_FILE).exists());
    assert!(!state_dir.join(TOKEN_FILE).exists());

    // The administrative commands show the query interrupted once, and the
    // late request created nothing.
    let workspaces = admin(&state_dir, &["workspace", "list"]);
    assert_eq!(workspaces.len(), 1, "{workspaces:?}");
    let shown = admin(&state_dir, &["workspace", "show", &desk.workspace_id]);
    let lines: Vec<&String> = shown
        .iter()
        .filter(|line| line.ends_with(&format!(" {}", long.id)))
        .collect();
    assert_eq!(
        lines,
        [
            &format!("event {} query.queued {}", seq - 1, long.id),
            &format!("event {seq} query.running {}", long.id),
            &format!("event {} query.interrupted {}", seq + 1, long.id),
        ]
    );

    // So does a restarted daemon, which records nothing more at its start.
    let daemon = Daemon::start(&state_dir);
    let readiness = daemon.readiness().to_owned();
    refuses_the_earlier_token(&daemon, &token, &desk.workspace_id);
    let mut desk = Desk {
        client: daemon.client(),
        workspace_id: desk.workspace_id.clone(),
        session_id: desk.session_id.clone(),
    };
    assert_eq!(desk.last_seq(), seq + 1);
    let query = desk.show(&long.id);
    assert_eq!(query.state, ExecutionState::Interrupted, "{query:?}");
    assert_eq!((&query.artifact_id, &query.error), (&None, &None));
    assert_eq!(
        types_of(&replay(&daemon, &desk.workspace_id, 0), &long.id),
        [
            EventType::QueryQueued,
            EventType::QueryRunning,
            EventType::QueryInterrupted
        ]
    );
    let cancel: CancelQueryResponse = desk.cancel_with(&long.id, &key("cancel")).json();
    assert_eq!((cancel.query, cancel.seq), (query, None));

    // The artifact completed before the signal reads as before, and is
    // deleted as before.
    assert_eq!(desk.artifact(&artifact_id), metadata);
    let (_, rows_after) = desk.read_all(&artifact_id, 2);
    query_support::assert_same_rows(&rows_after, &rows_before);
    let deleted: DeleteArtifactResponse = desk.delete_with(&artifact_id, &key("delete")).json();
    assert_eq!(deleted.artifact_id, artifact_id);
    let refusal = desk
        .client
        .get(&local::artifact_path(&artifact_id))
        .error(404);
    assert_eq!(refusal.code, ErrorCode::UnknownArtifact);
    let stopped = daemon.stop();
    assert_eq!(stopped.stdout, format!("{readiness}\n"));
    assert_eq!(stopped.stderr, "");
}

#[test]
fn sigterm_interrupts_the_running_query_closes_the_stream_going_away_and_exits_0() {
    shuts_down_gracefully_on("TERM", "sigterm");
}

#[test]
fn sigint_interrupts_the_running_query_closes_the_stream_going_away_and_exits_0() {
    shuts_down_gracefully_on("INT", "sigint");
}

#[test]
fn a_second_signal_during_the_shutdown_keeps_the_exit_status_0() {
    let dir = scratch("second-signal");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "second-signal");
    let shop = sqlite_source(&mut desk);
    let after = desk.last_seq();
    let mut stream = Stream::subscribe(&daemon, &desk.workspace_id, after);
    let block = desk.sql_block(&shop, SQLITE_LONG, &json!({}));
    let long = desk.execute(&block.id);
    desk.wait_for(&long.id, ExecutionState::Running);

    signal_support::send(&daemon, "TERM");
    // The shutdown is under way once the query is interrupted, and it waits
    // for this stream to answer its close, so the daemon is still there for
    // the second signal.
    loop {
        if stream.event().event_type == EventType::QueryInterrupted {
            break;
        }
    }
    signal_support::send(&daemon, "INT");
    assert_eq!(stream.close(), (1001, "going_away".to_owned()));
    let exited = signal_support::exit(daemon);
    assert_eq!(exited.status.code(), Some(0), "{}", exited.stderr);
}

/// A service in process over a new store in `state_dir`, with the file
/// secret backend; it must run on a multi-thread runtime.
fn in_process(state_dir: &Path) -> (Arc<Store>, Arc<Service>) {
    let store = Arc::new(Store::open(state_dir).unwrap());
    let redactor = Redactor::new();
    let secrets = Resolver::new(
        secret::open(BackendKind::File, state_dir).unwrap(),
        redactor.clone(),
    );
    let service = Arc::new(Service::new(
        Arc::clone(&store),
        SourceHost::new(secrets, redactor, state_dir),
        QueryHost::new(
            ExecutionHost::new(Limits::default(), tokio::runtime::Handle::current()),
            ArtifactDir::open(state_dir).unwrap(),
            Caps::default(),
            DEFAULT_WORKSPACE_QUOTA_BYTES,
        ),
    ));
    (store, service)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shut_down_service_refuses_new_work_and_ends_its_streams_after_their_events() {
    let dir = scratch("service");
    let state_dir = dir.join("state");
    let (_store, service) = in_process(&state_dir);
    let workspace = service
        .create_workspace(
            &IdempotencyKey::new("workspace").unwrap(),
            CreateWorkspaceRequest {
                name: "stopping".to_owned(),
            },
        )
        .await
        .unwrap()
        .workspace;
    let SubscribeAnswer::Following(mut subscription) =
        service.subscribe(&workspace.id, 0).await.unwrap()
    else {
        panic!("the cursor 0 can be followed");
    };
    assert_eq!(service.phase(), Phase::Serving);
    let work = service.admit().unwrap();
    let streaming = service.open_stream();

    let stopping = Arc::clone(&service);
    let shutting = tokio::spawn(async move { stopping.shut_down().await });
    tokio::time::timeout(DEADLINE, service.stopping())
        .await
        .unwrap();
    // The admitted work holds the shutdown back, and new work is refused.
    assert_eq!(service.phase(), Phase::ShuttingDown);
    assert_eq!(service.admit().unwrap_err().code, ErrorCode::ShuttingDown);
    let session = service
        .create_session(
            &workspace.id,
            &IdempotencyKey::new("session").unwrap(),
            CreateSessionRequest {},
        )
        .await
        .unwrap();
    drop(work);

    // Every event committed before the streams go away comes first, then
    // the end.
    for seq in [1, session.seq] {
        let next = tokio::time::timeout(DEADLINE, subscription.next())
            .await
            .unwrap();
        let Next::Event(event) = next else {
            panic!("expected event {seq}, got {next:?}");
        };
        assert_eq!(event.seq, seq);
    }
    let next = tokio::time::timeout(DEADLINE, subscription.next())
        .await
        .unwrap();
    assert_eq!(next, Next::End(StreamEnd::GoingAway));
    assert_eq!(service.phase(), Phase::GoingAway);
    drop(streaming);
    let report = tokio::time::timeout(DEADLINE, shutting)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        report,
        ShutDown {
            cancelled: 0,
            terminals: 0,
            agent_turns: 0,
            work_ended: true,
            streams_closed: true,
        }
    );
    // A second shutdown finds nothing left to wait for.
    assert_eq!(service.shut_down().await, report);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shut_down_service_interrupts_its_live_terminal_and_ends_its_output_going_away() {
    let dir = scratch("service-terminal");
    let state_dir = dir.join("state");
    let (store, service) = in_process(&state_dir);
    let workspace = service
        .create_workspace(
            &IdempotencyKey::new("workspace").unwrap(),
            CreateWorkspaceRequest {
                name: "terminal".to_owned(),
            },
        )
        .await
        .unwrap()
        .workspace;
    let session = service
        .create_session(
            &workspace.id,
            &IdempotencyKey::new("session").unwrap(),
            CreateSessionRequest {},
        )
        .await
        .unwrap()
        .session;
    let terminal = service
        .create_terminal(
            &session.id,
            &IdempotencyKey::new("terminal").unwrap(),
            CreateTerminalRequest {
                command: "/bin/sh".to_owned(),
                args: vec!["-c".to_owned(), "printf 'up\\n'; read go".to_owned()],
                working_directory: Some(dir.display().to_string()),
                env: Vec::new(),
                size: None,
                scrollback_max_bytes: None,
            },
            Principal::LocalOwner,
        )
        .await
        .unwrap()
        .terminal;
    let FollowAnswer::Following(mut output) =
        service.follow_terminal(&terminal.id, 0).await.unwrap()
    else {
        panic!("a live terminal is followed from 0");
    };
    let mut seen = Vec::new();
    while !seen.ends_with(b"up\r\n") {
        match tokio::time::timeout(DEADLINE, output.next()).await.unwrap() {
            OutputNext::Output(chunk) => seen.extend_from_slice(&chunk.bytes),
            OutputNext::End(end) => panic!("the output ended before `up`: {end:?}"),
        }
    }

    let report = tokio::time::timeout(DEADLINE, service.shut_down())
        .await
        .unwrap();
    assert_eq!(
        report,
        ShutDown {
            cancelled: 0,
            terminals: 1,
            agent_turns: 0,
            work_ended: true,
            streams_closed: true,
        }
    );
    // The stream that followed the terminal ends going away, not with the
    // terminal's end.
    loop {
        match tokio::time::timeout(DEADLINE, output.next()).await.unwrap() {
            OutputNext::Output(_) => {}
            OutputNext::End(end) => {
                assert_eq!(end, OutputEnd::GoingAway);
                break;
            }
        }
    }
    let id = BlockId::parse(&terminal.id).unwrap();
    let interrupted = store.terminal(&id).unwrap();
    assert_eq!(interrupted.state, TerminalState::Interrupted);
    assert_eq!(
        interrupted.exit_reason,
        Some(TerminalExitReason::DaemonShutdown)
    );
    assert_eq!(interrupted.exit_status, Some(TerminalExitStatus::Signal(9)));
    assert_eq!(
        interrupted.final_output_offset,
        Some(u64::try_from(seen.len()).unwrap())
    );
    let interruptions = store
        .events(&interrupted.workspace_id)
        .unwrap()
        .into_iter()
        .filter(|event| event.kind.as_str() == "terminal.interrupted")
        .count();
    assert_eq!(interruptions, 1);
    // The final screen was persisted with the terminal's end.
    let shown = service.show_terminal(&terminal.id).await.unwrap().terminal;
    assert_eq!(shown.persisted_offset, interrupted.final_output_offset);
}
