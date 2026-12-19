//! The agent query operation of protocol version 1 against a real
//! `noetaxisd run` over real sockets, issued directly by protocol clients
//! without `noetaxis mcp`: an agent query on SQLite records the same block,
//! query, artifact, Table block and event kinds as a client's query, with
//! the daemon's attribution on the query, on every event of it and in the
//! artifact's provenance; queries sent by a local client and by an enrolled
//! device are attributed to each, with the client label only under the
//! field reported by the client, and both read them alike; a replayed key
//! creates nothing and does not advance the sequence, and the key with
//! another body or another principal is refused as reused; writes and
//! multi-statement texts end `failed` with `read_only` and change nothing;
//! the default policy caps the artifact and sets the statement timeout,
//! lowered by the daemon's own caps; and the refusals of the route, an
//! origin that is no Agent block of the session among them.
//!
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, listening on ports the operating system chose.
//! A slow statement is slow by construction (a count over a recursive
//! sequence in SQLite), and every wait is for a state the daemon reports, an
//! event, a response or an exit, never for a fixed time.

mod daemon_support;

#[path = "daemon_support/queries.rs"]
mod query_support;

#[path = "daemon_support/remote.rs"]
mod remote_support;

mod scratch_support;

use std::fs;
use std::path::{Path, PathBuf};

use noetaxis_daemon::policy::{DEFAULT_MAX_BYTES, DEFAULT_MAX_ROWS, DEFAULT_STATEMENT_TIMEOUT_MS};
use noetaxis_protocol::local;
use noetaxis_protocol::{
    AgentQueryResponse, Artifact, Attribution, ClientLabel, ErrorCode, Event, EventType,
    ExecutionState, Principal, Query, ReportedClient, ShowArtifactResponse, ShowQueryResponse,
    Snapshot,
};
use serde_json::{Value, json};

use daemon_support::{Client, Daemon, Reply, websocket_handshake};
use query_support::{Desk, Follower, assert_same_rows, key, replay};
use remote_support::RemoteDaemon;
use scratch_support::Scratch;

/// The SQLite query over the sample database.
const CUSTOMERS: &str =
    "SELECT \"Customer ID\" AS id, email FROM Customers ORDER BY \"Customer ID\"";

/// Counts a billion rows inside SQLite and returns nothing until it is done:
/// minutes of engine work, finite, well within the default timeout's reach
/// only after the test cancelled it.
const SQLITE_LONG: &str = "WITH RECURSIVE n(x) AS \
     (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 1000000000) SELECT count(*) AS n FROM n";

/// The event types of a query that completes, from its SQL block's creation
/// to its Table block's, in order.
const COMPLETED_TYPES: [EventType; 6] = [
    EventType::BlockCreated,
    EventType::QueryQueued,
    EventType::QueryRunning,
    EventType::QueryCompleted,
    EventType::ArtifactCreated,
    EventType::BlockCreated,
];

/// A fresh directory for one test; its state directory is `state` inside
/// it, which does not exist yet.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-agent-queries", test);
    fs::create_dir(&dir).unwrap();
    dir
}

/// A copy of the SQLite fixture of the core in `dir`, which a daemon must
/// not change.
fn sample_copy(dir: &Path) -> PathBuf {
    let copy = dir.join("sample.db");
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../noetaxis-core/tests/fixtures/sample.db"),
        &copy,
    )
    .unwrap();
    copy
}

fn sqlite_source(desk: &mut Desk, path: &Path) -> String {
    desk.register(&json!({ "name": "shop", "kind": "sqlite", "location": path.to_str().unwrap() }))
}

/// The body of an agent query of `statement` on `source_id`, with the
/// client label `client`, if any.
fn body(source_id: &str, statement: &str, client: Option<(&str, &str)>) -> String {
    let mut body = json!({ "statement": statement, "source_id": source_id });
    if let Some((name, version)) = client {
        body["client"] = json!({ "name": name, "version": version });
    }
    body.to_string()
}

