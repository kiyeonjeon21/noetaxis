//! The event stream of session protocol version 1 against a real `noetaxisd
//! run` over real sockets: the authenticated upgrade, refused subscriptions,
//! replay from a cursor, snapshot then follow under concurrent writers,
//! retention and the resnapshot answer, the slow-consumer disconnect, and
//! events that reach a stream only once committed, whichever process
//! committed them.
//! One test drives the service in process, to fail a write at its commit.
//!
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, listening on a port the operating system chose, so
//! test binaries and copies of them run side by side.
//! No fixed sleep gates an assertion: every wait is for a line, a message, a
//! response or an exit, with a generous deadline (see `daemon_support`).

mod daemon_support;
mod scratch_support;

use std::collections::BTreeMap;
use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;

use noetaxis_daemon::artifact::{ArtifactDir, Caps, DEFAULT_WORKSPACE_QUOTA_BYTES};
use noetaxis_daemon::execution::{ExecutionHost, Limits};
use noetaxis_daemon::id::WorkspaceId;
use noetaxis_daemon::logging::Redactor;
use noetaxis_daemon::secret::{self, BackendKind, Resolver};
use noetaxis_daemon::service::{
    Next, QueryHost, Service, SourceHost, SubscribeAnswer, protocol_event,
};
use noetaxis_daemon::store::Store;
use noetaxis_protocol::local::{self, AUTHORIZATION_HEADER, WORKSPACES_PATH, bearer};
use noetaxis_protocol::{
    CloseSessionResponse, CreateSessionRequest, CreateSessionResponse, CreateWorkspaceRequest,
    CreateWorkspaceResponse, DisconnectReason, ErrorBody, ErrorCode, Event, EventType,
    IdempotencyKey, ListWorkspacesResponse, RenameWorkspaceResponse, ResnapshotRequired,
    ServerMessage, SessionState, Snapshot, Subscribed,
};
use serde_json::json;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{self, Message, WebSocket};

use daemon_support::{Client, DEADLINE, Daemon, websocket_handshake};
use scratch_support::Scratch;

/// A fresh directory for one test; its state directory is `state` inside
/// it, which does not exist yet.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-events", test);
    fs::create_dir(&dir).unwrap();
    dir
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// The stdout lines of the administrative command `args` on `state_dir`,
/// which must succeed without writing to stderr.
fn admin(state_dir: &Path, args: &[&str]) -> Vec<String> {
    let output = Command::new(env!("CARGO_BIN_EXE_noetaxisd"))
        .arg("--state-dir")
        .arg(state_dir)
        .args(args)
        .env_remove("NOETAXIS_STATE_DIR")
        .output()
        .unwrap();
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{args:?}: {stderr}");
    assert!(stderr.is_empty(), "{args:?}: {stderr}");
    text(&output.stdout).lines().map(str::to_owned).collect()
}

/// `noetaxisd workspace show <id>`: the workspace, its sessions and its
/// events, as the store holds them.
fn show(state_dir: &Path, id: &str) -> Vec<String> {
    admin(state_dir, &["workspace", "show", id])
}

/// The line `noetaxisd workspace show` prints for `event`.
fn event_line(event: &Event) -> String {
    format!(
        "event {} {} {}",
        event.seq, event.event_type, event.subject_id
    )
}

fn create_workspace(client: &mut Client, key: &str, name: &str) -> String {
    let created: CreateWorkspaceResponse = client
        .post(
            WORKSPACES_PATH,
            Some(key),
            &json!({ "name": name }).to_string(),
        )
        .json();
    assert_eq!(created.seq, 1);
    created.workspace.id
}

fn create_session(client: &mut Client, key: &str, workspace_id: &str) -> CreateSessionResponse {
    client
        .post(&local::sessions_path(workspace_id), Some(key), "{}")
        .json()
}

fn close_session(client: &mut Client, key: &str, session_id: &str) -> CloseSessionResponse {
    client
        .post(&local::close_session_path(session_id), Some(key), "")
        .json()
}

/// Renames the workspace and answers the sequence number of the rename.
fn rename(client: &mut Client, key: &str, workspace_id: &str, name: &str) -> u64 {
    let renamed: RenameWorkspaceResponse = client
        .post(
            &local::rename_workspace_path(workspace_id),
            Some(key),
            &json!({ "name": name }).to_string(),
        )
        .json();
    renamed.seq.unwrap()
}

/// What a follower read next.
#[derive(Debug)]
enum Received {
    Message(ServerMessage),
    Closed { code: u16, reason: String },
}

/// One event stream, a blocking WebSocket client whose reads wait at most
/// [`DEADLINE`].
struct Follower {
    socket: WebSocket<TcpStream>,
}

