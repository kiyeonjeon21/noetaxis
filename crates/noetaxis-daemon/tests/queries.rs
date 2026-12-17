//! SQL blocks and their queries over protocol version 1 against a real
//! `noetaxisd run` over real sockets: a DuckDB query over the CSV fixtures
//! and an SQLite query that complete with an artifact, a Table block and the
//! full metadata; the events of a query on the stream and in replay; write
//! statements refused as read-only; a query refused before its statement
//! runs (a write on SQLite or on a DuckDB-routed file, a source file removed
//! after registration) going from `queued` to `failed` with no `running`
//! state; the block's row limit and statement timeout, which fail a query
//! that ran; cancelling a running query on SQLite and on DuckDB; cancelling a
//! query that already ended; a query that waits on the per-source limit; an
//! SQL block whose older query is cancelled behind a newer one following the
//! newer one; retried idempotency keys; the refusals of the new routes; and
//! sources retargeted into the daemon's state directory after their
//! registration, refused by discovery and failing their query.
//! The PostgreSQL queries are covered by `tests/queries_postgres.rs`, the
//! pages, caps and quota by `tests/artifacts.rs`.
//!
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, listening on a port the operating system chose, so
//! test binaries and copies of them run side by side.
//! A slow statement is slow by construction (a count over a recursive
//! sequence of a billion rows in SQLite, a cross join of a million by a
//! million rows in DuckDB), and every wait is for a state the daemon
//! reports, never for a fixed time (see `query_support`).

mod daemon_support;

#[path = "daemon_support/queries.rs"]
mod query_support;

mod scratch_support;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

use noetaxis_core::duckdb::DuckDbConnector;
use noetaxis_core::sqlite::SqliteConnector;
use noetaxis_core::{Connection, Connector, QueryOptions, RecordBatch, SourceConfig, SourceKind};
use noetaxis_protocol::local::{self, ARROW_FILE_CONTENT_TYPE};
use noetaxis_protocol::{
    ArtifactSource, CancelQueryResponse, CreateSqlBlockResponse, DeleteArtifactResponse, ErrorCode,
    Event, EventType, ExecuteBlockResponse, ExecutionState, Query, ShowSourceResponse, Snapshot,
};
use serde_json::json;

use daemon_support::{Client, DEADLINE, Daemon, websocket_handshake};
use query_support::{Desk, Follower, assert_same_rows, key, replay, rows};
use scratch_support::Scratch;

/// Counts a billion rows inside SQLite and returns nothing until it is done:
/// minutes of engine work, finite.
const SQLITE_LONG: &str = "WITH RECURSIVE n(x) AS \
     (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 1000000000) SELECT count(*) AS n FROM n";

/// A cross join of 10^6 by 10^6 rows summed inside DuckDB: far longer than
/// any test waits, finite.
const DUCKDB_LONG: &str =
    "SELECT sum(a.i * b.i) AS total FROM range(1000000) a(i), range(1000000) b(i)";

/// The DuckDB query over the CSV fixtures.
const PAYMENTS: &str =
    "SELECT user_id, sum(amount) AS total FROM payments GROUP BY user_id ORDER BY user_id";

/// The SQLite query over the sample database.
const CUSTOMERS: &str =
    "SELECT \"Customer ID\" AS id, email FROM Customers ORDER BY \"Customer ID\"";

/// The default caps of `noetaxisd run`.
const DEFAULT_ROW_CAP: u64 = 10_000_000;
const DEFAULT_BYTE_CAP: u64 = 1 << 30;

/// A fresh directory for one test; its state directory is `state` inside
/// it, which does not exist yet.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-queries", test);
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

/// The absolute, canonical path of the CSV fixtures of the oracle.
fn csv_dir() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/data")).unwrap()
}

/// A copy of the SQLite fixture in `dir`, which a test may hand to a daemon
/// that must not change it.
fn sample_copy(dir: &Path) -> PathBuf {
    let copy = dir.join("sample.db");
    fs::copy(sample_db(), &copy).unwrap();
    copy
}

fn path_text(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn sqlite_source(desk: &mut Desk, name: &str, path: &Path) -> String {
    desk.register(&json!({ "name": name, "kind": "sqlite", "location": path_text(path) }))
}

fn csv_source(desk: &mut Desk, name: &str) -> String {
    desk.register(&json!({ "name": name, "kind": "csv", "location": path_text(&csv_dir()) }))
}

/// The rows `sql` reads from `configs` on SQLite, straight from the core.
fn sqlite_direct(configs: Vec<SourceConfig>, sql: &str) -> Vec<RecordBatch> {
    let mut connection = SqliteConnector::from_configs(configs)
        .unwrap()
        .connect()
        .unwrap();
    collect(&mut connection, sql)
}

/// The rows `sql` reads from `configs` on DuckDB, straight from the core.
fn duckdb_direct(configs: Vec<SourceConfig>, sql: &str) -> Vec<RecordBatch> {
    let mut connection = DuckDbConnector::from_configs(configs)
        .unwrap()
        .connect()
        .unwrap();
    collect(&mut connection, sql)
}

fn collect(connection: &mut impl Connection, sql: &str) -> Vec<RecordBatch> {
    connection
        .execute(sql, &QueryOptions::default())
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// The CSV fixtures as the daemon opens a `csv` source named `name`: one
/// file configuration per file, in the order of their names.
fn csv_configs(name: &str) -> Vec<SourceConfig> {
    let mut files: Vec<PathBuf> = fs::read_dir(csv_dir())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "csv"))
        .collect();
    files.sort();
    files
        .iter()
        .map(|file| SourceConfig::new(name, SourceKind::File, path_text(file)).unwrap())
        .collect()
}