/// Sends the agent query `body` in `session_id` through `client` under
/// `key`.
fn send(client: &mut Client, session_id: &str, key: &str, body: &str) -> Reply {
    client.post(&local::agent_queries_path(session_id), Some(key), body)
}

/// The attribution the daemon records for an agent request of `principal`
/// in the desk's session, with the client label `client`.
fn attribution(desk: &Desk, principal: Principal, client: Option<(&str, &str)>) -> Attribution {
    Attribution {
        kind: "agent".to_owned(),
        principal,
        workspace_id: desk.workspace_id.clone(),
        session_id: desk.session_id.clone(),
        client: client.map(|(name, version)| ReportedClient {
            name: name.to_owned(),
            version: version.to_owned(),
            reported_by: "client".to_owned(),
        }),
    }
}

/// Every event of `events` about the query `query`: its SQL block's, its
/// own, its artifact's and its Table block's.
fn events_of<'a>(events: &'a [Event], query: &Query) -> Vec<&'a Event> {
    let subjects = [
        Some(query.block_id.as_str()),
        Some(query.id.as_str()),
        query.artifact_id.as_deref(),
        query.table_block_id.as_deref(),
    ];
    events
        .iter()
        .filter(|event| subjects.contains(&Some(event.subject_id.as_str())))
        .collect()
}

fn types(events: &[&Event]) -> Vec<EventType> {
    events
        .iter()
        .map(|event| event.event_type.clone())
        .collect()
}

/// The payload of `event` without its `attribution`.
fn unattributed(event: &Event) -> Value {
    let mut payload = event.payload.clone();
    if let Some(object) = payload.as_object_mut() {
        object.remove("attribution");
    }
    payload
}