impl Follower {
    /// Opens the event stream of `workspace_id` with the daemon's token.
    fn open(daemon: &Daemon, workspace_id: &str) -> Self {
        let stream = TcpStream::connect(daemon.address()).unwrap();
        Self::handshake(daemon, workspace_id, stream)
    }

    /// [`Follower::open`] on a socket whose receive buffer is `size` bytes,
    /// so a follower that stops reading backs up the daemon soon.
    fn open_with_receive_buffer(daemon: &Daemon, workspace_id: &str, size: u32) -> Self {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let address: SocketAddr = daemon.address();
        let stream = runtime.block_on(async {
            let socket = if address.is_ipv4() {
                tokio::net::TcpSocket::new_v4()
            } else {
                tokio::net::TcpSocket::new_v6()
            }
            .unwrap();
            socket.set_recv_buffer_size(size).unwrap();
            let stream = socket.connect(address).await.unwrap();
            stream.into_std().unwrap()
        });
        stream.set_nonblocking(false).unwrap();
        Self::handshake(daemon, workspace_id, stream)
    }

    fn handshake(daemon: &Daemon, workspace_id: &str, stream: TcpStream) -> Self {
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        stream.set_write_timeout(Some(DEADLINE)).unwrap();
        stream.set_nodelay(true).unwrap();
        let address = daemon.address();
        let mut request = format!("ws://{address}{}", local::events_path(workspace_id))
            .into_client_request()
            .unwrap();
        request.headers_mut().insert(
            AUTHORIZATION_HEADER,
            HeaderValue::from_str(&bearer(daemon.token())).unwrap(),
        );
        let (socket, response) = tungstenite::client(request, stream)
            .unwrap_or_else(|error| panic!("the event stream upgrade failed: {error}"));
        assert_eq!(response.status().as_u16(), 101);
        Self { socket }
    }

    fn send(&mut self, message: &serde_json::Value) {
        self.socket
            .send(Message::text(message.to_string()))
            .unwrap();
    }

    /// Sends the subscription for version 1 after the cursor `after`.
    fn subscribe(&mut self, after: u64) {
        self.send(&json!({ "type": "subscribe", "versions": [1], "after": after }));
    }

    fn receive(&mut self) -> Received {
        loop {
            match self.socket.read() {
                Ok(Message::Text(text)) => {
                    let message = serde_json::from_str(text.as_str())
                        .unwrap_or_else(|error| panic!("{error}: {}", text.as_str()));
                    return Received::Message(message);
                }
                Ok(Message::Close(frame)) => {
                    let frame = frame.unwrap_or_else(|| panic!("a close without a code"));
                    return Received::Closed {
                        code: u16::from(frame.code),
                        reason: frame.reason.as_str().to_owned(),
                    };
                }
                Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => {}
                Ok(Message::Binary(_)) => panic!("the event stream sent a binary message"),
                Err(error) => panic!("no message within {DEADLINE:?}: {error}"),
            }
        }
    }

    fn message(&mut self) -> ServerMessage {
        match self.receive() {
            Received::Message(message) => message,
            closed @ Received::Closed { .. } => panic!("expected a message, got {closed:?}"),
        }
    }

    fn subscribed(&mut self) -> Subscribed {
        match self.message() {
            ServerMessage::Subscribed(subscribed) => subscribed,
            other => panic!("expected subscribed, got {other:?}"),
        }
    }

    fn event(&mut self) -> Event {
        match self.message() {
            ServerMessage::Event(frame) => frame.event,
            other => panic!("expected an event, got {other:?}"),
        }
    }

    /// The close that ends the stream, which must carry `reason`.
    fn closed_with(&mut self, reason: DisconnectReason) {
        match self.receive() {
            Received::Closed { code, reason: text } => {
                assert_eq!(code, reason.close_code());
                assert_eq!(text, reason.as_str());
            }
            message @ Received::Message(_) => panic!("expected a close, got {message:?}"),
        }
    }
}

/// A follower of `workspace_id` subscribed after `after`, with the
/// subscription's acknowledgement.
fn follow(daemon: &Daemon, workspace_id: &str, after: u64) -> (Follower, Subscribed) {
    let mut follower = Follower::open(daemon, workspace_id);
    follower.subscribe(after);
    let subscribed = follower.subscribed();
    assert_eq!(subscribed.version, 1);
    assert_eq!(subscribed.after, after);
    (follower, subscribed)
}

/// The workspace state a client keeps: its name and its sessions' states.
#[derive(Debug, PartialEq, Eq)]
struct State {
    name: String,
    sessions: BTreeMap<String, SessionState>,
}