/// The names of the entries of `dir`, sorted; none when it does not exist.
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

/// Waits until the artifact directory of `state_dir` holds exactly the
/// files `expected`, as a driver removes a partial file once its execution
/// ended.
fn wait_for_artifact_files(state_dir: &Path, expected: &[String]) {
    let started = Instant::now();
    let dir = state_dir.join("artifacts");
    loop {
        let found = entries(&dir);
        if found == expected {
            return;
        }
        assert!(
            started.elapsed() < DEADLINE,
            "the artifact directory holds {found:?}, not {expected:?}"
        );
        std::thread::sleep(query_support::POLL_INTERVAL);
    }
}

/// The artifact file of the query `query_id`.
fn artifact_file(query_id: &str) -> String {
    format!("{query_id}.arrow")
}

fn snapshot(desk: &mut Desk) -> Snapshot {
    let path = local::snapshot_path(&desk.workspace_id);
    desk.client.get(&path).json()
}

/// The types of the events of the query `query_id` after the cursor
/// `after`, in order.
fn query_event_types(daemon: &Daemon, desk: &Desk, after: u64, query_id: &str) -> Vec<EventType> {
    replay(daemon, &desk.workspace_id, after)
        .into_iter()
        .filter(|event| event.subject_id == query_id)
        .map(|event| event.event_type)
        .collect()
}

/// The lifecycle state of the block `block_id` in a snapshot.
fn block_lifecycle(desk: &mut Desk, block_id: &str) -> String {
    snapshot(desk)
        .blocks
        .into_iter()
        .find(|block| block.id == block_id)
        .unwrap()
        .lifecycle
}