/// The keys of a payload, sorted.
fn keys(payload: &Value) -> Vec<String> {
    let mut keys: Vec<String> = payload
        .as_object()
        .map(|object| object.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort();
    keys
}

fn snapshot(desk: &mut Desk) -> Snapshot {
    desk.client
        .get(&local::snapshot_path(&desk.workspace_id))
        .json()
}

#[test]
fn an_agent_query_records_what_a_clients_query_records_with_its_attribution_throughout() {
    let dir = scratch("like-a-client");
    let state_dir = dir.join("state");
    let database = sample_copy(&dir);
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "like-a-client");
    let shop = sqlite_source(&mut desk, &database);

    let client_query = desk.run(&shop, CUSTOMERS, &json!({}));
    assert_eq!(client_query.state, ExecutionState::Completed);
    assert_eq!(client_query.attribution, None);

    let label = Some(("claude-code", "2.1.0"));
    let expected = attribution(&desk, Principal::LocalOwner, label);
    let answered: AgentQueryResponse = send(
        &mut desk.client,
        &desk.session_id.clone(),
        &key("agent"),
        &body(&shop, CUSTOMERS, label),
    )
    .json();
    assert_eq!(answered.block.block_type, "sql");
    assert_eq!(
        (answered.block.lifecycle.as_str(), answered.block.version),
        ("queued", 2)
    );
    assert_eq!(answered.block.session_id, desk.session_id);
    assert_eq!(answered.block.config["statement"], CUSTOMERS);
    assert_eq!(answered.block.config["source_id"], shop.as_str());
    assert_eq!(answered.block.config["max_rows"], Value::Null);
    assert_eq!(
        answered.block.config["statement_timeout_ms"],
        DEFAULT_STATEMENT_TIMEOUT_MS
    );
    let queued = &answered.query;
    assert_eq!(queued.state, ExecutionState::Queued);
    assert_eq!(queued.block_id, answered.block.id);
    assert_eq!(queued.engine.as_deref(), Some("sqlite"));
    assert_eq!(
        (queued.max_rows, queued.statement_timeout_ms),
        (None, Some(DEFAULT_STATEMENT_TIMEOUT_MS))
    );
    assert_eq!(queued.attribution.as_ref(), Some(&expected));

    let agent_query = desk.wait_for(&queued.id, ExecutionState::Completed);
    assert_eq!(agent_query.attribution.as_ref(), Some(&expected));
    let artifact = desk.artifact(agent_query.artifact_id.as_deref().unwrap());
    let provenance = artifact.provenance.clone().unwrap();
    assert_eq!(provenance.agent.as_ref(), Some(&expected));
    assert_eq!(provenance.session_id, desk.session_id);
    assert_eq!(provenance.query_id, agent_query.id);
    assert_eq!(provenance.origin_block_id, None);
    assert_eq!(artifact.block_id, agent_query.block_id);
    assert_eq!(
        (artifact.execution.row_cap, artifact.execution.byte_cap),
        (DEFAULT_MAX_ROWS, DEFAULT_MAX_BYTES)
    );
    assert_eq!(
        artifact.execution.statement_timeout_ms,
        Some(DEFAULT_STATEMENT_TIMEOUT_MS)
    );
    let client_artifact = desk.artifact(client_query.artifact_id.as_deref().unwrap());
    let client_provenance = client_artifact.provenance.unwrap();
    assert_eq!(client_provenance.agent, None);
    assert_eq!(client_provenance.query_id, client_query.id);
    assert_eq!(client_provenance.session_id, desk.session_id);

    // The same rows as the client's query, read by pages.
    let (_, agent_rows) = desk.read_all(&artifact.id, 2);
    let (_, client_rows) = desk.read_all(&client_artifact.id, 3);
    assert_same_rows(&agent_rows, &client_rows);
    assert_eq!(artifact.row_count, client_artifact.row_count);

    // The same event kinds, in the same order; the agent's carry the
    // attribution and are otherwise of the same shape, and the client's
    // have no attribution.
    let events = replay(&daemon, &desk.workspace_id, 0);
    let client_events = events_of(&events, &client_query);
    let agent_events = events_of(&events, &agent_query);
    assert_eq!(types(&client_events), COMPLETED_TYPES);
    assert_eq!(types(&agent_events), COMPLETED_TYPES);
    let expected_value = serde_json::to_value(&expected).unwrap();
    for (client_event, agent_event) in client_events.iter().zip(&agent_events) {
        assert!(
            client_event.payload.get("attribution").is_none(),
            "{client_event:?}"
        );
        assert_eq!(
            agent_event.payload["attribution"], expected_value,
            "{agent_event:?}"
        );
        assert_eq!(
            keys(&unattributed(agent_event)),
            keys(&client_event.payload),
            "{agent_event:?}"
        );
    }
    assert_eq!(answered.seq, agent_events[1].seq);
    assert_eq!(
        events
            .iter()
            .filter(|event| event.payload.get("attribution").is_some())
            .count(),
        COMPLETED_TYPES.len()
    );

    // The snapshot holds the attributed query and the provenance of both
    // artifacts.
    let snapshot = snapshot(&mut desk);
    assert_eq!(snapshot.queries, vec![client_query, agent_query.clone()]);
    assert_eq!(
        snapshot
            .artifacts
            .iter()
            .map(|artifact| artifact.provenance.as_ref().unwrap().agent.is_some())
            .collect::<Vec<_>>(),
        [false, true]
    );
    assert_eq!(snapshot.artifacts[1], artifact);

    // Deleting the agent's artifact is the client's change, not the
    // agent's: its event carries no attribution.
    assert_eq!(desk.delete_with(&artifact.id, &key("delete")).status, 200);
    let deleted = replay(&daemon, &desk.workspace_id, snapshot.seq);
    assert_eq!(
        types(&deleted.iter().collect::<Vec<_>>()),
        [EventType::ArtifactDeleted]
    );
    assert!(deleted[0].payload.get("attribution").is_none());

    // The log names the queries by their IDs, never by their statement or
    // the client label.
    let readiness = daemon.readiness().to_owned();
    let stopped = daemon.stop();
    assert_eq!(stopped.stdout, format!("{readiness}\n"));
    assert!(!stopped.stderr.contains("Customer"), "{}", stopped.stderr);
    assert!(
        !stopped.stderr.contains("claude-code"),
        "{}",
        stopped.stderr
    );
}

