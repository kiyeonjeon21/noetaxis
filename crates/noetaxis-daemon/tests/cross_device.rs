//! The cross-device cases of scope section 9 against a real `noetaxisd run`
//! over real sockets, for the cases no other test binary covers in full: a
//! client that disconnects while its query runs, reattachment by session ID
//! from a second client over TLS, duplicates skipped by sequence number and
//! retries answered by idempotency key, an event stream severed without a
//! close frame, a local client and a device attached to one workspace, and a
//! graceful restart during a query.
//! `docs/cross-device-tests.md` maps every section 9 case, these and the ones
//! cited from other test binaries, to its test and its label.
//!
//! Each test runs its own daemons on its own state directory under
//! `CARGO_TARGET_TMPDIR`, listening on ports the operating system chose, so
//! test binaries and copies of them run side by side.
//! A slow statement is slow by construction (a count over a recursive
//! sequence in SQLite), and no fixed sleep gates an assertion: every wait is
//! for a line, a message, a state the daemon reports, a response or an exit,
//! with the generous deadline of `daemon_support`.

mod daemon_support;

#[path = "daemon_support/queries.rs"]
mod query_support;

#[path = "daemon_support/remote.rs"]
mod remote_support;

#[path = "daemon_support/signals.rs"]
mod signal_support;

mod scratch_support;

use std::fs;
use std::net::{Shutdown, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;

use noetaxis_core::RecordBatch;
use noetaxis_core::arrow::array::{Array, Int64Array};
use noetaxis_protocol::local::{self, AUTHORIZATION_HEADER, bearer};
use noetaxis_protocol::{
    AttachResponse, CancelQueryResponse, CreateSessionResponse, CreateSqlBlockResponse, ErrorCode,
    Event, EventType, ExecuteBlockResponse, ExecutionState, ListWorkspacesResponse, Query,
    RenameWorkspaceResponse, ServerMessage, Snapshot,
};
use serde_json::json;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{self, Message, WebSocket};

use daemon_support::{Client, DEADLINE, Daemon, websocket_handshake};
use query_support::{Desk, key, replay};
use remote_support::RemoteDaemon;
use scratch_support::Scratch;

/// The bound of the count the disconnect case runs: a few seconds of SQLite
/// work on an idle machine, so the query is still running when its client
/// has gone and a new connection reads it, and it still completes well
/// within [`DEADLINE`] on a loaded one.
const BOUND: u64 = 10_000_000;

/// The bound of the count that runs until a signal stops the daemon:
/// minutes of engine work, finite.
const LONG_BOUND: u64 = 1_000_000_000;

/// The SQLite query over the sample database.
const CUSTOMERS: &str =
    "SELECT \"Customer ID\" AS id, email FROM Customers ORDER BY \"Customer ID\"";

/// Counts the rows of a recursive sequence from 1 to `bound` inside SQLite,
/// returning one row with the count `bound` once it is done.
fn counting(bound: u64) -> String {
    format!(
        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < {bound}) \
         SELECT count(*) AS n FROM n"
    )
}

/// A fresh directory for one test; its state directory is `state` inside
/// it, which does not exist yet.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-cross-device", test);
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

/// A desk on `workspace_id` and `session_id`, through a new connection to
/// `daemon`.
fn reopen(daemon: &Daemon, workspace_id: &str, session_id: &str) -> Desk {
    Desk {
        client: daemon.client(),
        workspace_id: workspace_id.to_owned(),
        session_id: session_id.to_owned(),
    }
}

fn snapshot(desk: &mut Desk) -> Snapshot {
    let path = local::snapshot_path(&desk.workspace_id);
    desk.client.get(&path).json()
}

/// Attaches to the desk's session by its ID, which must answer the session
/// and a snapshot of the desk's workspace.
fn attach(desk: &mut Desk) -> AttachResponse {
    let attached: AttachResponse = desk
        .client
        .post(&local::attach_session_path(&desk.session_id), None, "")
        .json();
    assert_eq!(attached.session.id, desk.session_id);
    assert_eq!(attached.snapshot.workspace.id, desk.workspace_id);
    attached
}

fn create_session(client: &mut Client, workspace_id: &str) -> CreateSessionResponse {
    client
        .post(
            &local::sessions_path(workspace_id),
            Some(&key("session")),
            "{}",
        )
        .json()
}