/// Checks a completed query against its artifact, its Table block and the
/// rows `expected` read straight from the core.
fn check_completed(
    desk: &mut Desk,
    state_dir: &Path,
    query: &Query,
    source: ArtifactSource,
    expected: &[RecordBatch],
) {
    assert_eq!(query.state, ExecutionState::Completed, "{query:?}");
    assert_eq!(query.error, None);
    let artifact_id = query.artifact_id.clone().unwrap();
    let table_block_id = query.table_block_id.clone().unwrap();
    assert!(artifact_id.starts_with("art_"), "{artifact_id}");
    let started_at = query.started_at.unwrap();
    let finished_at = query.finished_at.unwrap();
    assert!(query.created_at <= started_at && started_at <= finished_at);

    let artifact = desk.artifact(&artifact_id);
    assert_eq!(artifact.id, artifact_id);
    assert_eq!(artifact.workspace_id, desk.workspace_id);
    assert_eq!(artifact.query_id, query.id);
    assert_eq!(artifact.block_id, query.block_id);
    assert_eq!(artifact.content_type, ARROW_FILE_CONTENT_TYPE);
    assert!(artifact.created_at >= started_at, "{artifact:?}");
    assert_eq!(artifact.source, source);
    let schema = expected[0].schema();
    let names: Vec<&str> = artifact.schema.iter().map(|c| c.name.as_str()).collect();
    let expected_names: Vec<&str> = schema.fields().iter().map(|f| f.name().as_str()).collect();
    assert_eq!(names, expected_names);
    for (column, field) in artifact.schema.iter().zip(schema.fields()) {
        assert_eq!(column.data_type, field.data_type().to_string());
        assert_eq!(column.nullable, field.is_nullable());
    }
    assert_eq!(artifact.row_count, rows(expected) as u64);
    let file = state_dir.join("artifacts").join(artifact_file(&query.id));
    let metadata = fs::metadata(&file).unwrap();
    assert_eq!(artifact.byte_size, metadata.len());
    assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    assert_eq!(
        fs::metadata(state_dir.join("artifacts"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert!(!artifact.truncated);
    assert_eq!(artifact.retention, "keep_until_deleted");
    let execution = &artifact.execution;
    assert_eq!(execution.started_at, started_at);
    assert!(execution.started_at <= execution.finished_at);
    assert!(execution.finished_at <= finished_at);
    assert_eq!(
        execution.duration_ms,
        u64::try_from(execution.finished_at - execution.started_at).unwrap()
    );
    assert_eq!(execution.max_rows, query.max_rows);
    assert_eq!(execution.statement_timeout_ms, query.statement_timeout_ms);
    assert_eq!(execution.row_cap, DEFAULT_ROW_CAP);
    assert_eq!(execution.byte_cap, DEFAULT_BYTE_CAP);

    // Pages of two rows, so the result takes several.
    let (schemas, batches) = desk.read_all(&artifact_id, 2);
    assert!(schemas.len() > 1);
    for page_schema in schemas {
        let page_names: Vec<&str> = page_schema
            .fields()
            .iter()
            .map(|f| f.name().as_str())
            .collect();
        assert_eq!(page_names, expected_names);
    }
    assert_same_rows(&batches, expected);

    let snapshot = snapshot(desk);
    let sql_block = snapshot
        .blocks
        .iter()
        .find(|block| block.id == query.block_id)
        .unwrap();
    assert_eq!(sql_block.lifecycle, "completed");
    let table = snapshot
        .blocks
        .iter()
        .find(|block| block.id == table_block_id)
        .unwrap();
    assert_eq!(table.block_type, "table");
    assert_eq!(table.lifecycle, "completed");
    assert_eq!(table.session_id, query.session_id);
    assert_eq!(table.config["artifact_id"], json!(artifact_id));
    assert_eq!(table.config["row_count"], json!(artifact.row_count));
    assert_eq!(table.config["artifact_available"], json!(true));
    let table_names: Vec<&str> = table.config["schema"]
        .as_array()
        .unwrap()
        .iter()
        .map(|column| column["name"].as_str().unwrap())
        .collect();
    assert_eq!(table_names, expected_names);
    assert!(snapshot.queries.contains(query));
    assert!(snapshot.artifacts.contains(&artifact));
}

#[test]
fn a_duckdb_query_over_csv_and_an_sqlite_query_complete_with_an_artifact_and_a_table_block() {
    let dir = scratch("complete");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "complete");
    let activity = csv_source(&mut desk, "activity");
    let shop = sqlite_source(&mut desk, "shop", &sample_db());

    let limits = json!({ "max_rows": 1000, "statement_timeout_ms": 30000 });
    let duckdb = desk.run(&activity, PAYMENTS, &limits);
    assert_eq!(duckdb.engine.as_deref(), Some("duckdb"));
    assert_eq!(duckdb.source_id, activity);
    assert_eq!(duckdb.statement, PAYMENTS);
    assert_eq!(
        (duckdb.max_rows, duckdb.statement_timeout_ms),
        (Some(1000), Some(30000))
    );
    check_completed(
        &mut desk,
        &state_dir,
        &duckdb,
        ArtifactSource {
            source_id: activity.clone(),
            name: "activity".to_owned(),
            kind: "csv".to_owned(),
            engine: "duckdb".to_owned(),
        },
        &duckdb_direct(csv_configs("activity"), PAYMENTS),
    );

    let sqlite = desk.run(&shop, CUSTOMERS, &json!({}));
    assert_eq!(sqlite.engine.as_deref(), Some("sqlite"));
    assert_eq!((sqlite.max_rows, sqlite.statement_timeout_ms), (None, None));
    let configs =
        vec![SourceConfig::new("shop", SourceKind::Sqlite, path_text(&sample_db())).unwrap()];
    check_completed(
        &mut desk,
        &state_dir,
        &sqlite,
        ArtifactSource {
            source_id: shop.clone(),
            name: "shop".to_owned(),
            kind: "sqlite".to_owned(),
            engine: "sqlite".to_owned(),
        },
        &sqlite_direct(configs, CUSTOMERS),
    );

    assert_eq!(
        entries(&state_dir.join("artifacts")),
        [artifact_file(&duckdb.id), artifact_file(&sqlite.id)]
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
    );
}

#[test]
fn the_events_of_a_query_on_the_stream_equal_their_replay_and_hold_no_rows() {
    let dir = scratch("events");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "events");
    let shop = sqlite_source(&mut desk, "shop", &sample_db());
    let block = desk.sql_block(&shop, CUSTOMERS, &json!({}));
    let cursor = desk.last_seq();
    let (mut follower, subscribed) = Follower::subscribe(&daemon, &desk.workspace_id, cursor);
    assert_eq!(subscribed.latest_seq, cursor);

    let query = desk.execute(&block.id);
    let mut live: Vec<Event> = Vec::new();
    while live.last().map(|event| &event.event_type) != Some(&EventType::BlockCreated) {
        live.push(follower.event());
    }
    let types: Vec<EventType> = live.iter().map(|event| event.event_type.clone()).collect();
    assert_eq!(
        types,
        [
            EventType::QueryQueued,
            EventType::QueryRunning,
            EventType::QueryCompleted,
            EventType::ArtifactCreated,
            EventType::BlockCreated,
        ]
    );
    let seqs: Vec<u64> = live.iter().map(|event| event.seq).collect();
    assert_eq!(seqs, (cursor + 1..=cursor + 5).collect::<Vec<_>>());
    let completed = desk.show(&query.id);
    assert_eq!(completed.state, ExecutionState::Completed);
    let artifact_id = completed.artifact_id.clone().unwrap();
    let table_block_id = completed.table_block_id.clone().unwrap();
    for event in &live[..3] {
        assert_eq!(event.subject_id, query.id);
        assert_eq!(event.payload["block_id"], json!(block.id));
    }
    assert_eq!(live[0].payload["state"], json!("queued"));
    assert_eq!(live[1].payload["from"], json!("queued"));
    assert_eq!(live[1].payload["state"], json!("running"));
    assert_eq!(live[2].payload["from"], json!("running"));
    assert_eq!(live[2].payload["state"], json!("completed"));
    assert_eq!(live[2].payload["artifact_id"], json!(artifact_id));
    assert_eq!(live[2].payload["table_block_id"], json!(table_block_id));
    assert_eq!(live[2].payload["row_count"], json!(4));
    assert_eq!(live[3].subject_id, artifact_id);
    assert_eq!(live[3].payload["query_id"], json!(query.id));
    assert_eq!(live[4].subject_id, table_block_id);
    assert_eq!(desk.last_seq(), cursor + 5);

    // The replay from the same cursor is the same events, read from the
    // store.
    assert_eq!(replay(&daemon, &desk.workspace_id, cursor), live);

    // No payload holds a result row, the statement or a location: every
    // email of the result holds an at sign, and no payload does.
    for event in &live {
        let text = event.payload.to_string();
        assert!(!text.contains('@'), "{text}");
        assert!(!text.contains("Customer"), "{text}");
        assert!(!text.contains("sample.db"), "{text}");
    }
}

#[test]
fn write_statements_end_failed_read_only_and_change_neither_the_source_nor_the_artifacts() {
    let dir = scratch("read-only");
    let state_dir = dir.join("state");
    let database = sample_copy(&dir);
    let before = fs::read(&database).unwrap();
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "read-only");
    let shop = sqlite_source(&mut desk, "shop", &database);
    for statement in [
        "INSERT INTO Customers (\"Customer ID\", email) VALUES (99, 'x@example.com')",
        "UPDATE Customers SET email = 'changed@example.com'",
        "DELETE FROM Customers",
        "CREATE TABLE intruder (x INTEGER)",
        "SELECT 1; DELETE FROM Customers",
    ] {
        let query = desk.run(&shop, statement, &json!({}));
        assert_eq!(query.state, ExecutionState::Failed, "{statement}");
        let error = query.error.clone().unwrap();
        assert_eq!(
            error.code,
            ErrorCode::ReadOnly,
            "{statement}: {}",
            error.message
        );
        assert_eq!((query.artifact_id, query.table_block_id), (None, None));
        // Refused before it ran: it never started.
        assert_eq!(query.started_at, None, "{statement}");
    }
    assert_eq!(fs::read(&database).unwrap(), before);
    assert_eq!(entries(&state_dir.join("artifacts")), Vec::<String>::new());
    let snapshot = snapshot(&mut desk);
    assert!(snapshot.artifacts.is_empty());
    assert!(
        snapshot
            .blocks
            .iter()
            .all(|block| block.block_type == "sql" && block.lifecycle == "failed")
    );
}