#[test]
fn agent_queries_of_a_local_client_and_a_device_are_attributed_to_each_and_read_alike_by_both() {
    let dir = scratch("local-and-device");
    let database = sample_copy(&dir);
    let remote = RemoteDaemon::start_with(&dir.join("state"), |_| {});
    let device = remote.enrolled("mobile");
    let mut desk = Desk::open(&remote.daemon, "local-and-device");
    let shop = sqlite_source(&mut desk, &database);
    let after = desk.last_seq();
    let (mut local_events, _) =
        remote_support::Follower::local(&remote.daemon, &desk.workspace_id, after);
    let (mut device_events, subscribed) = remote.follow(&device, &desk.workspace_id, after);
    assert_eq!(subscribed.latest_seq, after);
    assert_eq!(
        remote
            .handshake(
                &local::events_path(&desk.workspace_id),
                Some(&device.authorization())
            )
            .status,
        101
    );
    let mut device_client = remote.connect(Some(&device.authorization()));

    // The local request reports the device's ID as its label: the label
    // stays under the field the client reported and names no principal.
    let local_label = Some((device.id.as_str(), "spoofed"));
    let local_key = key("local-agent");
    let local_body = body(&shop, CUSTOMERS, local_label);
    let local_answer: AgentQueryResponse = send(
        &mut desk.client,
        &desk.session_id.clone(),
        &local_key,
        &local_body,
    )
    .json();
    let device_label = Some(("mobile-agent", "0.3.1"));
    let device_answer: AgentQueryResponse = device_client
        .post(
            &local::agent_queries_path(&desk.session_id),
            Some(&key("device-agent")),
            &body(&shop, CUSTOMERS, device_label),
        )
        .json();
    let local_expected = attribution(&desk, Principal::LocalOwner, local_label);
    let device_expected = attribution(
        &desk,
        Principal::Device {
            device_id: device.id.clone(),
        },
        device_label,
    );
    assert_eq!(
        local_answer.query.attribution.as_ref(),
        Some(&local_expected)
    );
    assert_eq!(
        device_answer.query.attribution.as_ref(),
        Some(&device_expected)
    );

    // The device sends the local request's key and body: its principal is
    // part of the request, so the key is refused as reused.
    let reused = device_client.post(
        &local::agent_queries_path(&desk.session_id),
        Some(&local_key),
        &local_body,
    );
    assert_eq!(reused.error(409).code, ErrorCode::IdempotencyKeyReused);

    let local_query = desk.wait_for(&local_answer.query.id, ExecutionState::Completed);
    let device_query = desk.wait_for(&device_answer.query.id, ExecutionState::Completed);

    // Each reader, the local client and the device, reads both queries and
    // both artifacts with their attributions.
    for (query, expected) in [
        (&local_query, &local_expected),
        (&device_query, &device_expected),
    ] {
        let artifact_id = query.artifact_id.as_deref().unwrap();
        let shown_by_device: ShowQueryResponse =
            device_client.get(&local::query_path(&query.id)).json();
        assert_eq!(shown_by_device.query, *query);
        assert_eq!(desk.show(&query.id), *query);
        let by_device: ShowArtifactResponse =
            device_client.get(&local::artifact_path(artifact_id)).json();
        let by_local = desk.artifact(artifact_id);
        assert_eq!(by_device.artifact, by_local);
        let provenance = by_local.provenance.unwrap();
        assert_eq!(provenance.agent.as_ref(), Some(expected));
        assert_eq!(
            (provenance.session_id.as_str(), provenance.query_id.as_str()),
            (desk.session_id.as_str(), query.id.as_str())
        );
    }
    let device_snapshot: Snapshot = device_client
        .get(&local::snapshot_path(&desk.workspace_id))
        .json();
    assert_eq!(device_snapshot, snapshot(&mut desk));

    // Both streams deliver the same attributed events: six of each query.
    let local_stream: Vec<Event> = (0..12).map(|_| local_events.event()).collect();
    let device_stream: Vec<Event> = (0..12).map(|_| device_events.event()).collect();
    assert_eq!(local_stream, device_stream);
    for (query, expected) in [
        (&local_query, &local_expected),
        (&device_query, &device_expected),
    ] {
        let events = events_of(&local_stream, query);
        assert_eq!(types(&events), COMPLETED_TYPES);
        for event in events {
            assert_eq!(
                event.payload["attribution"],
                serde_json::to_value(expected).unwrap(),
                "{event:?}"
            );
        }
    }
}