impl State {
    fn of(snapshot: &Snapshot) -> Self {
        Self {
            name: snapshot.workspace.name.clone(),
            sessions: snapshot
                .sessions
                .iter()
                .map(|session| (session.id.clone(), session.state))
                .collect(),
        }
    }

    fn apply(&mut self, event: &Event) {
        match event.event_type {
            EventType::WorkspaceRenamed => {
                assert_eq!(event.payload["from"], json!(self.name), "{event:?}");
                self.name = event.payload["to"].as_str().unwrap().to_owned();
            }
            EventType::SessionCreated => {
                let fresh = self
                    .sessions
                    .insert(event.subject_id.clone(), SessionState::Open);
                assert_eq!(fresh, None, "{event:?}");
            }
            EventType::SessionClosed => {
                let state = self.sessions.get_mut(&event.subject_id).unwrap();
                assert_eq!(*state, SessionState::Open, "{event:?}");
                *state = SessionState::Closed;
            }
            _ => panic!("no writer records {event:?}"),
        }
    }
}

#[test]
fn event_stream_upgrades_without_a_valid_local_token_are_refused_before_upgrading() {
    let dir = scratch("authentication");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    assert!(
        daemon
            .readiness()
            .contains(&format!("listen={}", daemon.address())),
        "{}",
        daemon.readiness()
    );
    let mut client = daemon.client();
    let id = create_workspace(&mut client, "workspace", "guarded");
    let path = local::events_path(&id);
    let before = show(&state_dir, &id);

    let token = daemon.token().to_owned();
    let mut wrong = token.clone().into_bytes();
    wrong[10] = if wrong[10] == b'0' { b'1' } else { b'0' };
    let wrong = bearer(&String::from_utf8(wrong).unwrap());
    for authorization in [None, Some(wrong.as_str()), Some(token.as_str())] {
        let what = format!("{authorization:?}");
        let mut refused = Client::connect(daemon.address(), authorization);
        let error = refused.upgrade(&path).error(401);
        assert_eq!(
            error,
            ErrorBody::new(
                ErrorCode::Unauthenticated,
                "the request carries no valid local token"
            ),
            "{what}"
        );
        let handshake = websocket_handshake(daemon.address(), &path, authorization);
        assert_eq!(handshake.status, 401, "{what}: {}", handshake.body);
    }

    // With the token, the upgrade is accepted, and the path answers nothing
    // but an upgrade.
    let accepted = websocket_handshake(daemon.address(), &path, Some(&bearer(&token)));
    assert_eq!(accepted.status, 101, "{}", accepted.body);
    let error = client.get(&path).error(400);
    assert_eq!(error.code, ErrorCode::InvalidRequest, "{error:?}");
    let error = client.post(&path, None, "{}").error(404);
    assert_eq!(error.code, ErrorCode::NotFound, "{error:?}");
    assert_eq!(show(&state_dir, &id), before);
}

#[test]
fn a_refused_subscription_gets_a_structured_answer_and_the_matching_close() {
    let dir = scratch("refused-subscriptions");
    let daemon = Daemon::start(&dir.join("state"));
    let mut client = daemon.client();
    let id = create_workspace(&mut client, "workspace", "refusals");

    let mut stream = Follower::open(&daemon, &id);
    stream.send(&json!({ "type": "subscribe", "versions": [2, 3], "after": 0 }));
    match stream.message() {
        ServerMessage::Error(error) => {
            assert_eq!(error.code, ErrorCode::UnsupportedVersion);
            assert_eq!(error.supported_versions, Some(vec![1]));
        }
        other => panic!("expected an error, got {other:?}"),
    }
    stream.closed_with(DisconnectReason::UnsupportedVersion);

    let unknown = WorkspaceId::mint().unwrap().to_string();
    for workspace in [unknown.as_str(), "not-an-id"] {
        let mut stream = Follower::open(&daemon, workspace);
        stream.subscribe(0);
        match stream.message() {
            ServerMessage::Error(error) => assert_eq!(error.code, ErrorCode::UnknownWorkspace),
            other => panic!("expected an error, got {other:?}"),
        }
        stream.closed_with(DisconnectReason::UnknownWorkspace);
    }

    for first in [
        json!({ "type": "pause" }),
        json!({ "type": "subscribe", "after": 0 }),
        json!("subscribe"),
    ] {
        let mut stream = Follower::open(&daemon, &id);
        stream.send(&first);
        match stream.message() {
            ServerMessage::Error(error) => {
                assert_eq!(error.code, ErrorCode::InvalidRequest, "{first}");
            }
            other => panic!("expected an error, got {other:?}"),
        }
        stream.closed_with(DisconnectReason::InvalidRequest);
    }
}