#[test]
fn a_query_refused_before_its_statement_runs_goes_from_queued_to_failed_without_running() {
    let dir = scratch("refused-before-running");
    let state_dir = dir.join("state");
    let database = sample_copy(&dir);
    let removed = dir.join("removed.db");
    fs::copy(sample_db(), &removed).unwrap();
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "refused-before-running");
    let shop = sqlite_source(&mut desk, "shop", &database);
    let activity = csv_source(&mut desk, "activity");
    let gone = sqlite_source(&mut desk, "gone", &removed);
    // The source's file goes away after its registration, so the source no
    // longer opens.
    fs::remove_file(&removed).unwrap();

    for (source_id, statement, code) in [
        (&shop, "DELETE FROM Customers", ErrorCode::ReadOnly),
        (
            &shop,
            "SELECT 1; DELETE FROM Customers",
            ErrorCode::ReadOnly,
        ),
        (
            &activity,
            "CREATE TABLE probe AS SELECT 1 AS a",
            ErrorCode::ReadOnly,
        ),
        (&activity, "SELECT 1; SELECT 2", ErrorCode::ReadOnly),
        (&gone, "SELECT 1 AS one", ErrorCode::SourceUnavailable),
    ] {
        let cursor = desk.last_seq();
        let query = desk.run(source_id, statement, &json!({}));
        assert_eq!(query.state, ExecutionState::Failed, "{statement}");
        let error = query.error.clone().unwrap();
        assert_eq!(error.code, code, "{statement}: {}", error.message);
        assert_eq!(query.started_at, None, "{statement}");
        assert!(query.finished_at.is_some(), "{statement}");
        assert_eq!((&query.artifact_id, &query.table_block_id), (&None, &None));

        // Exactly two events: queued, then failed from queued.
        let events: Vec<Event> = replay(&daemon, &desk.workspace_id, cursor)
            .into_iter()
            .filter(|event| event.subject_id == query.id)
            .collect();
        let types: Vec<EventType> = events.iter().map(|e| e.event_type.clone()).collect();
        assert_eq!(
            types,
            [EventType::QueryQueued, EventType::QueryFailed],
            "{statement}"
        );
        assert_eq!(events[1].payload["from"], json!("queued"), "{statement}");
        assert_eq!(events[1].payload["error_code"], json!(code.as_str()));
        assert_eq!(events[1].payload["block_lifecycle"], json!("failed"));
        assert_eq!(block_lifecycle(&mut desk, &query.block_id), "failed");
        assert_eq!(desk.show(&query.id), query);
    }
    assert_eq!(entries(&state_dir.join("artifacts")), Vec::<String>::new());
}

#[test]
fn a_result_past_the_row_limit_ends_failed_with_row_limit_and_keeps_nothing() {
    let dir = scratch("row-limit");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "row-limit");
    let shop = sqlite_source(&mut desk, "shop", &sample_db());
    let counting = "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 10) \
                    SELECT x FROM n";
    let cursor = desk.last_seq();
    let limited = desk.run(&shop, counting, &json!({ "max_rows": 3 }));
    assert_eq!(limited.state, ExecutionState::Failed);
    assert_eq!(limited.error.unwrap().code, ErrorCode::RowLimit);
    assert_eq!(limited.artifact_id, None);
    // The limit failed a statement that ran.
    assert!(limited.started_at.is_some());
    assert_eq!(
        query_event_types(&daemon, &desk, cursor, &limited.id),
        [
            EventType::QueryQueued,
            EventType::QueryRunning,
            EventType::QueryFailed
        ]
    );
    assert_eq!(entries(&state_dir.join("artifacts")), Vec::<String>::new());

    // A result within the limit is not limited.
    let exact = desk.run(&shop, counting, &json!({ "max_rows": 10 }));
    assert_eq!(exact.state, ExecutionState::Completed);
    let artifact = desk.artifact(&exact.artifact_id.unwrap());
    assert_eq!((artifact.row_count, artifact.truncated), (10, false));
    assert_eq!(snapshot(&mut desk).artifacts, vec![artifact]);
}

