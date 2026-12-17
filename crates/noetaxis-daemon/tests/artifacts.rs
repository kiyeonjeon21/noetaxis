//! The artifacts of completed queries over protocol version 1 against a
//! real `noetaxisd run` over real sockets: a result of several batches of
//! 8192 rows read by pages smaller than the artifact, with page boundaries
//! inside batches, equals the result read straight from the core; a page
//! past the end holds the schema alone; a low row cap and a low byte cap
//! keep a truncated artifact within the cap, and a result under both caps
//! is not truncated; a low workspace quota fails a query with
//! `quota_exceeded` and keeps nothing until an artifact is deleted; and a
//! delete removes the file and makes the metadata and the pages unknown.
//!
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, with the caps and the quota set by the flags and
//! environment variables of `noetaxisd run`; every wait is for a state the
//! daemon reports (see `query_support`).

mod daemon_support;

#[path = "daemon_support/queries.rs"]
mod query_support;

mod scratch_support;

use std::fs;
use std::path::{Path, PathBuf};

use noetaxis_core::sqlite::SqliteConnector;
use noetaxis_core::{Connection, Connector, QueryOptions, RecordBatch, SourceConfig, SourceKind};
use noetaxis_protocol::local::{self, ARROW_STREAM_CONTENT_TYPE};
use noetaxis_protocol::{
    CancelQueryResponse, DeleteArtifactResponse, ErrorCode, EventType, ExecutionState, Query,
    Snapshot,
};
use serde_json::json;

use daemon_support::{Client, Daemon, websocket_handshake};
use query_support::{Desk, Follower, assert_same_rows, decode, key, replay, rows};
use scratch_support::Scratch;

/// Rows numbered from 1 to `n` with a text and a real column, produced by
/// SQLite in batches of 8192 rows.
fn numbered(n: u64) -> String {
    format!(
        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < {n}) \
         SELECT x, 'row number ' || x AS label, x * 0.5 AS half FROM n"
    )
}

/// Several times the default batch size of 8192 rows, ending inside a batch.
const LARGE: u64 = 30_000;

/// A fresh directory for one test; its state directory is `state` inside
/// it, which does not exist yet.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-artifacts", test);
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

fn shop(desk: &mut Desk) -> String {
    desk.register(&json!({
        "name": "shop",
        "kind": "sqlite",
        "location": sample_db().to_str().unwrap(),
    }))
}

/// The rows of `sql` on the SQLite fixture, straight from the core.
fn direct(sql: &str) -> Vec<RecordBatch> {
    let config =
        SourceConfig::new("shop", SourceKind::Sqlite, sample_db().to_str().unwrap()).unwrap();
    let mut connection = SqliteConnector::from_config(config)
        .unwrap()
        .connect()
        .unwrap();
    connection
        .execute(sql, &QueryOptions::default())
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// The rows `offset..offset + len` of `batches`, as slices of them.
fn rows_of(batches: &[RecordBatch], offset: usize, len: usize) -> Vec<RecordBatch> {
    let mut slices = Vec::new();
    let (mut start, end) = (0, offset + len);
    for batch in batches {
        let batch_end = start + batch.num_rows();
        if batch_end > offset && start < end {
            let from = offset.saturating_sub(start);
            let to = batch.num_rows().min(end - start);
            slices.push(batch.slice(from, to - from));
        }
        start = batch_end;
    }
    slices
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

fn artifact_files(state_dir: &Path) -> Vec<String> {
    entries(&state_dir.join("artifacts"))
}

fn artifact_file(query: &Query) -> String {
    format!("{}.arrow", query.id)
}

fn snapshot(desk: &mut Desk) -> Snapshot {
    let path = local::snapshot_path(&desk.workspace_id);
    desk.client.get(&path).json()
}

/// Section 9 case: large artifact by pages.
/// Section 9 label: state recovery.
#[test]
fn a_large_result_read_by_pages_smaller_than_the_artifact_equals_the_direct_result() {
    let dir = scratch("pages");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "pages");
    let shop = shop(&mut desk);
    let sql = numbered(LARGE);
    let query = desk.run(&shop, &sql, &json!({}));
    assert_eq!(query.state, ExecutionState::Completed, "{query:?}");
    let artifact_id = query.artifact_id.unwrap();
    let artifact = desk.artifact(&artifact_id);
    assert_eq!(artifact.row_count, LARGE);
    assert!(!artifact.truncated);
    let expected = direct(&sql);
    assert_eq!(rows(&expected) as u64, LARGE);
    assert!(expected.len() >= 3, "{} batches", expected.len());
    assert!(expected.iter().all(|batch| batch.num_rows() <= 8192));

    // Pages of 5000 rows: boundaries fall inside batches of 8192, at 5000,
    // 10000, 15000 and so on.
    let (schemas, batches) = desk.read_all(&artifact_id, 5000);
    assert_eq!(schemas.len(), 7);
    for schema in &schemas {
        assert_eq!(schema, &schemas[0]);
        let names: Vec<&str> = schema.fields().iter().map(|f| f.name().as_str()).collect();
        assert_eq!(names, ["x", "label", "half"]);
    }
    assert_eq!(rows(&batches) as u64, artifact.row_count);
    assert_same_rows(&batches, &expected);

    // A page across the boundary of the first two batches.
    let (_, across) = desk.read_page(&artifact_id, 8000, 500);
    assert_eq!(rows(&across), 500);
    assert_same_rows(&across, &rows_of(&expected, 8000, 500));

    // A page that ends past the end holds the rows up to the end.
    let (_, tail) = desk.read_page(&artifact_id, LARGE - 10, 100);
    assert_same_rows(&tail, &rows_of(&expected, (LARGE - 10) as usize, 10));
}

#[test]
fn a_page_at_or_past_the_end_is_a_schema_only_stream() {
    let dir = scratch("past-the-end");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "past-the-end");
    let shop = shop(&mut desk);
    let query = desk.run(&shop, &numbered(10), &json!({}));
    let artifact_id = query.artifact_id.unwrap();
    let (schema, _) = desk.read_page(&artifact_id, 0, 1);
    for offset in [10, 11, 1_000_000] {
        let page = desk.page(&artifact_id, offset, 5);
        assert_eq!(page.status, 200);
        assert_eq!(
            page.content_type.as_deref(),
            Some(ARROW_STREAM_CONTENT_TYPE)
        );
        let (found, batches) = decode(&page.body);
        assert_eq!(found, schema);
        assert_eq!(rows(&batches), 0, "offset {offset}");
    }
}