/// Section 9 case: replay from a cursor.
/// Section 9 label: state recovery.
#[test]
fn a_cursor_yields_exactly_the_later_events_in_order_and_the_latest_cursor_only_live_ones() {
    let dir = scratch("replay-from-cursor");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut client = daemon.client();
    let id = create_workspace(&mut client, "workspace", "replayed");
    for index in 0..6 {
        create_session(&mut client, &format!("session-{index}"), &id);
    }
    let events = |state_dir: &Path| -> Vec<String> {
        show(state_dir, &id)
            .into_iter()
            .filter(|line| line.starts_with("event "))
            .collect()
    };

    // Each round commits one more event after its replay.
    for (after, latest) in [(0, 7), (3, 8), (6, 9)] {
        let stored = events(&state_dir);
        assert_eq!(stored.len(), latest);
        let latest = u64::try_from(latest).unwrap();
        let (mut follower, subscribed) = follow(&daemon, &id, after);
        assert_eq!(subscribed.latest_seq, latest);
        for seq in after + 1..=latest {
            let event = follower.event();
            assert_eq!(event.seq, seq, "after {after}");
            assert_eq!(
                event_line(&event),
                stored[usize::try_from(seq - 1).unwrap()]
            );
        }
        // The next event is the next commit: nothing was repeated or left
        // over from the replay.
        let next = create_session(&mut client, &format!("next-after-{after}"), &id);
        let event = follower.event();
        assert_eq!(event.seq, next.seq, "after {after}");
        assert_eq!(next.seq, latest + 1);
        assert_eq!(event.subject_id, next.session.id);
    }

    // At the latest sequence number nothing is replayed: the first event is
    // the first live one.
    let latest = client
        .get(&local::snapshot_path(&id))
        .json::<Snapshot>()
        .seq;
    assert_eq!(latest, 10);
    let (mut follower, subscribed) = follow(&daemon, &id, latest);
    assert_eq!(subscribed.latest_seq, latest);
    for round in 0..3 {
        let live = create_session(&mut client, &format!("live-{round}"), &id);
        let event = follower.event();
        assert_eq!(event.seq, live.seq);
        assert_eq!(event.seq, latest + 1 + round);
        assert_eq!(event.event_type, EventType::SessionCreated);
        assert_eq!(event.subject_id, live.session.id);
    }
}

#[test]
fn snapshot_then_follow_under_concurrent_writers_receives_every_later_event_once_in_order() {
    const WRITERS: usize = 4;
    const ROUNDS: usize = 5;
    let dir = scratch("snapshot-and-follow");
    let daemon = Daemon::start(&dir.join("state"));
    let mut client = daemon.client();
    let id = create_workspace(&mut client, "workspace", "contended");

    // Each writer commits once, reports, keeps writing while the snapshot is
    // taken, and writes more after the follower subscribed.
    let (started, writers_started) = mpsc::channel();
    let mut gates = Vec::new();
    let mut writers = Vec::new();
    for writer in 0..WRITERS {
        let (gate, gate_open) = mpsc::channel::<()>();
        gates.push(gate);
        let started = started.clone();
        let (address, authorization) = (daemon.address(), bearer(daemon.token()));
        let id = id.clone();
        writers.push(thread::spawn(move || {
            let mut client = Client::connect(address, Some(&authorization));
            create_session(&mut client, &format!("w{writer}-first"), &id);
            started.send(()).unwrap();
            let mut round = |phase: &str, index: usize| {
                let key = format!("w{writer}-{phase}-{index}");
                rename(&mut client, &format!("{key}-rename"), &id, &key);
                let session = create_session(&mut client, &format!("{key}-session"), &id);
                close_session(&mut client, &format!("{key}-close"), &session.session.id);
            };
            for index in 0..ROUNDS {
                round("during", index);
            }
            gate_open.recv_timeout(DEADLINE).unwrap();
            for index in 0..ROUNDS {
                round("after", index);
            }
        }));
    }
    for _ in 0..WRITERS {
        writers_started.recv_timeout(DEADLINE).unwrap();
    }

    let snapshot: Snapshot = client.get(&local::snapshot_path(&id)).json();
    assert!(snapshot.seq > WRITERS as u64, "{}", snapshot.seq);
    let (mut follower, subscribed) = follow(&daemon, &id, snapshot.seq);
    assert!(subscribed.latest_seq >= snapshot.seq);
    for gate in gates {
        gate.send(()).unwrap();
    }
    for writer in writers {
        writer.join().unwrap();
    }

    let last: Snapshot = client.get(&local::snapshot_path(&id)).json();
    // Every writer committed 1 + 3 * 2 * ROUNDS events after the workspace.
    assert_eq!(last.seq, 1 + (WRITERS * (1 + 6 * ROUNDS)) as u64);
    assert!(last.seq > subscribed.latest_seq);
    let mut state = State::of(&snapshot);
    for seq in snapshot.seq + 1..=last.seq {
        let event = follower.event();
        assert_eq!(event.seq, seq);
        state.apply(&event);
    }
    assert_eq!(state, State::of(&last));

    // Nothing was held back or repeated: the next event is the next commit.
    let next = create_session(&mut client, "after-all", &id);
    assert_eq!(next.seq, last.seq + 1);
    assert_eq!(follower.event().seq, next.seq);
}