#[test]
fn a_statement_past_its_timeout_ends_failed_with_statement_timeout_not_cancelled() {
    let dir = scratch("timeout");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "timeout");
    let shop = sqlite_source(&mut desk, "shop", &sample_db());
    let cursor = desk.last_seq();
    let query = desk.run(&shop, SQLITE_LONG, &json!({ "statement_timeout_ms": 200 }));
    assert_eq!(query.state, ExecutionState::Failed);
    let error = query.error.unwrap();
    assert_eq!(error.code, ErrorCode::StatementTimeout, "{}", error.message);
    assert_ne!(error.code, ErrorCode::Unknown("cancelled".to_owned()));
    assert!(query.started_at.is_some());
    assert_eq!(
        query_event_types(&daemon, &desk, cursor, &query.id),
        [
            EventType::QueryQueued,
            EventType::QueryRunning,
            EventType::QueryFailed
        ]
    );
    wait_for_artifact_files(&state_dir, &[]);
}

/// Runs `long` on `source_id`, cancels it once it runs, and checks that it
/// ends cancelled with its event and no artifact, and that `short` then
/// completes on the same source.
fn cancel_running(
    daemon: &Daemon,
    desk: &mut Desk,
    state_dir: &Path,
    source_id: &str,
    long: &str,
    short: &str,
) {
    let block = desk.sql_block(source_id, long, &json!({}));
    let query = desk.execute(&block.id);
    desk.wait_for(&query.id, ExecutionState::Running);
    let cancelled: CancelQueryResponse = desk.cancel_with(&query.id, &key("cancel")).json();
    assert_eq!(cancelled.query.state, ExecutionState::Cancelled);
    assert_eq!(cancelled.query.error, None);
    let seq = cancelled.seq.unwrap();
    let shown = desk.show(&query.id);
    assert_eq!(shown, cancelled.query);
    assert_eq!((shown.artifact_id, shown.table_block_id), (None, None));
    let events = replay(daemon, &desk.workspace_id, seq - 1);
    assert_eq!(events[0].event_type, EventType::QueryCancelled);
    assert_eq!(events[0].subject_id, query.id);
    assert_eq!(events[0].payload["from"], json!("running"));
    wait_for_artifact_files(state_dir, &[]);

    let later = desk.run(source_id, short, &json!({}));
    assert_eq!(later.state, ExecutionState::Completed, "{later:?}");
    // The cancelled query stayed cancelled, with no later event of its own.
    assert_eq!(desk.show(&query.id).state, ExecutionState::Cancelled);
    assert!(
        replay(daemon, &desk.workspace_id, seq)
            .iter()
            .all(|event| event.subject_id != query.id)
    );
    wait_for_artifact_files(state_dir, &[artifact_file(&later.id)]);
}

#[test]
fn cancel_ends_a_running_sqlite_query_cancelled_and_a_later_query_completes() {
    let dir = scratch("cancel-sqlite");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "cancel-sqlite");
    let shop = sqlite_source(&mut desk, "shop", &sample_db());
    cancel_running(
        &daemon,
        &mut desk,
        &state_dir,
        &shop,
        SQLITE_LONG,
        CUSTOMERS,
    );
}

#[test]
fn cancel_ends_a_running_duckdb_query_cancelled_and_a_later_query_completes() {
    let dir = scratch("cancel-duckdb");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "cancel-duckdb");
    let activity = csv_source(&mut desk, "activity");
    cancel_running(
        &daemon,
        &mut desk,
        &state_dir,
        &activity,
        DUCKDB_LONG,
        PAYMENTS,
    );
}

#[test]
fn cancel_of_a_query_that_already_ended_changes_nothing() {
    let dir = scratch("cancel-ended");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "cancel-ended");
    let shop = sqlite_source(&mut desk, "shop", &sample_db());
    let completed = desk.run(&shop, CUSTOMERS, &json!({}));
    let failed = desk.run(&shop, "DELETE FROM Customers", &json!({}));
    assert_eq!(failed.state, ExecutionState::Failed);
    let seq = desk.last_seq();
    for query in [&completed, &failed] {
        let answer: CancelQueryResponse = desk.cancel_with(&query.id, &key("cancel")).json();
        assert_eq!(&answer.query, query);
        assert_eq!(answer.seq, None);
    }
    assert_eq!(desk.last_seq(), seq);
    let artifact = desk.artifact(&completed.artifact_id.unwrap());
    assert_eq!(artifact.query_id, completed.id);
    assert_eq!(
        entries(&state_dir.join("artifacts")),
        [artifact_file(&completed.id)]
    );
}

#[test]
fn a_query_waiting_on_the_per_source_limit_stays_queued_until_a_slot_frees() {
    let dir = scratch("queued");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "queued");
    let shop = sqlite_source(&mut desk, "shop", &sample_db());
    let block = desk.sql_block(&shop, SQLITE_LONG, &json!({}));
    // The default limit of one source is 4 queries at once.
    let running: Vec<Query> = (0..4)
        .map(|_| {
            let query = desk.execute(&block.id);
            desk.wait_for(&query.id, ExecutionState::Running)
        })
        .collect();
    let waiting = desk.execute(&block.id);
    let shown = desk.show(&waiting.id);
    assert_eq!(shown.state, ExecutionState::Queued);
    assert_eq!(shown.started_at, None);

    let freed: CancelQueryResponse = desk.cancel_with(&running[0].id, &key("cancel")).json();
    let freed_seq = freed.seq.unwrap();
    let started = desk.wait_for(&waiting.id, ExecutionState::Running);
    let running_event = replay(&daemon, &desk.workspace_id, freed_seq)
        .into_iter()
        .find(|event| event.subject_id == waiting.id)
        .unwrap();
    assert_eq!(running_event.event_type, EventType::QueryRunning);
    assert!(running_event.seq > freed_seq);
    assert!(started.started_at.unwrap() >= freed.query.finished_at.unwrap());

    for query in running.iter().skip(1).chain([&started]) {
        let answer: CancelQueryResponse = desk.cancel_with(&query.id, &key("cancel")).json();
        assert_eq!(answer.query.state, ExecutionState::Cancelled);
    }
    wait_for_artifact_files(&state_dir, &[]);
}

