//! The sources of a workspace over protocol version 1 against a real
//! `noetaxisd run` over real sockets: registering each local kind with its
//! `source.registered` event on the stream and in replay, refused
//! registrations that change nothing, a retried key, listing, showing and
//! removing with the graph file deleted, sources in the snapshot, discovery
//! into one graph per source with a retried key and a restart, and the sweep
//! of what removed sources left behind.
//! The PostgreSQL sources are covered by `tests/sources_postgres.rs`; here a
//! PostgreSQL URL is only refused as unreachable.
//!
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, listening on a port the operating system chose, so
//! test binaries and copies of them run side by side; no fixed sleep gates an
//! assertion (see `daemon_support`).
//! The fixtures are read in place by absolute path, and their bytes are
//! compared before and after.

mod daemon_support;
mod scratch_support;

use std::collections::BTreeSet;
use std::fs;
use std::net::TcpStream;
use std::path::{Path, PathBuf};

use noetaxis_daemon::id::SourceId;
use noetaxis_protocol::local::{self, AUTHORIZATION_HEADER, WORKSPACES_PATH, bearer};
use noetaxis_protocol::{
    CreateWorkspaceResponse, DiscoverSourceResponse, ErrorCode, Event, EventType,
    ListSourcesResponse, RegisterSourceResponse, RemoveSourceResponse, ServerMessage,
    ShowSourceResponse, ShowWorkspaceResponse, Snapshot, SourceGraph, Subscribed,
};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{self, Message, WebSocket};

use daemon_support::{Client, DEADLINE, Daemon, Reply, websocket_handshake};
use scratch_support::Scratch;

/// A fresh directory for one test; its state directory is `state` inside
/// it, which does not exist yet.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-sources", test);
    fs::create_dir(&dir).unwrap();
    dir
}

/// The absolute, canonical path of a fixture of the core.
fn core_fixture(name: &str) -> String {
    canonical(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../noetaxis-core/tests/fixtures")
            .join(name),
    )
}

/// The absolute, canonical path of the CSV fixtures of the oracle:
/// `users.csv`, `payments.csv` and `events.csv`.
fn csv_dir() -> String {
    canonical(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/data"))
}

fn canonical(path: &Path) -> String {
    fs::canonicalize(path).unwrap().to_str().unwrap().to_owned()
}

/// The bytes of every file of `paths`, files of directories included, by
/// path.
fn contents(paths: &[&str]) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    for path in paths {
        let path = Path::new(path);
        if path.is_dir() {
            let mut entries: Vec<PathBuf> = fs::read_dir(path)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            entries.sort();
            for entry in entries {
                files.push((entry.clone(), fs::read(&entry).unwrap()));
            }
        } else {
            files.push((path.to_path_buf(), fs::read(path).unwrap()));
        }
    }
    files
}

fn create_workspace(client: &mut Client, key: &str, name: &str) -> String {
    let created: CreateWorkspaceResponse = client
        .post(
            WORKSPACES_PATH,
            Some(key),
            &json!({ "name": name }).to_string(),
        )
        .json();
    created.workspace.id
}

fn register(client: &mut Client, workspace_id: &str, key: &str, body: &Value) -> Reply {
    client.post(
        &local::sources_path(workspace_id),
        Some(key),
        &body.to_string(),
    )
}

fn registered(
    client: &mut Client,
    workspace_id: &str,
    key: &str,
    body: &Value,
) -> RegisterSourceResponse {
    register(client, workspace_id, key, body).json()
}

fn discover(client: &mut Client, source_id: &str, key: &str) -> Reply {
    client.post(&local::discover_source_path(source_id), Some(key), "{}")
}

fn show(client: &mut Client, source_id: &str) -> ShowSourceResponse {
    client.get(&local::source_path(source_id)).json()
}

fn list(client: &mut Client, workspace_id: &str) -> ListSourcesResponse {
    client.get(&local::sources_path(workspace_id)).json()
}

fn last_seq(client: &mut Client, workspace_id: &str) -> u64 {
    let shown: ShowWorkspaceResponse = client.get(&local::workspace_path(workspace_id)).json();
    shown.workspace.last_seq
}