#[test]
fn a_replayed_agent_query_creates_nothing_and_its_key_with_another_body_is_refused() {
    let dir = scratch("replay");
    let database = sample_copy(&dir);
    let daemon = Daemon::start(&dir.join("state"));
    let mut desk = Desk::open(&daemon, "replay");
    let shop = sqlite_source(&mut desk, &database);
    let session_id = desk.session_id.clone();
    let agent_key = key("agent");
    let first = send(
        &mut desk.client,
        &session_id,
        &agent_key,
        &body(&shop, CUSTOMERS, None),
    );
    let answered: AgentQueryResponse = first.json();
    desk.wait_for(&answered.query.id, ExecutionState::Completed);
    let before = snapshot(&mut desk);
    let last_seq = desk.last_seq();

    let again = send(
        &mut desk.client,
        &session_id,
        &agent_key,
        &body(&shop, CUSTOMERS, None),
    );
    assert_eq!(
        serde_json::from_str::<Value>(&again.body).unwrap(),
        serde_json::from_str::<Value>(&first.body).unwrap()
    );
    for other in [
        body(&shop, "SELECT 1 AS one", None),
        body(&shop, CUSTOMERS, Some(("claude-code", "2.1.0"))),
    ] {
        let reused = send(&mut desk.client, &session_id, &agent_key, &other);
        assert_eq!(reused.error(409).code, ErrorCode::IdempotencyKeyReused);
    }
    assert_eq!(desk.last_seq(), last_seq);
    assert_eq!(snapshot(&mut desk), before);
    assert_eq!(before.queries.len(), 1);
    assert_eq!(before.artifacts.len(), 1);
    assert_eq!(
        before
            .blocks
            .iter()
            .map(|block| block.block_type.as_str())
            .collect::<Vec<_>>(),
        ["sql", "table"]
    );
}