/// Writes an SQLite database at `path` whose table `knob` holds the one
/// `value` `n`, by a rename, so a connection open on the file `path` named
/// before keeps reading the old one.
fn knob_database(path: &Path, n: i64) {
    let written = path.with_extension("next");
    let _ = fs::remove_file(&written);
    let connection = rusqlite::Connection::open(&written).unwrap();
    connection
        .execute_batch(&format!(
            "CREATE TABLE knob (value INTEGER); INSERT INTO knob VALUES ({n});"
        ))
        .unwrap();
    drop(connection);
    fs::rename(&written, path).unwrap();
}

#[test]
fn an_older_query_cancelled_behind_a_newer_one_leaves_the_block_to_the_newer_query() {
    let dir = scratch("older-cancelled");
    let state_dir = dir.join("state");
    let knob = dir.join("knob.db");
    // The block counts to the knob's value: a billion, minutes of engine
    // work, until the file is replaced below.
    knob_database(&knob, 1_000_000_000);
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "older-cancelled");
    let source = sqlite_source(&mut desk, "knob", &knob);

    // The source allows four queries at once; three long queries of another
    // block take three slots, so the block's queries share the one left: a
    // per-source limit of 1 for them.
    let other = desk.sql_block(&source, SQLITE_LONG, &json!({}));
    let others: Vec<Query> = (0..3)
        .map(|_| {
            let query = desk.execute(&other.id);
            desk.wait_for(&query.id, ExecutionState::Running)
        })
        .collect();
    let block = desk.sql_block(
        &source,
        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n \
         WHERE x < (SELECT value FROM knob)) SELECT count(*) AS n FROM n",
        &json!({}),
    );
    let cursor = desk.last_seq();
    let older = desk.execute(&block.id);
    desk.wait_for(&older.id, ExecutionState::Running);
    let newer = desk.execute(&block.id);
    assert_eq!(desk.show(&newer.id).state, ExecutionState::Queued);
    assert_eq!(block_lifecycle(&mut desk, &block.id), "queued");
    // The newer query opens the file once it gets the slot, and then
    // counts to ten.
    knob_database(&knob, 10);

    let cancelled: CancelQueryResponse = desk.cancel_with(&older.id, &key("cancel")).json();
    assert_eq!(cancelled.query.state, ExecutionState::Cancelled);
    // The cancel ended the older query and left the block to the newer one,
    // which was still queued behind it.
    let event = &replay(&daemon, &desk.workspace_id, cancelled.seq.unwrap() - 1)[0];
    assert_eq!(event.event_type, EventType::QueryCancelled);
    assert_eq!(event.subject_id, older.id);
    assert_eq!(event.payload["block_lifecycle"], json!("queued"));
    assert_ne!(block_lifecycle(&mut desk, &block.id), "cancelled");

    let completed = desk.wait_for(&newer.id, ExecutionState::Completed);
    assert_eq!(block_lifecycle(&mut desk, &block.id), "completed");
    assert_eq!(desk.show(&older.id).state, ExecutionState::Cancelled);
    let artifact = desk.artifact(&completed.artifact_id.clone().unwrap());
    assert_eq!(artifact.row_count, 1);

    // No event of the block's queries ever showed the block cancelled, and
    // the last one shows it completed at the version the snapshot holds.
    let events: Vec<Event> = replay(&daemon, &desk.workspace_id, cursor)
        .into_iter()
        .filter(|event| event.payload["block_id"] == json!(block.id))
        .collect();
    assert!(
        events
            .iter()
            .all(|event| event.payload["block_lifecycle"] != json!("cancelled")),
        "{events:?}"
    );
    let shown = snapshot(&mut desk)
        .blocks
        .into_iter()
        .find(|shown| shown.id == block.id)
        .unwrap();
    let last = events.last().unwrap();
    assert_eq!(last.event_type, EventType::QueryCompleted);
    assert_eq!(last.payload["block_lifecycle"], json!("completed"));
    assert_eq!(last.payload["block_version"], json!(shown.version));

    for query in &others {
        let answer: CancelQueryResponse = desk.cancel_with(&query.id, &key("cancel")).json();
        assert_eq!(answer.query.state, ExecutionState::Cancelled);
    }
    wait_for_artifact_files(&state_dir, &[artifact_file(&newer.id)]);
}