/// The graph a show answers, which must exist.
fn graph(client: &mut Client, source_id: &str) -> SourceGraph {
    show(client, source_id)
        .graph
        .unwrap_or_else(|| panic!("source {source_id} has no graph"))
}

fn table_names(graph: &SourceGraph) -> BTreeSet<String> {
    graph
        .tables
        .iter()
        .map(|table| table.name.clone())
        .collect()
}

fn relationship_keys(graph: &SourceGraph) -> BTreeSet<String> {
    graph
        .relationships
        .iter()
        .map(|relationship| relationship.key.clone())
        .collect()
}

/// The names of the entries of `dir`, none when it does not exist.
fn entries(dir: &Path) -> Vec<String> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = read
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// One event stream, a blocking WebSocket client whose reads wait at most
/// [`DEADLINE`].
struct Follower {
    socket: WebSocket<TcpStream>,
}

impl Follower {
    /// Subscribes to the event stream of `workspace_id` after the cursor
    /// `after`.
    fn subscribe(daemon: &Daemon, workspace_id: &str, after: u64) -> (Self, Subscribed) {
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
        let mut follower = Self { socket };
        follower
            .socket
            .send(Message::text(
                json!({ "type": "subscribe", "versions": [1], "after": after }).to_string(),
            ))
            .unwrap();
        match follower.message() {
            ServerMessage::Subscribed(subscribed) => (follower, subscribed),
            other => panic!("expected subscribed, got {other:?}"),
        }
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

    fn event(&mut self) -> Event {
        match self.message() {
            ServerMessage::Event(frame) => frame.event,
            other => panic!("expected an event, got {other:?}"),
        }
    }
}

/// Every event of `workspace_id`, replayed from the start.
fn replay(daemon: &Daemon, workspace_id: &str) -> Vec<Event> {
    let (mut follower, subscribed) = Follower::subscribe(daemon, workspace_id, 0);
    (0..subscribed.latest_seq)
        .map(|_| follower.event())
        .collect()
}

/// The registration body of each local kind on its fixture.
fn local_sources() -> Vec<(&'static str, &'static str, String)> {
    vec![
        ("shop", "sqlite", core_fixture("sample.db")),
        ("warehouse", "duckdb", core_fixture("warehouse.duckdb")),
        ("activity", "csv", csv_dir()),
        ("orders", "parquet", core_fixture("orders.parquet")),
        ("catalog", "json", core_fixture("products.json")),
    ]
}

#[test]
fn each_local_kind_registers_with_one_event_on_the_stream_and_in_replay() {
    let dir = scratch("register-local-kinds");
    let state_dir = dir.join("state");
    let sources = local_sources();
    let locations: Vec<&str> = sources
        .iter()
        .map(|(_, _, location)| location.as_str())
        .collect();
    let before = contents(&locations);
    let daemon = Daemon::start(&state_dir);
    let mut client = daemon.client();
    let workspace_id = create_workspace(&mut client, "workspace", "sources");
    let (mut follower, subscribed) = Follower::subscribe(&daemon, &workspace_id, 1);
    assert_eq!(subscribed.latest_seq, 1);

    let mut ids = Vec::new();
    for (index, (name, kind, location)) in sources.iter().enumerate() {
        let seq = 2 + index as u64;
        let answer = registered(
            &mut client,
            &workspace_id,
            &format!("register-{name}"),
            &json!({ "name": name, "kind": kind, "location": location }),
        );
        let source = &answer.source;
        assert!(source.id.starts_with("src_"), "{}", source.id);
        SourceId::parse(&source.id).unwrap();
        assert_eq!(source.workspace_id, workspace_id);
        assert_eq!(source.name, *name);
        assert_eq!(source.kind, *kind);
        assert_eq!(source.location, *location);
        assert_eq!(source.credential, None);
        assert_eq!(answer.seq, seq);
        assert_eq!(last_seq(&mut client, &workspace_id), seq);

        let event = follower.event();
        assert_eq!(event.seq, seq);
        assert_eq!(event.event_type, EventType::SourceRegistered);
        assert_eq!(event.subject_id, source.id);
        assert_eq!(event.payload, json!({ "name": name, "kind": kind }));
        ids.push(source.id.clone());
    }

    let listed = list(&mut client, &workspace_id);
    let listed_ids: Vec<&str> = listed
        .sources
        .iter()
        .map(|source| source.id.as_str())
        .collect();
    assert_eq!(listed_ids, ids);
    let events = replay(&daemon, &workspace_id);
    assert_eq!(events.len(), 1 + sources.len());
    for (event, id) in events[1..].iter().zip(&ids) {
        assert_eq!(event.event_type, EventType::SourceRegistered);
        assert_eq!(&event.subject_id, id);
    }
    drop(follower);
    drop(daemon);
    assert_eq!(contents(&locations), before);
}

#[test]
fn refused_registrations_leave_no_source_no_event_and_no_secret() {
    let dir = scratch("refused-registrations");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut client = daemon.client();
    let workspace_id = create_workspace(&mut client, "workspace", "refusals");
    let kept = registered(
        &mut client,
        &workspace_id,
        "kept",
        &json!({ "name": "shop", "kind": "sqlite", "location": core_fixture("sample.db") }),
    );
    let sources_before = list(&mut client, &workspace_id);
    let seq_before = last_seq(&mut client, &workspace_id);
    assert_eq!(seq_before, kept.seq);
    let missing = dir.join("missing.db");
    let password = "sources-test-pw-7c1e";

    let cases = [
        (
            "missing file",
            json!({ "name": "missing", "kind": "sqlite", "location": missing }),
            422,
            ErrorCode::SourceUnavailable,
        ),
        (
            "missing directory",
            json!({ "name": "gone", "kind": "csv", "location": dir.join("no-such-dir") }),
            422,
            ErrorCode::SourceUnavailable,
        ),
        (
            "relative path",
            json!({ "name": "relative", "kind": "sqlite", "location": "fixtures/sample.db" }),
            400,
            ErrorCode::InvalidRequest,
        ),
        (
            "unsupported kind",
            json!({ "name": "other", "kind": "mysql", "location": "/srv/mysql" }),
            400,
            ErrorCode::UnsupportedSourceKind,
        ),
        (
            "duplicate name",
            json!({ "name": "shop", "kind": "csv", "location": csv_dir() }),
            409,
            ErrorCode::SourceNameTaken,
        ),
        (
            "unreachable server",
            json!({
                "name": "nothing",
                "kind": "postgres",
                "location": format!("postgres://reader:{password}@127.0.0.1:1/nothing?sslmode=disable"),
            }),
            422,
            ErrorCode::SourceUnavailable,
        ),
        (
            "unreachable server with a password credential",
            json!({
                "name": "nothing",
                "kind": "postgres",
                "location": "postgres://reader@127.0.0.1:1/nothing?sslmode=disable",
                "credential": { "type": "password", "value": password },
            }),
            422,
            ErrorCode::SourceUnavailable,
        ),
    ];
    for (what, body, status, code) in cases {
        let error = register(
            &mut client,
            &workspace_id,
            &format!("refused-{}", what.replace(' ', "-")),
            &body,
        )
        .error(status);
        assert_eq!(error.code, code, "{what}: {error:?}");
        assert!(
            !error.message.contains(password),
            "{what}: {}",
            error.message
        );
        // A refusal never echoes a connection string or its user name.
        assert!(
            !error.message.contains("://") && !error.message.contains("reader@"),
            "{what}: {}",
            error.message
        );
        assert_eq!(list(&mut client, &workspace_id), sources_before, "{what}");
        assert_eq!(last_seq(&mut client, &workspace_id), seq_before, "{what}");
        assert_eq!(
            entries(&state_dir.join("secrets")),
            Vec::<String>::new(),
            "{what}"
        );
    }
    let unreachable = register(
        &mut client,
        &workspace_id,
        "refused-unreachable-again",
        &json!({ "name": "nothing", "kind": "postgres", "location": "postgres://127.0.0.1:1/nothing" }),
    )
    .error(422);
    assert_eq!(unreachable.code, ErrorCode::SourceUnavailable);
    assert!(
        unreachable.message.contains("nothing"),
        "{}",
        unreachable.message
    );
    assert!(
        !unreachable.message.contains("://"),
        "{}",
        unreachable.message
    );

    let unknown = register(
        &mut client,
        "ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
        "refused-unknown-workspace",
        &json!({ "name": "shop", "kind": "sqlite", "location": core_fixture("sample.db") }),
    )
    .error(404);
    assert_eq!(unknown.code, ErrorCode::UnknownWorkspace);

    let keyless = client
        .post(
            &local::sources_path(&workspace_id),
            None,
            &json!({ "name": "keyless", "kind": "sqlite", "location": core_fixture("sample.db") })
                .to_string(),
        )
        .error(400);
    assert_eq!(keyless.code, ErrorCode::MissingIdempotencyKey);

    assert_eq!(list(&mut client, &workspace_id), sources_before);
    assert_eq!(last_seq(&mut client, &workspace_id), seq_before);
    assert_eq!(replay(&daemon, &workspace_id).len() as u64, seq_before);
    assert_eq!(entries(&state_dir.join("secrets")), Vec::<String>::new());
    let readiness = daemon.readiness().to_owned();
    let stopped = daemon.stop();
    // The refusals reach stdout and stderr in no form: stdout holds the
    // readiness line alone, and a quiet run at the default level writes
    // nothing on stderr.
    assert_eq!(stopped.stdout, format!("{readiness}\n"));
    assert_eq!(stopped.stderr, "");
}

#[test]
fn a_retried_registration_key_answers_the_first_response_with_one_event() {
    let dir = scratch("retried-registration");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut client = daemon.client();
    let workspace_id = create_workspace(&mut client, "workspace", "retries");
    let body = json!({ "name": "activity", "kind": "csv", "location": csv_dir() });
    let first = register(&mut client, &workspace_id, "register", &body);
    let first_answer: RegisterSourceResponse = first.json();
    let mut other = daemon.client();
    let second = register(&mut other, &workspace_id, "register", &body);
    assert_eq!(second, first);
    assert_eq!(list(&mut client, &workspace_id).sources.len(), 1);
    assert_eq!(last_seq(&mut client, &workspace_id), first_answer.seq);

    let reused = register(
        &mut client,
        &workspace_id,
        "register",
        &json!({ "name": "other", "kind": "csv", "location": csv_dir() }),
    )
    .error(409);
    assert_eq!(reused.code, ErrorCode::IdempotencyKeyReused);
    let events = replay(&daemon, &workspace_id);
    let registrations: Vec<&Event> = events
        .iter()
        .filter(|event| event.event_type == EventType::SourceRegistered)
        .collect();
    assert_eq!(registrations.len(), 1);
    assert_eq!(registrations[0].subject_id, first_answer.source.id);
}

#[test]
fn a_source_is_listed_shown_and_removed_with_its_event_and_its_graph_file() {
    let dir = scratch("list-show-remove");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut client = daemon.client();
    let workspace_id = create_workspace(&mut client, "workspace", "lifecycle");
    let first = registered(
        &mut client,
        &workspace_id,
        "register",
        &json!({ "name": "activity", "kind": "csv", "location": csv_dir() }),
    );
    let source_id = first.source.id.clone();

    let listed = list(&mut client, &workspace_id);
    assert_eq!(listed.sources, vec![first.source.clone()]);
    let shown = show(&mut client, &source_id);
    assert_eq!(shown.source, first.source);
    assert_eq!(shown.graph, None);

    let discovered: DiscoverSourceResponse = discover(&mut client, &source_id, "discover").json();
    assert_eq!(discovered.revision, 1);
    let graph_file = state_dir
        .join("graphs")
        .join(format!("{source_id}.sqlite3"));
    assert!(graph_file.is_file());
    assert!(show(&mut client, &source_id).graph.is_some());

    let (mut follower, _) = Follower::subscribe(&daemon, &workspace_id, discovered.seq);
    let removed: RemoveSourceResponse = client
        .post(&local::remove_source_path(&source_id), Some("remove"), "")
        .json();
    assert_eq!(removed.source, first.source);
    assert_eq!(removed.seq, discovered.seq + 1);
    let event = follower.event();
    assert_eq!(event.seq, removed.seq);
    assert_eq!(event.event_type, EventType::SourceRemoved);
    assert_eq!(event.subject_id, source_id);
    assert_eq!(event.payload, json!({ "name": "activity", "kind": "csv" }));

    assert!(list(&mut client, &workspace_id).sources.is_empty());
    let unknown = client.get(&local::source_path(&source_id)).error(404);
    assert_eq!(unknown.code, ErrorCode::UnknownSource);
    let graphs: Vec<String> = entries(&state_dir.join("graphs"))
        .into_iter()
        .filter(|name| name.starts_with(&source_id))
        .collect();
    assert_eq!(graphs, Vec::<String>::new());

    let retried: RemoveSourceResponse = client
        .post(&local::remove_source_path(&source_id), Some("remove"), "")
        .json();
    assert_eq!(retried, removed);
    for (path, body) in [
        (local::remove_source_path(&source_id), ""),
        (local::discover_source_path(&source_id), "{}"),
    ] {
        let again = client
            .post(&path, Some(&format!("again-{path}")), body)
            .error(404);
        assert_eq!(again.code, ErrorCode::UnknownSource, "{path}");
    }
    assert_eq!(last_seq(&mut client, &workspace_id), removed.seq);

    // The name is free again.
    let again = registered(
        &mut client,
        &workspace_id,
        "register-again",
        &json!({ "name": "activity", "kind": "csv", "location": csv_dir() }),
    );
    assert_ne!(again.source.id, source_id);
}

#[test]
fn the_snapshot_lists_sources_as_of_its_seq_and_a_later_registration_follows_it() {
    let dir = scratch("snapshot");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut client = daemon.client();
    let workspace_id = create_workspace(&mut client, "workspace", "snapshot");
    let first = registered(
        &mut client,
        &workspace_id,
        "first",
        &json!({ "name": "shop", "kind": "sqlite", "location": core_fixture("sample.db") }),
    );
    let snapshot: Snapshot = client.get(&local::snapshot_path(&workspace_id)).json();
    assert_eq!(snapshot.seq, first.seq);
    assert_eq!(snapshot.sources, vec![first.source.clone()]);

    let (mut follower, subscribed) = Follower::subscribe(&daemon, &workspace_id, snapshot.seq);
    assert_eq!(subscribed.latest_seq, snapshot.seq);
    let later = registered(
        &mut client,
        &workspace_id,
        "later",
        &json!({ "name": "activity", "kind": "csv", "location": csv_dir() }),
    );
    let event = follower.event();
    assert!(event.seq > snapshot.seq);
    assert_eq!(event.seq, later.seq);
    assert_eq!(event.event_type, EventType::SourceRegistered);
    assert_eq!(event.subject_id, later.source.id);

    let newer: Snapshot = client.get(&local::snapshot_path(&workspace_id)).json();
    assert_eq!(newer.seq, later.seq);
    assert_eq!(newer.sources, vec![first.source, later.source]);
}

#[test]
fn discovery_keeps_one_graph_per_source_records_once_per_key_and_survives_a_restart() {
    let dir = scratch("discovery");
    let state_dir = dir.join("state");
    let fixtures = [csv_dir(), core_fixture("sample.db")];
    let fixture_paths: Vec<&str> = fixtures.iter().map(String::as_str).collect();
    let before = contents(&fixture_paths);
    let daemon = Daemon::start(&state_dir);
    let mut client = daemon.client();
    let workspace_id = create_workspace(&mut client, "workspace", "discovery");
    let activity = registered(
        &mut client,
        &workspace_id,
        "register-activity",
        &json!({ "name": "activity", "kind": "csv", "location": csv_dir() }),
    )
    .source;
    let shop = registered(
        &mut client,
        &workspace_id,
        "register-shop",
        &json!({ "name": "shop", "kind": "sqlite", "location": core_fixture("sample.db") }),
    )
    .source;

    let (mut follower, _) = Follower::subscribe(&daemon, &workspace_id, 3);
    let first_reply = discover(&mut client, &activity.id, "discover-activity");
    let first: DiscoverSourceResponse = first_reply.json();
    assert_eq!(first.source_id, activity.id);
    assert_eq!(first.revision, 1);
    assert_eq!(first.tables, 3);
    assert!(first.relationships >= 2, "{first:?}");
    assert_eq!(first.seq, 4);
    let event = follower.event();
    assert_eq!(event.seq, first.seq);
    assert_eq!(event.event_type, EventType::SourceDiscovered);
    assert_eq!(event.subject_id, activity.id);
    assert_eq!(
        event.payload,
        json!({ "revision": 1, "tables": 3, "relationships": first.relationships })
    );

    let activity_graph = graph(&mut client, &activity.id);
    assert_eq!(activity_graph.revision, 1);
    assert_eq!(
        table_names(&activity_graph),
        BTreeSet::from([
            "events".to_owned(),
            "payments".to_owned(),
            "users".to_owned()
        ])
    );
    let keys = relationship_keys(&activity_graph);
    for key in ["payments.user_id->users.id", "events.user_id->users.id"] {
        assert!(keys.contains(key), "{key} is not in {keys:?}");
    }
    assert_eq!(
        activity_graph.relationships.len() as u64,
        first.relationships
    );
    let payments = activity_graph
        .relationships
        .iter()
        .find(|relationship| relationship.key == "payments.user_id->users.id")
        .unwrap();
    assert_eq!(payments.from.table, "payments");
    assert_eq!(payments.from.column, "user_id");
    assert_eq!(payments.to.table, "users");
    assert_eq!(payments.to.column, "id");
    assert_eq!(payments.kind, "inferred");

    // A retried key answers the first response and records no revision.
    let retried = discover(&mut client, &activity.id, "discover-activity");
    assert_eq!(retried, first_reply);
    assert_eq!(graph(&mut client, &activity.id).revision, 1);
    assert_eq!(last_seq(&mut client, &workspace_id), first.seq);

    // Another source of the workspace has a graph of its own.
    let shop_first: DiscoverSourceResponse =
        discover(&mut client, &shop.id, "discover-shop").json();
    assert_eq!(shop_first.revision, 1);
    let shop_graph = graph(&mut client, &shop.id);
    assert!(!shop_graph.tables.is_empty());
    assert!(
        table_names(&shop_graph).is_disjoint(&table_names(&activity_graph)),
        "{shop_graph:?}"
    );
    assert_eq!(graph(&mut client, &activity.id), activity_graph);
    let mut graph_files = entries(&state_dir.join("graphs"));
    graph_files.retain(|name| name.ends_with(".sqlite3"));
    let mut expected = vec![
        format!("{}.sqlite3", activity.id),
        format!("{}.sqlite3", shop.id),
    ];
    expected.sort();
    assert_eq!(graph_files, expected);

    // A new key records the next revision.
    let second: DiscoverSourceResponse =
        discover(&mut client, &activity.id, "discover-activity-again").json();
    assert_eq!(second.revision, 2);
    let activity_graph = graph(&mut client, &activity.id);
    assert_eq!(activity_graph.revision, 2);
    assert_eq!(relationship_keys(&activity_graph), keys);
    drop(follower);
    drop(client);
    daemon.stop();

    let daemon = Daemon::start(&state_dir);
    let mut client = daemon.client();
    assert_eq!(graph(&mut client, &activity.id), activity_graph);
    assert_eq!(graph(&mut client, &shop.id), shop_graph);
    let after_restart: DiscoverSourceResponse =
        discover(&mut client, &shop.id, "discover-shop-after-restart").json();
    assert_eq!(after_restart.revision, 2);
    assert_eq!(
        relationship_keys(&graph(&mut client, &shop.id)),
        relationship_keys(&shop_graph)
    );
    drop(client);
    drop(daemon);
    assert_eq!(contents(&fixture_paths), before);
}

#[test]
fn source_requests_and_their_event_stream_need_the_local_token() {
    let dir = scratch("authentication");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut client = daemon.client();
    let workspace_id = create_workspace(&mut client, "workspace", "guarded");
    let source = registered(
        &mut client,
        &workspace_id,
        "register",
        &json!({ "name": "shop", "kind": "sqlite", "location": core_fixture("sample.db") }),
    )
    .source;
    let seq = last_seq(&mut client, &workspace_id);

    let mut stranger = Client::connect(daemon.address(), None);
    let body = json!({ "name": "other", "kind": "csv", "location": csv_dir() }).to_string();
    for reply in [
        stranger.get(&local::sources_path(&workspace_id)),
        stranger.post(
            &local::sources_path(&workspace_id),
            Some("stranger-register"),
            &body,
        ),
        stranger.get(&local::source_path(&source.id)),
        stranger.post(
            &local::discover_source_path(&source.id),
            Some("stranger-discover"),
            "{}",
        ),
        stranger.post(
            &local::remove_source_path(&source.id),
            Some("stranger-remove"),
            "",
        ),
        stranger.upgrade(&local::events_path(&workspace_id)),
        websocket_handshake(daemon.address(), &local::events_path(&workspace_id), None),
    ] {
        assert_eq!(reply.error(401).code, ErrorCode::Unauthenticated);
    }
    assert_eq!(
        list(&mut client, &workspace_id).sources,
        vec![source.clone()]
    );
    assert_eq!(show(&mut client, &source.id).graph, None);
    assert_eq!(last_seq(&mut client, &workspace_id), seq);
}

#[test]
fn a_discovery_that_cannot_open_its_source_records_nothing() {
    let dir = scratch("discovery-unavailable");
    let state_dir = dir.join("state");
    let data = dir.join("data");
    fs::create_dir(&data).unwrap();
    for name in ["users.csv", "payments.csv"] {
        fs::copy(Path::new(&csv_dir()).join(name), data.join(name)).unwrap();
    }
    let daemon = Daemon::start(&state_dir);
    let mut client = daemon.client();
    let workspace_id = create_workspace(&mut client, "workspace", "vanishing");
    let source = registered(
        &mut client,
        &workspace_id,
        "register",
        &json!({ "name": "copied", "kind": "csv", "location": canonical(&data) }),
    )
    .source;
    let seq = last_seq(&mut client, &workspace_id);
    fs::remove_dir_all(&data).unwrap();

    let error = discover(&mut client, &source.id, "discover").error(422);
    assert_eq!(error.code, ErrorCode::SourceUnavailable);
    assert!(error.message.contains("copied"), "{}", error.message);
    assert_eq!(last_seq(&mut client, &workspace_id), seq);
    assert_eq!(show(&mut client, &source.id).graph, None);
}

#[test]
fn a_starting_daemon_deletes_the_graph_files_and_stored_secrets_of_sources_that_are_gone() {
    let dir = scratch("sweep");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut client = daemon.client();
    let workspace_id = create_workspace(&mut client, "workspace", "sweep");
    let kept = registered(
        &mut client,
        &workspace_id,
        "register",
        &json!({ "name": "activity", "kind": "csv", "location": csv_dir() }),
    )
    .source;
    let _: DiscoverSourceResponse = discover(&mut client, &kept.id, "discover").json();
    drop(client);
    daemon.stop();

    let graphs = state_dir.join("graphs");
    let secrets = state_dir.join("secrets");
    let gone = SourceId::mint().unwrap();
    for suffix in ["", "-wal", "-shm"] {
        fs::write(graphs.join(format!("{gone}.sqlite3{suffix}")), b"left over").unwrap();
    }
    fs::write(graphs.join("notes.txt"), b"not a graph").unwrap();
    fs::write(secrets.join("pw_leftover"), b"left over").unwrap();
    fs::write(secrets.join("unrelated"), b"not the daemon's").unwrap();

    let daemon = Daemon::start(&state_dir);
    let mut expected = vec![format!("{}.sqlite3", kept.id), "notes.txt".to_owned()];
    expected.sort();
    // The kept graph may have sidecars of its own.
    let remaining: Vec<String> = entries(&graphs)
        .into_iter()
        .filter(|name| !name.starts_with(kept.id.as_str()) || name.ends_with(".sqlite3"))
        .collect();
    assert_eq!(remaining, expected);
    assert_eq!(entries(&secrets), vec!["unrelated".to_owned()]);
    let mut client = daemon.client();
    assert!(show(&mut client, &kept.id).graph.is_some());
}