#[test]
fn agent_writes_and_several_statements_end_failed_read_only_and_change_nothing() {
    let dir = scratch("read-only");
    let state_dir = dir.join("state");
    let database = sample_copy(&dir);
    let before = fs::read(&database).unwrap();
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "read-only");
    let shop = sqlite_source(&mut desk, &database);
    let session_id = desk.session_id.clone();
    let expected = attribution(&desk, Principal::LocalOwner, None);
    let mut refused = Vec::new();
    for statement in [
        "INSERT INTO Customers (\"Customer ID\", email) VALUES (99, 'x@example.com')",
        "UPDATE Customers SET email = 'changed@example.com'",
        "DELETE FROM Customers",
        "CREATE TABLE intruder (x INTEGER)",
        "DROP TABLE Customers",
        "SELECT 1; DELETE FROM Customers",
    ] {
        let answered: AgentQueryResponse = send(
            &mut desk.client,
            &session_id,
            &key("write"),
            &body(&shop, statement, None),
        )
        .json();
        let query = desk.wait_until(&answered.query.id, ExecutionState::is_terminal);
        assert_eq!(query.state, ExecutionState::Failed, "{statement}");
        assert_eq!(
            query.error.as_ref().map(|error| error.code.clone()),
            Some(ErrorCode::ReadOnly),
            "{statement}"
        );
        assert_eq!((&query.artifact_id, &query.table_block_id), (&None, &None));
        assert_eq!(query.started_at, None, "{statement}");
        assert_eq!(query.attribution.as_ref(), Some(&expected));
        refused.push(query);
    }
    assert_eq!(fs::read(&database).unwrap(), before);
    assert!(
        fs::read_dir(state_dir.join("artifacts"))
            .unwrap()
            .next()
            .is_none()
    );
    let events = replay(&daemon, &desk.workspace_id, 0);
    for query in &refused {
        let of_query = events_of(&events, query);
        assert_eq!(
            types(&of_query),
            [
                EventType::BlockCreated,
                EventType::QueryQueued,
                EventType::QueryFailed
            ]
        );
        assert_eq!(of_query[2].payload["error_code"], "read_only");
        for event in of_query {
            assert_eq!(
                event.payload["attribution"],
                serde_json::to_value(&expected).unwrap()
            );
        }
    }
    let snapshot = snapshot(&mut desk);
    assert!(snapshot.artifacts.is_empty());
    assert!(
        snapshot
            .blocks
            .iter()
            .all(|block| block.block_type == "sql")
    );

    // A read that follows runs as usual.
    let answered: AgentQueryResponse = send(
        &mut desk.client,
        &session_id,
        &key("read"),
        &body(&shop, CUSTOMERS, None),
    )
    .json();
    let read = desk.wait_for(&answered.query.id, ExecutionState::Completed);
    assert_eq!(
        desk.artifact(read.artifact_id.as_deref().unwrap())
            .row_count,
        4
    );
}

/// A statement of `rows` rows of 2000 bytes of text each.
fn wide_rows(rows: u64) -> String {
    format!(
        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < {rows}) \
         SELECT x, hex(zeroblob(1000)) AS filler FROM n"
    )
}

/// A statement of `rows` rows of one integer each.
fn narrow_rows(rows: u64) -> String {
    format!(
        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < {rows}) \
         SELECT x FROM n"
    )
}

/// Runs the agent query of `statement` on `source_id` and answers it and
/// its artifact once it completed.
fn agent_run(desk: &mut Desk, source_id: &str, statement: &str) -> (Query, Artifact) {
    let session_id = desk.session_id.clone();
    let answered: AgentQueryResponse = send(
        &mut desk.client,
        &session_id,
        &key("agent"),
        &body(source_id, statement, None),
    )
    .json();
    let query = desk.wait_for(&answered.query.id, ExecutionState::Completed);
    let artifact = desk.artifact(query.artifact_id.as_deref().unwrap());
    (query, artifact)
}