#[test]
fn a_cursor_older_than_retention_is_told_to_resnapshot_and_then_follows_from_a_snapshot() {
    let dir = scratch("retention");
    let state_dir = dir.join("state");
    let daemon = Daemon::start_with(&state_dir, |command| {
        command.args(["--event-retention", "3"]);
    });
    let mut client = daemon.client();
    let id = create_workspace(&mut client, "workspace", "name-0");
    for index in 1..=9 {
        let seq = rename(
            &mut client,
            &format!("rename-{index}"),
            &id,
            &format!("name-{index}"),
        );
        assert_eq!(seq, 1 + index);
    }
    // The store keeps the last three events, 8 to 10.
    let events: Vec<String> = show(&state_dir, &id)
        .into_iter()
        .filter(|line| line.starts_with("event "))
        .collect();
    assert_eq!(events.len(), 3, "{events:?}");
    assert!(events[0].starts_with("event 8 "), "{events:?}");

    let answer = ResnapshotRequired {
        first_available_seq: 8,
        latest_seq: 10,
    };
    for after in [0, 1, 6, 11, 500] {
        let mut stream = Follower::open(&daemon, &id);
        stream.subscribe(after);
        assert_eq!(
            stream.message(),
            ServerMessage::ResnapshotRequired(answer),
            "after {after}"
        );
        stream.closed_with(DisconnectReason::ResnapshotRequired);
    }

    // The oldest cursor that can be followed is one before the oldest event.
    let (mut follower, subscribed) = follow(&daemon, &id, 7);
    assert_eq!(subscribed.latest_seq, 10);
    for seq in 8..=10 {
        assert_eq!(follower.event().seq, seq);
    }

    // A client told to resnapshot takes a snapshot and follows from it.
    let snapshot: Snapshot = client.get(&local::snapshot_path(&id)).json();
    assert_eq!(snapshot.seq, 10);
    assert_eq!(snapshot.workspace.name, "name-9");
    let (mut resumed, subscribed) = follow(&daemon, &id, snapshot.seq);
    assert_eq!(subscribed.latest_seq, 10);
    let mut state = State::of(&snapshot);
    for index in 10..=13 {
        let seq = rename(
            &mut client,
            &format!("rename-{index}"),
            &id,
            &format!("name-{index}"),
        );
        let event = resumed.event();
        assert_eq!(event.seq, seq);
        state.apply(&event);
        assert_eq!(follower.event(), event);
    }
    let last: Snapshot = client.get(&local::snapshot_path(&id)).json();
    assert_eq!(last.seq, 14);
    assert_eq!(state, State::of(&last));
}