#[test]
fn retried_keys_answer_the_first_response_and_start_nothing_twice() {
    let dir = scratch("retries");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "retries");
    let shop = sqlite_source(&mut desk, "shop", &sample_db());
    let body = json!({ "statement": CUSTOMERS, "source_id": shop });

    let first = desk.create_block("block-key", &body);
    let created: CreateSqlBlockResponse = first.json();
    assert_eq!(desk.create_block("block-key", &body), first);
    let other = json!({ "statement": "SELECT 2", "source_id": shop });
    assert_eq!(
        desk.create_block("block-key", &other).error(409).code,
        ErrorCode::IdempotencyKeyReused
    );

    let executed = desk.execute_with(&created.block.id, "execute-key");
    let query = executed.json::<ExecuteBlockResponse>().query;
    let completed = desk.wait_for(&query.id, ExecutionState::Completed);
    assert_eq!(
        desk.execute_with(&created.block.id, "execute-key"),
        executed
    );
    let snapshot = snapshot(&mut desk);
    assert_eq!(snapshot.queries, vec![completed.clone()]);
    assert_eq!(snapshot.artifacts.len(), 1);
    assert_eq!(
        entries(&state_dir.join("artifacts")),
        [artifact_file(&query.id)]
    );

    let cancelled = desk.cancel_with(&query.id, "cancel-key");
    assert_eq!(cancelled.json::<CancelQueryResponse>().seq, None);
    assert_eq!(desk.cancel_with(&query.id, "cancel-key"), cancelled);

    let artifact_id = completed.artifact_id.clone().unwrap();
    let seq = desk.last_seq();
    let deleted = desk.delete_with(&artifact_id, "delete-key");
    let answer: DeleteArtifactResponse = deleted.json();
    assert_eq!(answer.artifact_id, artifact_id);
    assert_eq!(answer.seq, seq + 1);
    assert_eq!(desk.delete_with(&artifact_id, "delete-key"), deleted);
    assert_eq!(desk.last_seq(), seq + 1);
    assert_eq!(
        desk.delete_with(&artifact_id, &key("delete"))
            .error(404)
            .code,
        ErrorCode::UnknownArtifact
    );
    // The query keeps the IDs of what it produced.
    assert_eq!(desk.show(&query.id), completed);
}