#[test]
fn the_default_policy_caps_rows_and_bytes_and_sets_the_timeout_within_the_daemons_caps() {
    let dir = scratch("default-policy");
    let database = sample_copy(&dir);
    let daemon = Daemon::start(&dir.join("state"));
    let mut desk = Desk::open(&daemon, "default-policy");
    let shop = sqlite_source(&mut desk, &database);

    // Past the row cap: the first rows are kept, truncated, where a client's
    // query of the same statement keeps them all.
    let long = narrow_rows(DEFAULT_MAX_ROWS * 2);
    let (query, artifact) = agent_run(&mut desk, &shop, &long);
    assert_eq!(
        query.statement_timeout_ms,
        Some(DEFAULT_STATEMENT_TIMEOUT_MS)
    );
    assert_eq!(query.max_rows, None);
    assert_eq!(
        (artifact.row_count, artifact.truncated),
        (DEFAULT_MAX_ROWS, true)
    );
    assert_eq!(
        (artifact.execution.row_cap, artifact.execution.byte_cap),
        (DEFAULT_MAX_ROWS, DEFAULT_MAX_BYTES)
    );
    let client = desk.run(&shop, &long, &json!({}));
    let whole = desk.artifact(client.artifact_id.as_deref().unwrap());
    assert_eq!(
        (whole.row_count, whole.truncated),
        (DEFAULT_MAX_ROWS * 2, false)
    );

    // Past the byte cap, within the row cap: the bytes are capped.
    let (_, wide) = agent_run(&mut desk, &shop, &wide_rows(DEFAULT_MAX_ROWS));
    assert!(wide.truncated, "{wide:?}");
    assert!(wide.row_count < DEFAULT_MAX_ROWS, "{wide:?}");
    assert!(wide.byte_size <= DEFAULT_MAX_BYTES, "{wide:?}");

    // The policy's timeout is the query's: the statement is still running
    // well within it when the client cancels it.
    let session_id = desk.session_id.clone();
    let answered: AgentQueryResponse = send(
        &mut desk.client,
        &session_id,
        &key("long"),
        &body(&shop, SQLITE_LONG, None),
    )
    .json();
    desk.wait_for(&answered.query.id, ExecutionState::Running);
    assert_eq!(
        desk.cancel_with(&answered.query.id, &key("cancel")).status,
        200
    );
    let cancelled = desk.wait_for(&answered.query.id, ExecutionState::Cancelled);
    assert_eq!(
        cancelled.statement_timeout_ms,
        Some(DEFAULT_STATEMENT_TIMEOUT_MS)
    );
    let events = replay(&daemon, &desk.workspace_id, 0);
    let ended = events_of(&events, &cancelled);
    assert_eq!(ended.last().unwrap().event_type, EventType::QueryCancelled);
    assert!(ended.last().unwrap().payload.get("attribution").is_some());
}

#[test]
fn the_daemons_lower_caps_bound_an_agent_query_below_the_policy() {
    let dir = scratch("daemon-caps");
    let database = sample_copy(&dir);
    let daemon = Daemon::start_with(&dir.join("state"), |command| {
        command.env("NOETAXIS_ARTIFACT_MAX_ROWS", "5");
    });
    let mut desk = Desk::open(&daemon, "daemon-caps");
    let shop = sqlite_source(&mut desk, &database);
    let (_, artifact) = agent_run(&mut desk, &shop, &narrow_rows(50));
    assert_eq!((artifact.row_count, artifact.truncated), (5, true));
    assert_eq!(
        (artifact.execution.row_cap, artifact.execution.byte_cap),
        (5, DEFAULT_MAX_BYTES)
    );
    let (_, batches) = desk.read_page(&artifact.id, 0, 100);
    assert_eq!(query_support::rows(&batches), 5);
}