#[test]
fn a_low_row_cap_and_a_low_byte_cap_truncate_within_the_cap_and_a_small_result_is_whole() {
    let sql = numbered(LARGE);
    let expected = direct(&sql);
    let small = numbered(100);

    // The row cap, by its flag.
    let dir = scratch("row-cap");
    let state_dir = dir.join("state");
    let daemon = Daemon::start_with(&state_dir, |command| {
        command.args(["--artifact-max-rows", "10000"]);
    });
    let mut desk = Desk::open(&daemon, "row-cap");
    let shop = shop(&mut desk);
    let capped = desk.run(&shop, &sql, &json!({}));
    assert_eq!(capped.state, ExecutionState::Completed, "{capped:?}");
    let artifact = desk.artifact(&capped.artifact_id.unwrap());
    assert!(artifact.truncated);
    assert_eq!(artifact.row_count, 10_000);
    assert_eq!(artifact.execution.row_cap, 10_000);
    let (_, batches) = desk.read_all(&artifact.id, 4096);
    assert_same_rows(&batches, &rows_of(&expected, 0, 10_000));
    let whole = desk.run(&shop, &small, &json!({}));
    let artifact = desk.artifact(&whole.artifact_id.unwrap());
    assert!(!artifact.truncated);
    assert_eq!(artifact.row_count, 100);
    drop(daemon);

    // The byte cap, by its environment variable.
    let dir = scratch("byte-cap");
    let state_dir = dir.join("state");
    let cap: u64 = 100_000;
    let daemon = Daemon::start_with(&state_dir, |command| {
        command.env("NOETAXIS_ARTIFACT_MAX_BYTES", cap.to_string());
    });
    let mut desk = Desk::open(&daemon, "byte-cap");
    let shop = self::shop(&mut desk);
    let capped = desk.run(&shop, &sql, &json!({}));
    assert_eq!(capped.state, ExecutionState::Completed, "{capped:?}");
    let artifact = desk.artifact(&capped.artifact_id.clone().unwrap());
    assert!(artifact.truncated);
    assert!(artifact.byte_size <= cap, "{} bytes", artifact.byte_size);
    assert!(artifact.row_count > 0 && artifact.row_count < LARGE);
    assert_eq!(artifact.execution.byte_cap, cap);
    let file = state_dir.join("artifacts").join(artifact_file(&capped));
    assert_eq!(fs::metadata(file).unwrap().len(), artifact.byte_size);
    let (_, batches) = desk.read_all(&artifact.id, 3000);
    assert_eq!(rows(&batches) as u64, artifact.row_count);
    assert_same_rows(
        &batches,
        &rows_of(&expected, 0, usize::try_from(artifact.row_count).unwrap()),
    );
    let whole = desk.run(&shop, &small, &json!({}));
    let artifact = desk.artifact(&whole.artifact_id.unwrap());
    assert!(!artifact.truncated);
    assert_eq!(artifact.row_count, 100);
}