#[test]
fn the_new_routes_refuse_bad_requests_and_clients_without_the_local_token() {
    let dir = scratch("refusals");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "refusals");
    let shop = sqlite_source(&mut desk, "shop", &sample_db());
    let seq = desk.last_seq();
    for (body, code) in [
        (
            json!({ "statement": "  ", "source_id": shop }),
            ErrorCode::InvalidRequest,
        ),
        (
            json!({ "statement": "SELECT 1", "source_id": shop, "max_rows": 0 }),
            ErrorCode::InvalidRequest,
        ),
        (
            json!({ "statement": "SELECT 1", "source_id": shop, "statement_timeout_ms": 0 }),
            ErrorCode::InvalidRequest,
        ),
        (
            json!({ "statement": "SELECT 1", "source_id": shop, "route": "duckdb" }),
            ErrorCode::InvalidRequest,
        ),
        (
            json!({ "statement": "SELECT 1", "source_id": shop, "route": "oracle" }),
            ErrorCode::InvalidRequest,
        ),
        (
            json!({ "statement": "SELECT 1", "source_id": "src_nope" }),
            ErrorCode::UnknownSource,
        ),
        (
            json!({ "statement": "SELECT 1" }),
            ErrorCode::InvalidRequest,
        ),
    ] {
        let reply = desk.create_block(&key("block"), &body);
        let status = if code == ErrorCode::InvalidRequest {
            400
        } else {
            404
        };
        assert_eq!(reply.error(status).code, code, "{body}");
    }
    assert_eq!(
        desk.client
            .post(
                &local::blocks_path("ses_nope"),
                Some(&key("block")),
                &json!({ "statement": "SELECT 1", "source_id": shop }).to_string()
            )
            .error(404)
            .code,
        ErrorCode::UnknownSession
    );
    assert_eq!(desk.last_seq(), seq);

    let completed = desk.run(&shop, CUSTOMERS, &json!({ "route": "sqlite" }));
    let artifact_id = completed.artifact_id.clone().unwrap();
    let table_block_id = completed.table_block_id.clone().unwrap();
    for (reply, status, code) in [
        (
            desk.execute_with("blk_nope", &key("execute")),
            404,
            ErrorCode::UnknownBlock,
        ),
        (
            desk.execute_with(&table_block_id, &key("execute")),
            400,
            ErrorCode::InvalidRequest,
        ),
        (
            desk.client.get(&local::query_path("qry_nope")),
            404,
            ErrorCode::UnknownQuery,
        ),
        (
            desk.cancel_with("qry_nope", &key("cancel")),
            404,
            ErrorCode::UnknownQuery,
        ),
        (
            desk.client.get(&local::artifact_path("art_nope")),
            404,
            ErrorCode::UnknownArtifact,
        ),
        (
            desk.delete_with("art_nope", &key("delete")),
            404,
            ErrorCode::UnknownArtifact,
        ),
        (
            desk.client
                .post(&local::execute_block_path(&completed.block_id), None, ""),
            400,
            ErrorCode::MissingIdempotencyKey,
        ),
    ] {
        assert_eq!(reply.error(status).code, code);
    }
    for uri in [
        local::artifact_page_uri("art_nope", 0, 10),
        format!("{}?limit=0", local::artifact_page_path(&artifact_id)),
        format!("{}?offset=-1", local::artifact_page_path(&artifact_id)),
        format!("{}?limit=ten", local::artifact_page_path(&artifact_id)),
    ] {
        let reply = desk.client.get(&uri);
        let code = if uri.contains("art_nope") {
            ErrorCode::UnknownArtifact
        } else {
            ErrorCode::InvalidRequest
        };
        let status = if code == ErrorCode::InvalidRequest {
            400
        } else {
            404
        };
        assert_eq!(reply.error(status).code, code, "{uri}");
    }

    let mut stranger = Client::connect(daemon.address(), None);
    for reply in [
        stranger.post(
            &local::blocks_path(&desk.session_id),
            Some(&key("block")),
            &json!({ "statement": "SELECT 1", "source_id": shop }).to_string(),
        ),
        stranger.post(
            &local::execute_block_path(&completed.block_id),
            Some(&key("execute")),
            "",
        ),
        stranger.get(&local::query_path(&completed.id)),
        stranger.post(
            &local::cancel_query_path(&completed.id),
            Some(&key("cancel")),
            "",
        ),
        stranger.get(&local::artifact_path(&artifact_id)),
        stranger.get(&local::artifact_page_uri(&artifact_id, 0, 10)),
        stranger.post(
            &local::delete_artifact_path(&artifact_id),
            Some(&key("delete")),
            "",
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
    assert_eq!(desk.show(&completed.id), completed);
    assert_eq!(desk.artifact(&artifact_id).id, artifact_id);
    assert_eq!(snapshot(&mut desk).queries, vec![completed]);

    let readiness = daemon.readiness().to_owned();
    let stopped = daemon.stop();
    // A quiet run at the default level writes nothing on stderr, and stdout
    // holds the readiness line alone.
    assert_eq!(stopped.stdout, format!("{readiness}\n"));
    assert_eq!(stopped.stderr, "");
}

/// The content of the data file a test plants inside the state directory;
/// no refusal may hold it.
const PLANTED_ROW: &str = "planted-state-row-91c4";

/// The first bytes of every SQLite database file, the store's included; no
/// refusal may hold them.
const SQLITE_HEADER: &str = "SQLite format 3";

/// Points the symbolic link `link` at `target` instead.
fn retarget(link: &Path, target: &Path) {
    fs::remove_file(link).unwrap();
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[test]
fn a_source_retargeted_into_the_state_directory_is_refused_by_discovery_and_its_query_fails() {
    let dir = scratch("retargeted-into-state");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "retargeted-into-state");

    // Three sources registered at allowed targets through links: an SQLite
    // file, a CSV directory, and a CSV directory holding a linked data file.
    let database = sample_copy(&dir);
    let shop_link = dir.join("shop-link.db");
    std::os::unix::fs::symlink(&database, &shop_link).unwrap();
    let shop = sqlite_source(&mut desk, "shop", &shop_link);
    let activity_link = dir.join("activity-link");
    std::os::unix::fs::symlink(csv_dir(), &activity_link).unwrap();
    let activity = desk.register(
        &json!({ "name": "activity", "kind": "csv", "location": path_text(&activity_link) }),
    );
    let mixed_dir = dir.join("mixed");
    fs::create_dir(&mixed_dir).unwrap();
    fs::write(mixed_dir.join("a.csv"), "n\n1\n").unwrap();
    fs::write(dir.join("b-real.csv"), "m\n2\n").unwrap();
    let data_link = mixed_dir.join("b.csv");
    std::os::unix::fs::symlink(dir.join("b-real.csv"), &data_link).unwrap();
    let mixed = desk
        .register(&json!({ "name": "mixed", "kind": "csv", "location": path_text(&mixed_dir) }));

    // Each link now leads into the state directory: the store, the graph
    // directory with a planted data file, and that data file.
    let graphs = state_dir.join("graphs");
    let planted = graphs.join("planted.csv");
    fs::write(&planted, format!("secret\n{PLANTED_ROW}\n")).unwrap();
    retarget(&shop_link, &state_dir.join("store.sqlite3"));
    retarget(&activity_link, &graphs);
    retarget(&data_link, &planted);

    for (name, source_id) in [("shop", &shop), ("activity", &activity), ("mixed", &mixed)] {
        let cursor = desk.last_seq();
        let reply = desk.client.post(
            &local::discover_source_path(source_id),
            Some(&key("discover")),
            "{}",
        );
        let refusal = reply.error(422);
        assert_eq!(refusal.code, ErrorCode::SourceUnavailable, "{name}");
        assert!(
            refusal.message.contains(&format!("source {name} ")),
            "{name}: {}",
            refusal.message
        );
        assert!(
            refusal.message.contains("daemon's state directory"),
            "{name}: {}",
            refusal.message
        );
        for leak in [PLANTED_ROW, SQLITE_HEADER] {
            assert!(!reply.body.contains(leak), "{name}: {}", reply.body);
        }
        assert_eq!(
            desk.last_seq(),
            cursor,
            "{name}: discovery recorded nothing"
        );
        let shown: ShowSourceResponse = desk.client.get(&local::source_path(source_id)).json();
        assert_eq!(shown.graph, None, "{name}");

        let query = desk.run(source_id, "SELECT 1 AS one", &json!({}));
        assert_eq!(query.state, ExecutionState::Failed, "{name}");
        let error = query.error.clone().unwrap();
        assert_eq!(error.code, ErrorCode::SourceUnavailable, "{name}");
        assert!(
            error.message.contains("daemon's state directory"),
            "{name}: {}",
            error.message
        );
        for leak in [PLANTED_ROW, SQLITE_HEADER] {
            assert!(!error.message.contains(leak), "{name}: {}", error.message);
        }
        assert_eq!(query.started_at, None, "{name}");
        assert_eq!((&query.artifact_id, &query.table_block_id), (&None, &None));
        assert_eq!(
            query_event_types(&daemon, &desk, cursor, &query.id),
            [EventType::QueryQueued, EventType::QueryFailed],
            "{name}"
        );
    }
    assert_eq!(entries(&state_dir.join("artifacts")), Vec::<String>::new());

    // Pointed back outside, the source opens again: the refusals were the
    // containment's.
    retarget(&shop_link, &database);
    let discovered = desk.client.post(
        &local::discover_source_path(&shop),
        Some(&key("discover")),
        "{}",
    );
    assert_eq!(discovered.status, 200, "{}", discovered.body);
}