#[test]
fn the_agent_query_route_refuses_a_bad_request_and_writes_nothing() {
    let dir = scratch("refusals");
    let database = sample_copy(&dir);
    let daemon = Daemon::start(&dir.join("state"));
    let mut desk = Desk::open(&daemon, "refusals");
    let shop = sqlite_source(&mut desk, &database);
    let mut other = Desk::open(&daemon, "other");
    let foreign = sqlite_source(&mut other, &database);
    // A block of the session that is no Agent block, which an agent query
    // cannot name as its origin.
    let sql_block = desk.sql_block(&shop, CUSTOMERS, &json!({})).id;
    let session_id = desk.session_id.clone();
    let last_seq = desk.last_seq();
    let from_block = |block: &str| {
        let mut request: Value = serde_json::from_str(&body(&shop, CUSTOMERS, None)).unwrap();
        request["agent_block_id"] = json!(block);
        request.to_string()
    };
    let (mut follower, _) = Follower::subscribe(&daemon, &desk.workspace_id, last_seq);
    let too_long = "x".repeat(ClientLabel::MAX_LEN + 1);
    for (reply, status, code) in [
        (
            desk.client.post(
                &local::agent_queries_path(&session_id),
                None,
                &body(&shop, CUSTOMERS, None),
            ),
            400,
            ErrorCode::MissingIdempotencyKey,
        ),
        (
            send(
                &mut desk.client,
                &session_id,
                &key("bad"),
                "{\"statement\": 1}",
            ),
            400,
            ErrorCode::InvalidRequest,
        ),
        (
            send(
                &mut desk.client,
                &session_id,
                &key("empty"),
                &body(&shop, "  ", None),
            ),
            400,
            ErrorCode::InvalidRequest,
        ),
        (
            send(
                &mut desk.client,
                &session_id,
                &key("label"),
                &body(&shop, CUSTOMERS, Some(("", "1"))),
            ),
            400,
            ErrorCode::InvalidRequest,
        ),
        (
            send(
                &mut desk.client,
                &session_id,
                &key("label"),
                &body(&shop, CUSTOMERS, Some((&too_long, "1"))),
            ),
            400,
            ErrorCode::InvalidRequest,
        ),
        (
            send(
                &mut desk.client,
                &session_id,
                &key("label"),
                &body(&shop, CUSTOMERS, Some(("agent\nprincipal: device", "1"))),
            ),
            400,
            ErrorCode::InvalidRequest,
        ),
        (
            send(
                &mut desk.client,
                &session_id,
                &key("foreign"),
                &body(&foreign, CUSTOMERS, None),
            ),
            404,
            ErrorCode::UnknownSource,
        ),
        (
            send(
                &mut desk.client,
                &session_id,
                &key("source"),
                &body("src_nope", CUSTOMERS, None),
            ),
            404,
            ErrorCode::UnknownSource,
        ),
        (
            send(
                &mut desk.client,
                "ses_nope",
                &key("session"),
                &body(&shop, CUSTOMERS, None),
            ),
            404,
            ErrorCode::UnknownSession,
        ),
        (
            send(
                &mut desk.client,
                &session_id,
                &key("origin"),
                &from_block(&sql_block),
            ),
            404,
            ErrorCode::UnknownAgentBlock,
        ),
        (
            send(
                &mut desk.client,
                &session_id,
                &key("origin"),
                &from_block("blk_01jfz8m7r1n5c2h3k4p5q6r7sa"),
            ),
            404,
            ErrorCode::UnknownAgentBlock,
        ),
        (
            send(
                &mut desk.client,
                &session_id,
                &key("origin"),
                &from_block(&session_id),
            ),
            404,
            ErrorCode::UnknownAgentBlock,
        ),
    ] {
        assert_eq!(reply.error(status).code, code, "{}", reply.body);
    }
    let mut stranger = Client::connect(daemon.address(), None);
    for reply in [
        send(
            &mut stranger,
            &session_id,
            &key("stranger"),
            &body(&shop, CUSTOMERS, None),
        ),
        stranger.upgrade(&local::events_path(&desk.workspace_id)),
        websocket_handshake(
            daemon.address(),
            &local::events_path(&desk.workspace_id),
            None,
        ),
    ] {
        assert_eq!(reply.error(401).code, ErrorCode::Unauthenticated);
    }
    assert_eq!(desk.last_seq(), last_seq);

    // A closed session takes no agent query.
    let closed = desk.client.post(
        &local::close_session_path(&session_id),
        Some(&key("close")),
        "",
    );
    assert_eq!(closed.status, 200);
    assert_eq!(follower.event().event_type, EventType::SessionClosed);
    let refused = send(
        &mut desk.client,
        &session_id,
        &key("closed"),
        &body(&shop, CUSTOMERS, None),
    );
    assert_eq!(refused.error(409).code, ErrorCode::SessionClosed);
    assert_eq!(desk.last_seq(), last_seq + 1);
}