/// Section 9 case: slow client.
/// Section 9 label: state recovery.
#[test]
fn a_client_that_stops_reading_is_disconnected_as_slow_while_others_keep_up_and_it_catches_up() {
    // Every rename event carries the old and the new name, so 96 of them
    // are some 12 MiB, several times what the socket buffers between the
    // daemon and a client that stopped reading can hold.
    const RENAMES: u64 = 96;
    const NAME_BYTES: usize = 64 * 1024;
    let dir = scratch("slow-consumer");
    let state_dir = dir.join("state");
    let daemon = Daemon::start_with(&state_dir, |command| {
        command.env("NOETAXIS_EVENT_BUFFER", "8");
    });
    let mut client = daemon.client();
    let id = create_workspace(&mut client, "workspace", "small");
    let last_seq = 1 + RENAMES;
    let name = |index: u64| format!("{index:03}-{}", "x".repeat(NAME_BYTES));

    let mut slow = Follower::open_with_receive_buffer(&daemon, &id, 4096);
    slow.subscribe(1);
    assert_eq!(slow.subscribed().latest_seq, 1);
    let (mut fast, _) = follow(&daemon, &id, 1);

    // The slow client reads nothing while the events are committed; every
    // request is still answered, and the other client receives each event.
    // It reads each one before the next rename, so however busy the machine
    // is, it never falls the buffer behind itself.
    for index in 1..=RENAMES {
        let seq = rename(&mut client, &format!("rename-{index}"), &id, &name(index));
        assert_eq!(seq, 1 + index);
        let event = fast.event();
        assert_eq!(event.seq, seq);
        assert_eq!(event.event_type, EventType::WorkspaceRenamed);
        assert_eq!(event.payload["to"], json!(name(index)));
    }
    let snapshot: Snapshot = client.get(&local::snapshot_path(&id)).json();
    assert_eq!(snapshot.seq, last_seq);
    // A new connection is answered too while the slow client still reads
    // nothing.
    let listed: ListWorkspacesResponse = daemon.client().get(WORKSPACES_PATH).json();
    assert_eq!(listed.workspaces.len(), 1);

    // The slow client finds the events that reached it, in order, and then
    // the close of a slow consumer.
    let mut received = 1;
    loop {
        match slow.receive() {
            Received::Message(ServerMessage::Event(frame)) => {
                assert_eq!(frame.event.seq, received + 1);
                received = frame.event.seq;
            }
            Received::Closed { code, reason } => {
                assert_eq!(code, DisconnectReason::SlowConsumer.close_code());
                assert_eq!(reason, "slow_consumer");
                break;
            }
            other => panic!("expected an event or the close, got {other:?}"),
        }
    }
    assert!(received < last_seq, "the slow client received everything");

    // It reconnects and catches up from its cursor, with no gap and no
    // duplicate.
    let (mut caught_up, subscribed) = follow(&daemon, &id, received);
    assert_eq!(subscribed.latest_seq, last_seq);
    for seq in received + 1..=last_seq {
        assert_eq!(caught_up.event().seq, seq);
    }
    let next = rename(&mut client, "after", &id, "after");
    assert_eq!(next, last_seq + 1);
    assert_eq!(caught_up.event().seq, next);
    assert_eq!(fast.event().seq, next);

    let stopped = daemon.stop();
    assert!(
        stopped.stdout.starts_with("noetaxisd ready listen="),
        "{}",
        stopped.stdout
    );
    assert!(stopped.stderr.is_empty(), "{}", stopped.stderr);
}

#[test]
fn a_reading_client_replaying_more_than_the_buffer_under_a_writer_reaches_live_events() {
    // The backlog's renames carry 64 KiB names, so its replay fills the
    // sockets and the queue of BUFFER events; the writer's names are short,
    // so the live events cost the follower little to read.
    const BUFFER: u64 = 8;
    const BACKLOG: u64 = 48;
    const NAME_BYTES: usize = 64 * 1024;
    const LIVE: u64 = 200;
    /// What the follower tells the writer.
    enum Progress {
        /// The follower received the event with this sequence number.
        Received(u64),
        /// The follower has received enough; the writer stops.
        Stop,
    }
    let dir = scratch("backlog-then-live");
    let daemon = Daemon::start_with(&dir.join("state"), |command| {
        command.env("NOETAXIS_EVENT_BUFFER", BUFFER.to_string());
    });
    let mut client = daemon.client();
    let id = create_workspace(&mut client, "workspace", "backlog");
    for index in 1..=BACKLOG {
        let name = format!("{index:03}-{}", "x".repeat(NAME_BYTES));
        assert_eq!(
            rename(&mut client, &format!("backlog-{index}"), &id, &name),
            1 + index
        );
    }

    // A writer commits renames from before the follower subscribes until
    // the follower has received LIVE events past its replay.
    // After its first commit, it commits the next one only while the
    // follower has received all but fewer than BUFFER of its events, as the
    // follower reports them.
    // So however the threads are scheduled, the queue never holds BUFFER
    // events committed after the catch-up, which would rightly end the
    // stream as a slow consumer, while the writer still commits during the
    // end of the replay and after it.
    let (started, writer_started) = mpsc::channel();
    let (progress, follower_progress) = mpsc::channel();
    let writer = {
        let (address, authorization) = (daemon.address(), bearer(daemon.token()));
        let id = id.clone();
        thread::spawn(move || {
            let mut client = Client::connect(address, Some(&authorization));
            let mut last = rename(&mut client, "live-0", &id, "live-0");
            started.send(()).unwrap();
            let mut received = 1;
            'writing: for index in 1.. {
                loop {
                    let reported = if last - received < BUFFER {
                        match follower_progress.try_recv() {
                            Ok(reported) => reported,
                            Err(mpsc::TryRecvError::Empty) => break,
                            Err(mpsc::TryRecvError::Disconnected) => {
                                panic!("the follower is gone")
                            }
                        }
                    } else {
                        follower_progress.recv_timeout(DEADLINE).unwrap()
                    };
                    match reported {
                        Progress::Received(seq) => received = seq,
                        Progress::Stop => break 'writing,
                    }
                }
                last = rename(
                    &mut client,
                    &format!("live-{index}"),
                    &id,
                    &format!("live-{index}"),
                );
            }
            last
        })
    };
    writer_started.recv_timeout(DEADLINE).unwrap();

    let (mut follower, subscribed) = follow(&daemon, &id, 1);
    assert!(subscribed.latest_seq > 1 + BACKLOG, "{subscribed:?}");
    let mut received = 1;
    let mut next = |follower: &mut Follower| match follower.receive() {
        Received::Message(ServerMessage::Event(frame)) => {
            assert_eq!(frame.event.seq, received + 1);
            received = frame.event.seq;
            // Once the writer stopped, nobody reads the report.
            let _ = progress.send(Progress::Received(received));
            received
        }
        other => panic!("expected event {}, got {other:?}", received + 1),
    };
    let mut seen = 1;
    while seen < subscribed.latest_seq + LIVE {
        seen = next(&mut follower);
    }
    progress.send(Progress::Stop).unwrap();
    // The writer may have committed nothing past the last event the
    // follower received.
    let last = writer.join().unwrap();
    while seen < last {
        seen = next(&mut follower);
    }

    // Still live: the next commit is the next event.
    let after = rename(&mut client, "after", &id, "after");
    assert_eq!(after, last + 1);
    assert_eq!(next(&mut follower), after);
}