#[test]
fn a_low_quota_fails_with_quota_exceeded_and_keeps_nothing_until_an_artifact_is_deleted() {
    let sql = numbered(1000);

    // The size of the artifact of `sql`, measured without a quota.
    let dir = scratch("quota");
    let measured = {
        let daemon = Daemon::start(&dir.join("measure"));
        let mut desk = Desk::open(&daemon, "measure");
        let shop = shop(&mut desk);
        let query = desk.run(&shop, &sql, &json!({}));
        desk.artifact(&query.artifact_id.unwrap()).byte_size
    };

    // Room for one such artifact, not for two.
    let quota = measured + measured / 2;
    let state_dir = dir.join("state");
    let daemon = Daemon::start_with(&state_dir, |command| {
        command.args(["--workspace-quota-bytes", &quota.to_string()]);
    });
    let mut desk = Desk::open(&daemon, "quota");
    let shop = shop(&mut desk);
    let block = desk.sql_block(&shop, &sql, &json!({}));
    let first = desk.execute(&block.id);
    let first = desk.wait_for(&first.id, ExecutionState::Completed);
    let artifact_id = first.artifact_id.clone().unwrap();
    assert_eq!(desk.artifact(&artifact_id).byte_size, measured);

    let refused = desk.execute(&block.id);
    let refused = desk.wait_for(&refused.id, ExecutionState::Failed);
    let error = refused.error.clone().unwrap();
    assert_eq!(error.code, ErrorCode::QuotaExceeded);
    // The message form docs/protocol/v1.md shows under "Limits, caps and
    // quota".
    assert_eq!(
        error.message,
        format!(
            "the artifact of {measured} bytes would take workspace {} past its artifact \
             quota of {quota} bytes, of which {measured} bytes are used",
            desk.workspace_id
        )
    );
    assert_eq!((refused.artifact_id, refused.table_block_id), (None, None));
    assert_eq!(artifact_files(&state_dir), [artifact_file(&first)]);
    let snapshot = snapshot(&mut desk);
    assert_eq!(snapshot.artifacts.len(), 1);
    assert_eq!(
        snapshot
            .blocks
            .iter()
            .filter(|block| block.block_type == "table")
            .count(),
        1
    );

    // Deleting the artifact frees its bytes, and the same query completes.
    let deleted: DeleteArtifactResponse = desk.delete_with(&artifact_id, &key("delete")).json();
    assert_eq!(deleted.artifact_id, artifact_id);
    let again = desk.execute(&block.id);
    let again = desk.wait_for(&again.id, ExecutionState::Completed);
    assert_eq!(artifact_files(&state_dir), [artifact_file(&again)]);
}

#[test]
fn a_delete_removes_the_file_and_makes_the_metadata_and_the_pages_unknown() {
    let dir = scratch("delete");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "delete");
    let shop = shop(&mut desk);
    let query = desk.run(&shop, &numbered(20), &json!({}));
    let artifact_id = query.artifact_id.clone().unwrap();
    let table_block_id = query.table_block_id.clone().unwrap();
    assert_eq!(artifact_files(&state_dir), [artifact_file(&query)]);

    // A client without the local token can neither read nor delete it.
    let mut stranger = Client::connect(daemon.address(), None);
    for reply in [
        stranger.get(&local::artifact_page_uri(&artifact_id, 0, 5)),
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
    assert_eq!(artifact_files(&state_dir), [artifact_file(&query)]);

    let seq = desk.last_seq();
    let (mut follower, _) = Follower::subscribe(&daemon, &desk.workspace_id, seq);
    let deleted: DeleteArtifactResponse = desk.delete_with(&artifact_id, &key("delete")).json();
    assert_eq!(deleted.seq, seq + 1);
    let event = follower.event();
    assert_eq!(event.seq, seq + 1);
    assert_eq!(event.event_type, EventType::ArtifactDeleted);
    assert_eq!(event.subject_id, artifact_id);
    assert_eq!(event.payload["query_id"], json!(query.id));
    assert_eq!(event.payload["block_id"], json!(table_block_id));
    assert_eq!(replay(&daemon, &desk.workspace_id, seq), vec![event]);

    assert_eq!(artifact_files(&state_dir), Vec::<String>::new());
    let shown = desk.client.get(&local::artifact_path(&artifact_id));
    assert_eq!(shown.error(404).code, ErrorCode::UnknownArtifact);
    let page = desk
        .client
        .get(&local::artifact_page_uri(&artifact_id, 0, 5));
    assert_eq!(page.error(404).code, ErrorCode::UnknownArtifact);

    let snapshot = snapshot(&mut desk);
    assert!(snapshot.artifacts.is_empty());
    let table = snapshot
        .blocks
        .iter()
        .find(|block| block.id == table_block_id)
        .unwrap();
    assert_eq!(table.config["artifact_available"], json!(false));
    assert_eq!(table.config["artifact_id"], json!(artifact_id));
    assert_eq!(table.config["row_count"], json!(20));
    assert_eq!(table.version, 2);

    // The query keeps the IDs of what it produced, and a cancel of it
    // changes nothing.
    assert_eq!(desk.show(&query.id), query);
    let cancelled: CancelQueryResponse = desk.cancel_with(&query.id, &key("cancel")).json();
    assert_eq!((cancelled.query, cancelled.seq), (query, None));
    assert_eq!(desk.last_seq(), seq + 1);

    let readiness = daemon.readiness().to_owned();
    let stopped = daemon.stop();
    assert_eq!(stopped.stdout, format!("{readiness}\n"));
    assert_eq!(stopped.stderr, "");
}