/// The types of the events of the subject `subject_id` among `events`.
fn types_of(events: &[Event], subject_id: &str) -> Vec<EventType> {
    events
        .iter()
        .filter(|event| event.subject_id == subject_id)
        .map(|event| event.event_type.clone())
        .collect()
}

/// How many of `events` have the type `event_type`.
fn count_of_type(events: &[Event], event_type: &EventType) -> usize {
    events
        .iter()
        .filter(|event| &event.event_type == event_type)
        .count()
}

/// The one integer `batches` hold, the result of a count.
fn single_count(batches: &[RecordBatch]) -> u64 {
    assert_eq!(query_support::rows(batches), 1);
    let batch = batches.iter().find(|batch| batch.num_rows() == 1).unwrap();
    let column = batch
        .column(0)
        .as_any()
        .downcast_ref::<Int64Array>()
        .unwrap();
    u64::try_from(column.value(0)).unwrap()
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

/// Section 9 case: client disconnect during a query.
/// Section 9 label: continuation of running work.
///
/// The client that started a query drops its HTTP connection and its event
/// stream while the query runs, with no cancel and no close frame; nothing
/// re-submits the query, and a new connection finds it still running, waits
/// for it to complete, attaches by the same session ID and reads its
/// artifact by pages.
#[test]
fn a_query_whose_client_disconnects_while_it_runs_completes_and_a_new_connection_reads_it() {
    let dir = scratch("disconnect-during-query");
    let daemon = Daemon::start(&dir.join("state"));
    let mut desk = Desk::open(&daemon, "disconnect");
    let shop = sqlite_source(&mut desk);
    let block = desk.sql_block(&shop, &counting(BOUND), &json!({}));
    let after = desk.last_seq();
    let (mut stream, _) = query_support::Follower::subscribe(&daemon, &desk.workspace_id, after);
    let query = desk.execute(&block.id);
    desk.wait_for(&query.id, ExecutionState::Running);
    let seen: Vec<EventType> = (0..2).map(|_| stream.event().event_type).collect();
    assert_eq!(seen, [EventType::QueryQueued, EventType::QueryRunning]);

    // Every connection of the client goes away.
    let (workspace_id, session_id) = (desk.workspace_id.clone(), desk.session_id.clone());
    drop(stream);
    drop(desk);

    let mut desk = reopen(&daemon, &workspace_id, &session_id);
    let first = desk.show(&query.id);
    assert_eq!(
        first.state,
        ExecutionState::Running,
        "the query ended before the first read after the disconnect, so BOUND is too small: \
         {first:?}"
    );
    let done = desk.wait_for(&query.id, ExecutionState::Completed);
    let attached = attach(&mut desk);
    let recorded: Vec<&Query> = attached
        .snapshot
        .queries
        .iter()
        .filter(|recorded| recorded.block_id == block.id)
        .collect();
    // The block has exactly the one query: nothing re-submitted it.
    assert_eq!(recorded, [&done]);
    let artifact_id = done.artifact_id.clone().unwrap();
    assert!(
        attached
            .snapshot
            .artifacts
            .iter()
            .any(|artifact| artifact.id == artifact_id && artifact.query_id == query.id),
        "{:?}",
        attached.snapshot.artifacts
    );
    assert_eq!(desk.artifact(&artifact_id).row_count, 1);
    // Pages of one row: the row, then a page past the end.
    let (schemas, batches) = desk.read_all(&artifact_id, 1);
    assert_eq!(schemas.len(), 2);
    assert_eq!(single_count(&batches), BOUND);
    assert_eq!(
        types_of(&replay(&daemon, &workspace_id, after), &query.id),
        [
            EventType::QueryQueued,
            EventType::QueryRunning,
            EventType::QueryCompleted
        ]
    );
}

/// Section 9 case: reattachment by session ID from a second client.
/// Section 9 label: state recovery.
///
/// A local client creates a workspace and a session and runs a query; an
/// enrolled device, a second and independent client over TLS, attaches by
/// the same session ID and gets the snapshot the first client gets at the
/// same sequence number, then follows from it and stays equal to the first
/// client after more work.
#[test]
fn a_device_reattaches_by_session_id_over_tls_and_sees_the_snapshot_the_first_client_sees() {
    let dir = scratch("reattach-from-second-client");
    let remote = RemoteDaemon::start_with(&dir.join("state"), |_| {});
    let mut desk = Desk::open(&remote.daemon, "reattach");
    let shop = sqlite_source(&mut desk);
    let done = desk.run(&shop, CUSTOMERS, &json!({}));
    assert_eq!(done.state, ExecutionState::Completed, "{done:?}");
    let first = attach(&mut desk);

    let device = remote.enrolled("second client");
    let mut second = remote.connect(Some(&device.authorization()));
    let listed: ListWorkspacesResponse = second.get(local::WORKSPACES_PATH).json();
    let ids: Vec<&str> = listed
        .workspaces
        .iter()
        .map(|workspace| workspace.id.as_str())
        .collect();
    assert_eq!(ids, [desk.workspace_id.as_str()]);
    let attached: AttachResponse = second
        .post(&local::attach_session_path(&desk.session_id), None, "")
        .json();
    assert_eq!(attached.session, first.session);
    assert_eq!(attached.snapshot.seq, first.snapshot.seq);
    assert_eq!(attached.snapshot, first.snapshot);
    assert!(attached.snapshot.queries.iter().any(|query| query == &done));

    // The device follows from the snapshot and receives what the first
    // client does next, as a replay holds it.
    let events = local::events_path(&desk.workspace_id);
    let upgrade = remote.handshake(&events, Some(&device.authorization()));
    assert_eq!(upgrade.status, 101, "{}", upgrade.body);
    let (mut follower, subscribed) = remote.follow(&device, &desk.workspace_id, first.snapshot.seq);
    assert_eq!(subscribed.latest_seq, first.snapshot.seq);
    let later = desk.run(&shop, CUSTOMERS, &json!({}));
    assert_eq!(later.state, ExecutionState::Completed, "{later:?}");
    let last = desk.last_seq();
    let received: Vec<Event> = (first.snapshot.seq..last)
        .map(|_| follower.event())
        .collect();
    assert_eq!(
        received,
        replay(&remote.daemon, &desk.workspace_id, first.snapshot.seq)
    );

    // Attached again, both see the same snapshot at the new sequence number.
    let again: AttachResponse = second
        .post(&local::attach_session_path(&desk.session_id), None, "")
        .json();
    let local_again = attach(&mut desk);
    assert_eq!(again.snapshot.seq, last);
    assert_eq!(again.snapshot, local_again.snapshot);
}

/// The events a client applied, keyed by sequence number: an event at or
/// below the last one applied is a duplicate, skipped and noted.
#[derive(Default)]
struct Applied {
    events: Vec<Event>,
    skipped: Vec<u64>,
}

impl Applied {
    /// The sequence number of the last event applied, 0 for none.
    fn last(&self) -> u64 {
        self.events.last().map_or(0, |event| event.seq)
    }

    /// Applies `event` unless it is a duplicate; an event past the next one
    /// would be a gap.
    fn apply(&mut self, event: Event) {
        if event.seq <= self.last() {
            self.skipped.push(event.seq);
        } else {
            assert_eq!(event.seq, self.last() + 1, "a gap before {event:?}");
            self.events.push(event);
        }
    }
}

/// Section 9 case: duplicate handling.
/// Section 9 label: state recovery.
///
/// A client that applies events keyed by sequence number follows, stops, and
/// follows again from a cursor older than its last applied event, so the
/// replay overlaps what it has; it applies each event once, and what it
/// applied equals a replay from 0.
#[test]
fn a_client_applying_by_sequence_number_skips_an_overlapping_replay_and_equals_a_full_one() {
    let dir = scratch("duplicates-by-sequence");
    let daemon = Daemon::start(&dir.join("state"));
    let mut desk = Desk::open(&daemon, "applied");
    for _ in 0..6 {
        create_session(&mut desk.client, &desk.workspace_id);
    }
    assert_eq!(desk.last_seq(), 8);

    let mut applied = Applied::default();
    let (mut follower, subscribed) =
        query_support::Follower::subscribe(&daemon, &desk.workspace_id, 0);
    assert_eq!(subscribed.latest_seq, 8);
    for _ in 0..5 {
        applied.apply(follower.event());
    }
    assert_eq!(applied.last(), 5);
    drop(follower);

    for _ in 0..4 {
        create_session(&mut desk.client, &desk.workspace_id);
    }
    // The cursor is older than the last applied event, so the replay
    // repeats events 3 to 5.
    let (mut follower, subscribed) =
        query_support::Follower::subscribe(&daemon, &desk.workspace_id, 2);
    assert_eq!(subscribed.latest_seq, 12);
    for _ in 3..=12 {
        applied.apply(follower.event());
    }
    assert_eq!(applied.skipped, [3, 4, 5]);
    let seqs: Vec<u64> = applied.events.iter().map(|event| event.seq).collect();
    assert_eq!(seqs, (1..=12).collect::<Vec<u64>>());
    assert_eq!(applied.events, replay(&daemon, &desk.workspace_id, 0));

    // The next commit is applied once more, as the next event.
    let next = create_session(&mut desk.client, &desk.workspace_id);
    applied.apply(follower.event());
    assert_eq!(applied.last(), next.seq);
    assert_eq!(applied.skipped, [3, 4, 5]);
}

/// Section 9 case: duplicate handling.
/// Section 9 label: state recovery.
///
/// The creation of an SQL block, its execution and the deletion of the
/// artifact, each retried with its idempotency key, answer the first
/// response byte for byte, also after the query completed, and change the
/// state once: one block, one query, one artifact and one set of events.
#[test]
fn a_mutation_retried_with_its_idempotency_key_answers_the_first_response_and_changes_state_once() {
    let dir = scratch("duplicates-by-key");
    let daemon = Daemon::start(&dir.join("state"));
    let mut desk = Desk::open(&daemon, "retried");
    let shop = sqlite_source(&mut desk);
    let after = desk.last_seq();

    let body = json!({ "statement": CUSTOMERS, "source_id": shop });
    let created = desk.create_block("retried-block", &body);
    assert_eq!(created.status, 200, "{}", created.body);
    assert_eq!(desk.create_block("retried-block", &body), created);
    // The same key with another request changes nothing either.
    let other = desk.create_block(
        "retried-block",
        &json!({ "statement": "SELECT 1", "source_id": shop }),
    );
    assert_eq!(other.error(409).code, ErrorCode::IdempotencyKeyReused);
    let block = created.json::<CreateSqlBlockResponse>().block;

    let executed = desk.execute_with(&block.id, "retried-execute");
    assert_eq!(executed.status, 200, "{}", executed.body);
    assert_eq!(desk.execute_with(&block.id, "retried-execute"), executed);
    let query = executed.json::<ExecuteBlockResponse>().query;
    let done = desk.wait_for(&query.id, ExecutionState::Completed);
    assert_eq!(desk.execute_with(&block.id, "retried-execute"), executed);

    let artifact_id = done.artifact_id.clone().unwrap();
    let deleted = desk.delete_with(&artifact_id, "retried-delete");
    assert_eq!(deleted.status, 200, "{}", deleted.body);
    assert_eq!(desk.delete_with(&artifact_id, "retried-delete"), deleted);

    let snapshot = snapshot(&mut desk);
    let sql_blocks: Vec<&str> = snapshot
        .blocks
        .iter()
        .filter(|block| block.block_type == "sql")
        .map(|block| block.id.as_str())
        .collect();
    assert_eq!(sql_blocks, [block.id.as_str()]);
    let queries: Vec<&str> = snapshot
        .queries
        .iter()
        .map(|query| query.id.as_str())
        .collect();
    assert_eq!(queries, [query.id.as_str()]);
    assert!(snapshot.artifacts.is_empty(), "{:?}", snapshot.artifacts);
    let events = replay(&daemon, &desk.workspace_id, after);
    assert_eq!(types_of(&events, &block.id), [EventType::BlockCreated]);
    assert_eq!(
        types_of(&events, &query.id),
        [
            EventType::QueryQueued,
            EventType::QueryRunning,
            EventType::QueryCompleted
        ]
    );
    assert_eq!(count_of_type(&events, &EventType::ArtifactCreated), 1);
    assert_eq!(count_of_type(&events, &EventType::ArtifactDeleted), 1);
}

/// One event stream on a TCP connection the test keeps a handle to, so it
/// can cut the connection under the WebSocket without a close frame.
struct Severable {
    socket: WebSocket<TcpStream>,
    handle: TcpStream,
}

impl Severable {
    /// Subscribes to the events of `workspace_id` of `daemon` after `after`.
    fn subscribe(daemon: &Daemon, workspace_id: &str, after: u64) -> Self {
        let stream = TcpStream::connect(daemon.address()).unwrap();
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        stream.set_write_timeout(Some(DEADLINE)).unwrap();
        let handle = stream.try_clone().unwrap();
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
        let mut severable = Self { socket, handle };
        severable
            .socket
            .send(Message::text(
                json!({ "type": "subscribe", "versions": [1], "after": after }).to_string(),
            ))
            .unwrap();
        match severable.message() {
            ServerMessage::Subscribed(subscribed) => assert_eq!(subscribed.after, after),
            other => panic!("expected subscribed, got {other:?}"),
        }
        severable
    }

    fn message(&mut self) -> ServerMessage {
        loop {
            match self.socket.read() {
                Ok(Message::Text(text)) => {
                    return serde_json::from_str(text.as_str())
                        .unwrap_or_else(|error| panic!("{error}: {}", text.as_str()));
                }
                Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => {}
                Ok(other) => panic!("expected a text message, got {other:?}"),
                Err(error) => panic!("no message within {DEADLINE:?}: {error}"),
            }
        }
    }

    /// The next event of the stream.
    fn event(&mut self) -> Event {
        match self.message() {
            ServerMessage::Event(frame) => frame.event,
            other => panic!("expected an event, got {other:?}"),
        }
    }

    /// Shuts the TCP connection down both ways and drops the WebSocket, which
    /// sends nothing when dropped: the daemon gets no close frame.
    fn sever(self) {
        self.handle.shutdown(Shutdown::Both).unwrap();
        drop(self.socket);
    }
}

/// Section 9 case: network interruption without a close frame.
/// Section 9 label: state recovery.
///
/// While a writer keeps committing, an event stream is cut at the TCP level
/// with no WebSocket close frame; the daemon still answers requests, and a
/// stream resumed from the last cursor receives every later event exactly
/// once, in order, with contiguous sequence numbers up to the daemon's last
/// one, as a replay from that cursor holds them.
#[test]
fn a_stream_severed_without_a_close_frame_resumes_from_its_cursor_with_every_later_event_once() {
    let dir = scratch("network-interruption");
    let daemon = Daemon::start(&dir.join("state"));
    let mut desk = Desk::open(&daemon, "interrupted");
    let workspace_id = desk.workspace_id.clone();
    let start = desk.last_seq();
    let mut stream = Severable::subscribe(&daemon, &workspace_id, start);

    // A writer creates sessions on a connection of its own until it is told
    // to stop, and answers the sequence number of its last one.
    let (stop, told) = mpsc::channel::<()>();
    let writer = {
        let (address, authorization) = (daemon.address(), bearer(daemon.token()));
        let workspace_id = workspace_id.clone();
        thread::spawn(move || {
            let mut client = Client::connect(address, Some(&authorization));
            loop {
                let created = create_session(&mut client, &workspace_id);
                if told.try_recv().is_ok() {
                    return created.seq;
                }
            }
        })
    };
    let mut cursor = start;
    for _ in 0..5 {
        let event = stream.event();
        assert_eq!(event.seq, cursor + 1);
        cursor = event.seq;
    }
    stream.sever();

    // The daemon still answers, on a connection it had and on a new one.
    assert!(desk.last_seq() >= cursor);
    let listed: ListWorkspacesResponse = daemon.client().get(local::WORKSPACES_PATH).json();
    assert_eq!(listed.workspaces.len(), 1);

    let (mut follower, subscribed) =
        query_support::Follower::subscribe(&daemon, &workspace_id, cursor);
    assert!(subscribed.latest_seq >= cursor);
    let mut received: Vec<Event> = Vec::new();
    let next = |follower: &mut query_support::Follower, received: &mut Vec<Event>| {
        let event = follower.event();
        assert_eq!(event.seq, cursor + 1 + received.len() as u64, "{event:?}");
        received.push(event);
    };
    // Ten events past the cursor arrive while the writer still writes.
    while received.len() < 10 {
        next(&mut follower, &mut received);
    }
    stop.send(()).unwrap();
    let last = writer.join().unwrap();
    assert_eq!(desk.last_seq(), last);
    while received.last().map_or(cursor, |event| event.seq) < last {
        next(&mut follower, &mut received);
    }
    assert_eq!(received, replay(&daemon, &workspace_id, cursor));

    // Nothing was held back or repeated: the next commit is the next event.
    let after_all = create_session(&mut desk.client, &workspace_id);
    assert_eq!(after_all.seq, last + 1);
    assert_eq!(follower.event().seq, after_all.seq);

    let readiness = daemon.readiness().to_owned();
    let token = daemon.token().to_owned();
    let stopped = daemon.stop();
    assert!(
        stopped.stdout.starts_with(&format!("{readiness}\n")),
        "{}",
        stopped.stdout
    );
    assert!(!stopped.stderr.contains(&token));
}

/// Section 9 case: multiple attached clients.
/// Section 9 label: state recovery.
///
/// A local client and an enrolled device over TLS follow one workspace from
/// the same cursor while both of them change it, a query run to completion
/// among the changes; the two record the same events, element by element,
/// and the same as a replay from that cursor.
#[test]
fn a_local_client_and_a_device_on_one_workspace_record_the_same_events_as_a_replay() {
    let dir = scratch("multiple-clients");
    let remote = RemoteDaemon::start_with(&dir.join("state"), |_| {});
    let device = remote.enrolled("tablet");
    let mut desk = Desk::open(&remote.daemon, "shared");
    let shop = sqlite_source(&mut desk);
    let workspace_id = desk.workspace_id.clone();
    let cursor = desk.last_seq();
    let (mut local_follower, _) =
        remote_support::Follower::local(&remote.daemon, &workspace_id, cursor);
    let (mut device_follower, _) = remote.follow(&device, &workspace_id, cursor);

    let mut tablet = remote.connect(Some(&device.authorization()));
    let session: CreateSessionResponse = tablet
        .post(
            &local::sessions_path(&workspace_id),
            Some(&key("session")),
            "{}",
        )
        .json();
    let done = desk.run(&shop, CUSTOMERS, &json!({}));
    assert_eq!(done.state, ExecutionState::Completed, "{done:?}");
    let renamed: RenameWorkspaceResponse = tablet
        .post(
            &local::rename_workspace_path(&workspace_id),
            Some(&key("rename")),
            &json!({ "name": "renamed" }).to_string(),
        )
        .json();
    let last = desk.last_seq();
    assert_eq!(renamed.seq, Some(last));

    let count = last - cursor;
    let from_local: Vec<Event> = (0..count).map(|_| local_follower.event()).collect();
    let from_device: Vec<Event> = (0..count).map(|_| device_follower.event()).collect();
    for (local, device) in from_local.iter().zip(&from_device) {
        assert_eq!(
            (local.seq, &local.event_type, &local.payload),
            (device.seq, &device.event_type, &device.payload)
        );
    }
    assert_eq!(from_local, from_device);
    assert_eq!(from_local, replay(&remote.daemon, &workspace_id, cursor));
    let seqs: Vec<u64> = from_local.iter().map(|event| event.seq).collect();
    assert_eq!(seqs, (cursor + 1..=last).collect::<Vec<u64>>());
    assert_eq!(
        types_of(&from_local, &session.session.id),
        [EventType::SessionCreated]
    );
    assert_eq!(
        types_of(&from_local, &done.id),
        [
            EventType::QueryQueued,
            EventType::QueryRunning,
            EventType::QueryCompleted
        ]
    );
}

/// Section 9 case: graceful restart.
/// Section 9 label: state recovery.
///
/// After one query completed, a long query is running when SIGTERM stops
/// the daemon with exit status 0; restarted on the same state directory, the
/// same workspace and session IDs attach, the earlier artifact reads by
/// pages with the same rows, the events up to the stop replay unchanged
/// from a cursor, and the running query is interrupted with exactly one
/// event and never run again.
#[test]
fn a_graceful_restart_during_a_query_keeps_ids_artifacts_and_events_and_interrupts_it_once() {
    let dir = scratch("graceful-restart");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "restarted");
    let shop = sqlite_source(&mut desk);
    let done = desk.run(&shop, CUSTOMERS, &json!({}));
    assert_eq!(done.state, ExecutionState::Completed, "{done:?}");
    let artifact_id = done.artifact_id.clone().unwrap();
    let metadata = desk.artifact(&artifact_id);
    // Pages of two rows, so the result takes several.
    let (schemas, rows_before) = desk.read_all(&artifact_id, 2);
    assert!(schemas.len() > 2, "{} pages", schemas.len());
    let done_seq = desk.last_seq();

    let block = desk.sql_block(&shop, &counting(LONG_BOUND), &json!({}));
    let long = desk.execute(&block.id);
    desk.wait_for(&long.id, ExecutionState::Running);
    let seq = desk.last_seq();
    let before = replay(&daemon, &desk.workspace_id, 0);
    assert_eq!(before.len() as u64, seq);
    let token = daemon.token().to_owned();
    let readiness = daemon.readiness().to_owned();

    signal_support::send(&daemon, "TERM");
    let exited = signal_support::exit(daemon);
    assert_eq!(exited.status.code(), Some(0), "{}", exited.stderr);
    assert_eq!(exited.stdout, format!("{readiness}\n"));
    assert_eq!(exited.stderr, "");

    let daemon = Daemon::start(&state_dir);
    refuses_the_earlier_token(&daemon, &token, &desk.workspace_id);
    let mut desk = reopen(&daemon, &desk.workspace_id, &desk.session_id);
    let attached = attach(&mut desk);
    // The stop recorded one event, the interruption, and the start nothing.
    assert_eq!(attached.snapshot.seq, seq + 1);
    let after = replay(&daemon, &desk.workspace_id, 0);
    assert_eq!(after[..before.len()], before[..]);
    let from_cursor = replay(&daemon, &desk.workspace_id, done_seq);
    assert_eq!(from_cursor[..], after[usize::try_from(done_seq).unwrap()..]);
    let interruptions: Vec<&Event> = after
        .iter()
        .filter(|event| event.event_type == EventType::QueryInterrupted)
        .collect();
    assert_eq!(interruptions.len(), 1, "{interruptions:?}");
    assert_eq!(interruptions[0].subject_id, long.id);
    assert_eq!(interruptions[0].seq, seq + 1);
    assert_eq!(interruptions[0].payload["from"], json!("running"));
    let interrupted = desk.show(&long.id);
    assert_eq!(
        interrupted.state,
        ExecutionState::Interrupted,
        "{interrupted:?}"
    );
    assert_eq!(
        (&interrupted.artifact_id, &interrupted.error),
        (&None, &None)
    );
    assert!(attached.snapshot.queries.contains(&interrupted));

    // The artifact completed before the stop reads as before.
    assert_eq!(desk.artifact(&artifact_id), metadata);
    let (_, rows_after) = desk.read_all(&artifact_id, 2);
    query_support::assert_same_rows(&rows_after, &rows_before);

    // The interrupted query is not run again: a cancel changes nothing,
    // later work completes, and it gains no query, artifact or event.
    let cancel: CancelQueryResponse = desk.cancel_with(&long.id, &key("cancel")).json();
    assert_eq!((cancel.query, cancel.seq), (interrupted.clone(), None));
    let later = desk.run(&shop, CUSTOMERS, &json!({}));
    assert_eq!(later.state, ExecutionState::Completed, "{later:?}");
    assert_eq!(desk.show(&long.id), interrupted);
    assert_eq!(
        types_of(&replay(&daemon, &desk.workspace_id, 0), &long.id),
        [
            EventType::QueryQueued,
            EventType::QueryRunning,
            EventType::QueryInterrupted
        ]
    );
    let snapshot = snapshot(&mut desk);
    let of_block: Vec<&Query> = snapshot
        .queries
        .iter()
        .filter(|query| query.block_id == block.id)
        .collect();
    assert_eq!(of_block, [&interrupted]);
    assert!(
        snapshot
            .artifacts
            .iter()
            .all(|artifact| artifact.query_id != long.id)
    );
}