#[test]
fn every_streamed_event_is_already_stored_and_commits_from_beside_the_daemon_reach_the_stream() {
    let dir = scratch("committed-before-sent");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut client = daemon.client();
    let id = create_workspace(&mut client, "workspace", "committed");
    let (mut follower, subscribed) = follow(&daemon, &id, 1);
    assert_eq!(subscribed.latest_seq, 1);

    // Each received event is already in the store, as a separate process
    // reads it.
    let receive = |follower: &mut Follower, seq: u64| {
        let event = follower.event();
        assert_eq!(event.seq, seq);
        assert!(
            show(&state_dir, &id).contains(&event_line(&event)),
            "{event:?}"
        );
        event
    };

    let open = create_session(&mut client, "open", &id);
    assert_eq!(receive(&mut follower, 2).subject_id, open.session.id);
    let closed = create_session(&mut client, "closed", &id);
    receive(&mut follower, 3);
    close_session(&mut client, "close", &closed.session.id);
    receive(&mut follower, 4);

    // Refused mutations, a rename to the same name, and attach and detach
    // record nothing, so the next event is the next commit, numbered right
    // after the last one.
    let answers = [
        client.post(
            &local::close_session_path(&closed.session.id),
            Some("close-again"),
            "",
        ),
        client.post(
            &local::rename_workspace_path(&id),
            Some("empty"),
            r#"{"name":""}"#,
        ),
        client.post(&local::sessions_path(&id), None, "{}"),
        client.post(
            &local::rename_workspace_path(&id),
            Some("unchanged"),
            r#"{"name":"committed"}"#,
        ),
    ];
    assert_eq!(answers[0].error(409).code, ErrorCode::SessionClosed);
    assert_eq!(answers[1].error(400).code, ErrorCode::InvalidRequest);
    assert_eq!(answers[2].error(400).code, ErrorCode::MissingIdempotencyKey);
    assert_eq!(answers[3].json::<RenameWorkspaceResponse>().seq, None);
    for _ in 0..2 {
        let mut attached = daemon.client();
        attached
            .post(&local::attach_session_path(&open.session.id), None, "")
            .json::<serde_json::Value>();
        attached
            .post(&local::detach_session_path(&open.session.id), None, "")
            .json::<serde_json::Value>();
        attached
            .post(&local::attach_session_path(&open.session.id), None, "")
            .json::<serde_json::Value>();
    }
    let renamed = rename(&mut client, "rename", &id, "renamed");
    assert_eq!(renamed, 5);
    assert_eq!(
        receive(&mut follower, 5).event_type,
        EventType::WorkspaceRenamed
    );

    // An administrative command beside the daemon commits in its own
    // process; the live stream still gets its event, in order.
    let line = admin(&state_dir, &["session", "create", &id]);
    assert_eq!(line.len(), 1, "{line:?}");
    let (session_id, seq) = line[0]
        .strip_prefix("ok ")
        .and_then(|rest| rest.split_once(" seq="))
        .unwrap_or_else(|| panic!("not an ok line: {line:?}"));
    assert_eq!(seq, "6");
    let event = receive(&mut follower, 6);
    assert_eq!(event.event_type, EventType::SessionCreated);
    assert_eq!(event.subject_id, session_id);
    let next = create_session(&mut client, "after-admin", &id);
    assert_eq!(next.seq, 7);
    assert_eq!(receive(&mut follower, 7).subject_id, next.session.id);
}

#[test]
fn run_refuses_event_settings_that_are_not_positive_integers_before_it_starts() {
    let dir = scratch("settings");
    let state_dir = dir.join("state");
    let run = |args: &[&str], env: Option<(&str, &str)>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_noetaxisd"));
        command
            .arg("--state-dir")
            .arg(&state_dir)
            .arg("run")
            .args(args)
            .env_remove("NOETAXIS_STATE_DIR")
            .env_remove("NOETAXIS_EVENT_RETENTION")
            .env_remove("NOETAXIS_EVENT_BUFFER")
            .stdin(std::process::Stdio::null());
        if let Some((name, value)) = env {
            command.env(name, value);
        }
        command.output().unwrap()
    };
    for flag in ["--event-retention", "--event-buffer"] {
        for value in ["0", "-1", "many"] {
            let output = run(&[&format!("{flag}={value}")], None);
            assert_eq!(output.status.code(), Some(2), "{flag} {value}");
            assert!(output.stdout.is_empty());
            assert!(text(&output.stderr).contains(flag), "{flag} {value}");
        }
    }
    for name in ["NOETAXIS_EVENT_RETENTION", "NOETAXIS_EVENT_BUFFER"] {
        for value in ["0", "", "ten"] {
            let output = run(&[], Some((name, value)));
            assert_eq!(output.status.code(), Some(1), "{name}={value}");
            assert!(output.stdout.is_empty());
            assert_eq!(
                text(&output.stderr),
                format!("error: {name} must be a positive integer, not {value:?}\n")
            );
        }
        // The flag wins over the variable.
        let flag = if name == "NOETAXIS_EVENT_RETENTION" {
            "--event-retention"
        } else {
            "--event-buffer"
        };
        let daemon = Daemon::start_with(&state_dir, |command| {
            command.args([flag, "5"]).env(name, "ten");
        });
        drop(daemon);
    }
    assert!(state_dir.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_write_that_fails_before_its_commit_sends_no_event_to_a_subscription() {
    let dir = scratch("failed-commit");
    let state_dir = dir.join("state");
    let store = Arc::new(Store::open(&state_dir).unwrap());
    let redactor = Redactor::new();
    let secrets = Resolver::new(
        secret::open(BackendKind::File, &state_dir).unwrap(),
        redactor.clone(),
    );
    let service = Service::new(
        Arc::clone(&store),
        SourceHost::new(secrets, redactor, &state_dir),
        QueryHost::new(
            ExecutionHost::new(Limits::default(), tokio::runtime::Handle::current()),
            ArtifactDir::open(&state_dir).unwrap(),
            Caps::default(),
            DEFAULT_WORKSPACE_QUOTA_BYTES,
        ),
    );
    let key = |text: &str| IdempotencyKey::new(text).unwrap();
    let workspace = service
        .create_workspace(
            &key("workspace"),
            CreateWorkspaceRequest {
                name: "guarded".to_owned(),
            },
        )
        .await
        .unwrap()
        .workspace;
    let SubscribeAnswer::Following(mut subscription) =
        service.subscribe(&workspace.id, 1).await.unwrap()
    else {
        panic!("the cursor 1 can be followed");
    };
    assert_eq!(subscription.latest_seq(), 1);

    store
        .set_before_commit(Some(Box::new(|_| Err("refused at the commit".to_owned()))))
        .unwrap();
    let refused = service
        .create_session(&workspace.id, &key("refused"), CreateSessionRequest {})
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::Internal);
    store.set_before_commit(None).unwrap();

    let created = service
        .create_session(&workspace.id, &key("created"), CreateSessionRequest {})
        .await
        .unwrap();
    assert_eq!(created.seq, 2);
    let next = tokio::time::timeout(DEADLINE, subscription.next())
        .await
        .unwrap();
    let Next::Event(event) = next else {
        panic!("expected an event, got {next:?}");
    };
    assert_eq!(event.seq, 2);
    assert_eq!(event.subject_id, created.session.id);
    let stored = store
        .events(&WorkspaceId::parse(&workspace.id).unwrap())
        .unwrap();
    assert_eq!(stored.len(), 2);
    assert_eq!(protocol_event(&stored[1]), event);
}
