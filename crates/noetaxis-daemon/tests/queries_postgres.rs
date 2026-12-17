//! Queries on a PostgreSQL source over protocol version 1 against a real
//! `noetaxisd run` and the fixture server: a native query that completes
//! with its artifact and metadata, a cancelled `pg_sleep` after which a
//! later query completes, a write the client-side check refuses going from
//! `queued` to `failed` without `running` while a write only the server's
//! read-only transaction refuses runs first, the marker test that looks for the reader's
//! password in every query record, artifact, event, error and log line the
//! daemon answers or writes, and the export test that looks for it, and for
//! the local token and the secret items, in every file of a portable export.
//!
//! `postgres_support` describes the server and when these tests skip or
//! fail: without `NOETAXIS_TEST_POSTGRES_URL` they skip with a notice, and
//! with `CI` set they fail naming it.
//! The marker is the real password of the fixture role `noetaxis_reader`,
//! [`READER_PASSWORD`], which holds an at sign, a slash, a colon, a percent
//! sign and a space; the scan looks for it plain and percent-encoded in
//! upper and lower case hexadecimal, and names the surface and the form it
//! found, never the text around it.
//!
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, with the file secret backend (see
//! `daemon_support`); every wait is for a state the daemon reports (see
//! `query_support`).

#[path = "../../noetaxis-core/tests/postgres_support/mod.rs"]
mod postgres_support;

mod daemon_support;

#[path = "daemon_support/queries.rs"]
mod query_support;

mod scratch_support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use noetaxis_core::postgres::PostgresConnector;
use noetaxis_core::{Connection, Connector, QueryOptions, RecordBatch};
use noetaxis_protocol::local::{self, ADDRESS_FILE, TOKEN_FILE};
use noetaxis_protocol::{
    ArtifactSource, CancelQueryResponse, DeleteArtifactResponse, ErrorCode, EventType,
    ExecutionState, Snapshot,
};
use serde::Serialize;
use serde_json::json;

use daemon_support::{Client, Daemon, websocket_handshake};
use postgres_support::{READER_PASSWORD, Server, Url, server};
use query_support::{Desk, assert_same_rows, key, replay};
use scratch_support::Scratch;

/// The variable of the spawned daemon that holds the reader's password, which
/// an `env` credential names.
const PASSWORD_VAR: &str = "NOETAXIS_TEST_SOURCE_PASSWORD";

/// The customers of the fixture's `shop` schema, which the reader may read.
const CUSTOMERS: &str = "SELECT id, email, name, city FROM shop.customers ORDER BY id";

/// Sleeps in the server far longer than any test waits, returning nothing
/// until it is done, so only a cancel ends it in time.
const SLEEPING: &str = "SELECT CAST(pg_sleep(600) AS text) AS slept";

/// The hexadecimal digits of a percent-encoding, in upper and lower case.
const UPPER: &[u8; 16] = b"0123456789ABCDEF";
const LOWER: &[u8; 16] = b"0123456789abcdef";

/// A fresh directory for one test; its state directory is `state` inside
/// it, which does not exist yet.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-queries-postgres", test);
    fs::create_dir(&dir).unwrap();
    dir
}

/// The reader's URL without a password.
fn without_password(server: &Server) -> Url {
    Url {
        password: None,
        ..server.reader()
    }
}

/// Registers the fixture server as the source `ledger`, with the reader's
/// password by the `env` reference [`PASSWORD_VAR`].
fn by_reference(desk: &mut Desk, server: &Server) -> String {
    desk.register(&json!({
        "name": "ledger",
        "kind": "postgres",
        "location": without_password(server).build(),
        "credential": { "type": "env", "name": PASSWORD_VAR },
    }))
}

/// Registers the fixture server as the source `inline`, with the reader's
/// password in its URL, which the daemon moves to the secret backend.
fn inline(desk: &mut Desk, server: &Server) -> String {
    desk.register(&json!({
        "name": "inline",
        "kind": "postgres",
        "location": server.reader().build(),
    }))
}

/// The rows of `sql` on the fixture server as the reader, straight from the
/// core.
fn direct(server: &Server, sql: &str) -> Vec<RecordBatch> {
    let mut connection = PostgresConnector::from_url("direct", &server.reader().build())
        .unwrap()
        .connect()
        .unwrap();
    connection
        .execute(sql, &QueryOptions::default())
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// `value` with every byte other than an ASCII letter, digit, `-`, `.`, `_`
/// or `~` written as `%` and two digits of `hex`.
fn percent_encoded(value: &str, hex: &[u8; 16]) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(hex[usize::from(byte >> 4)]));
            encoded.push(char::from(hex[usize::from(byte & 0x0f)]));
        }
    }
    encoded
}

/// The forms of the marker no surface may hold, each with its name.
fn marker_forms() -> Vec<(&'static str, String)> {
    vec![
        ("plain", READER_PASSWORD.to_owned()),
        ("percent-encoded", percent_encoded(READER_PASSWORD, UPPER)),
        (
            "percent-encoded in lower case",
            percent_encoded(READER_PASSWORD, LOWER),
        ),
    ]
}

/// The name of the first form of the marker `bytes` holds, if any.
fn marker_in(bytes: &[u8]) -> Option<&'static str> {
    marker_forms()
        .into_iter()
        .find(|(_, form)| {
            bytes
                .windows(form.len())
                .any(|window| window == form.as_bytes())
        })
        .map(|(name, _)| name)
}

/// Fails, naming `surface` and the form found, when `bytes` holds the
/// marker.
#[track_caller]
fn assert_no_marker(surface: &str, bytes: impl AsRef<[u8]>) {
    if let Some(form) = marker_in(bytes.as_ref()) {
        panic!("the marker, {form}, is in {surface}");
    }
}

/// The JSON text of `value`, for the scan.
fn text_of(value: &impl Serialize) -> String {
    serde_json::to_string(value).unwrap()
}

/// Every file under `dir`, recursively.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

fn snapshot(desk: &mut Desk) -> Snapshot {
    let path = local::snapshot_path(&desk.workspace_id);
    desk.client.get(&path).json()
}

#[test]
fn a_native_postgres_query_completes_with_an_artifact_and_its_metadata() {
    let Some(server) = server() else { return };
    let dir = scratch("complete");
    let state_dir = dir.join("state");
    let daemon = Daemon::start_with(&state_dir, |command| {
        command.env(PASSWORD_VAR, READER_PASSWORD);
    });
    let mut desk = Desk::open(&daemon, "ledger");
    let source_id = by_reference(&mut desk, server);
    let query = desk.run(&source_id, CUSTOMERS, &json!({ "max_rows": 100 }));
    assert_eq!(query.state, ExecutionState::Completed, "{query:?}");
    assert_eq!(query.engine.as_deref(), Some("postgres"));
    let artifact_id = query.artifact_id.clone().unwrap();
    assert!(artifact_id.starts_with("art_"), "{artifact_id}");
    let artifact = desk.artifact(&artifact_id);
    let expected = direct(server, CUSTOMERS);
    assert_eq!(artifact.query_id, query.id);
    assert_eq!(artifact.block_id, query.block_id);
    assert_eq!(artifact.workspace_id, desk.workspace_id);
    assert_eq!(
        artifact.source,
        ArtifactSource {
            source_id: source_id.clone(),
            name: "ledger".to_owned(),
            kind: "postgres".to_owned(),
            engine: "postgres".to_owned(),
        }
    );
    let names: Vec<&str> = artifact.schema.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["id", "email", "name", "city"]);
    assert_eq!(artifact.row_count as usize, query_support::rows(&expected));
    assert!(!artifact.truncated);
    assert_eq!(artifact.execution.max_rows, Some(100));
    assert_eq!(artifact.execution.started_at, query.started_at.unwrap());
    assert_eq!(
        fs::metadata(
            state_dir
                .join("artifacts")
                .join(format!("{}.arrow", query.id))
        )
        .unwrap()
        .len(),
        artifact.byte_size
    );
    let (schemas, batches) = desk.read_all(&artifact_id, 2);
    assert!(schemas.len() > 1);
    assert_same_rows(&batches, &expected);
    let table = snapshot(&mut desk)
        .blocks
        .into_iter()
        .find(|block| Some(&block.id) == query.table_block_id.as_ref())
        .unwrap();
    assert_eq!(table.config["artifact_id"], json!(artifact_id));
}

#[test]
fn cancel_ends_a_running_pg_sleep_cancelled_and_a_later_query_completes() {
    let Some(server) = server() else { return };
    let dir = scratch("cancel");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "cancel");
    let source_id = inline(&mut desk, server);
    let block = desk.sql_block(&source_id, SLEEPING, &json!({}));
    let query = desk.execute(&block.id);
    desk.wait_for(&query.id, ExecutionState::Running);
    let cancelled: CancelQueryResponse = desk.cancel_with(&query.id, &key("cancel")).json();
    assert_eq!(cancelled.query.state, ExecutionState::Cancelled);
    let seq = cancelled.seq.unwrap();
    let event = &replay(&daemon, &desk.workspace_id, seq - 1)[0];
    assert_eq!(event.subject_id, query.id);
    assert_eq!(event.payload["state"], json!("cancelled"));
    assert_eq!(desk.show(&query.id).artifact_id, None);

    let later = desk.run(&source_id, CUSTOMERS, &json!({}));
    assert_eq!(later.state, ExecutionState::Completed, "{later:?}");
    assert_eq!(desk.show(&query.id).state, ExecutionState::Cancelled);
    let files: Vec<String> = fs::read_dir(state_dir.join("artifacts"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(files, [format!("{}.arrow", later.id)]);
}

#[test]
fn a_write_refused_by_the_client_check_never_runs_and_a_write_the_server_refuses_ran() {
    let Some(server) = server() else { return };
    let dir = scratch("refused");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "refused");
    let source_id = inline(&mut desk, server);
    for (statement, ran) in [
        // The client-side check refuses it before anything is sent.
        ("DELETE FROM shop.customers", false),
        ("SELECT 1; DELETE FROM shop.customers", false),
        // The check lets a write through a function pass; the server's
        // read-only transaction refuses it once it runs (SQLSTATE 25006).
        (
            "SELECT shop.record_audit('written through a function')",
            true,
        ),
    ] {
        let cursor = desk.last_seq();
        let failed = desk.run(&source_id, statement, &json!({}));
        assert_eq!(failed.state, ExecutionState::Failed, "{statement}");
        let error = failed.error.clone().unwrap();
        assert_eq!(
            error.code,
            ErrorCode::ReadOnly,
            "{statement}: {}",
            error.message
        );
        assert_eq!(failed.started_at.is_some(), ran, "{statement}");
        let types: Vec<EventType> = replay(&daemon, &desk.workspace_id, cursor)
            .into_iter()
            .filter(|event| event.subject_id == failed.id)
            .map(|event| event.event_type)
            .collect();
        let expected = if ran {
            vec![
                EventType::QueryQueued,
                EventType::QueryRunning,
                EventType::QueryFailed,
            ]
        } else {
            vec![EventType::QueryQueued, EventType::QueryFailed]
        };
        assert_eq!(types, expected, "{statement}");
    }
    // A query that reads still runs.
    let completed = desk.run(&source_id, CUSTOMERS, &json!({}));
    assert_eq!(completed.state, ExecutionState::Completed, "{completed:?}");
}

#[test]
fn the_marker_password_is_in_no_query_record_artifact_event_error_or_log() {
    let Some(server) = server() else { return };
    let dir = scratch("marker");
    let state_dir = dir.join("state");
    let daemon = Daemon::start_with(&state_dir, |command| {
        command
            .env(PASSWORD_VAR, READER_PASSWORD)
            .args(["--log-level", "trace"]);
    });
    let mut desk = Desk::open(&daemon, "marker");
    let referenced = by_reference(&mut desk, server);
    let stored = inline(&mut desk, server);
    let mut surfaces: Vec<(String, Vec<u8>)> = Vec::new();
    let mut record =
        |surface: &str, text: String| surfaces.push((surface.to_owned(), text.into_bytes()));

    for source_id in [&referenced, &stored] {
        let completed = desk.run(source_id, CUSTOMERS, &json!({}));
        assert_eq!(completed.state, ExecutionState::Completed, "{completed:?}");
        record("a completed query", text_of(&completed));
        let artifact_id = completed.artifact_id.clone().unwrap();
        record("artifact metadata", text_of(&desk.artifact(&artifact_id)));
        let page = desk.page(&artifact_id, 0, 100);
        assert_eq!(page.status, 200);
        record("a page", String::from_utf8_lossy(&page.body).into_owned());

        // A table the reader may not read, and a write.
        for (statement, code) in [
            ("SELECT * FROM ledger.payroll", ErrorCode::QueryFailed),
            ("DELETE FROM shop.customers", ErrorCode::ReadOnly),
        ] {
            let failed = desk.run(source_id, statement, &json!({}));
            assert_eq!(failed.state, ExecutionState::Failed);
            let error = failed.error.clone().unwrap();
            assert_eq!(error.code, code, "{}", error.message);
            // The write never reached the server; the read of a table the
            // reader may not read did.
            assert_eq!(
                failed.started_at.is_some(),
                code != ErrorCode::ReadOnly,
                "{statement}"
            );
            record("a failed query", text_of(&failed));
        }

        let block = desk.sql_block(source_id, SLEEPING, &json!({}));
        let sleeping = desk.execute(&block.id);
        desk.wait_for(&sleeping.id, ExecutionState::Running);
        let cancelled = desk.cancel_with(&sleeping.id, &key("cancel"));
        record("a cancel", cancelled.body.clone());
        let deleted = desk.delete_with(&artifact_id, &key("delete"));
        let _: DeleteArtifactResponse = deleted.json();
        record("a delete", deleted.body);
        let gone = desk.client.get(&local::artifact_path(&artifact_id));
        record("a refusal", text_of(&gone.error(404)));
    }
    let mut stranger = Client::connect(daemon.address(), None);
    for reply in [
        stranger.get(&local::sources_path(&desk.workspace_id)),
        stranger.upgrade(&local::events_path(&desk.workspace_id)),
        websocket_handshake(
            daemon.address(),
            &local::events_path(&desk.workspace_id),
            None,
        ),
    ] {
        record("an unauthenticated refusal", text_of(&reply.error(401)));
    }
    let snapshot = snapshot(&mut desk);
    assert_eq!(snapshot.queries.len(), 8);
    record("the snapshot", text_of(&snapshot));
    let events = replay(&daemon, &desk.workspace_id, 0);
    assert_eq!(events.len() as u64, desk.last_seq());
    record("the events", text_of(&events));

    let readiness = daemon.readiness().to_owned();
    let stopped = daemon.stop();
    assert!(stopped.stdout.starts_with(&readiness));
    // At the most verbose level the log names every query that ended.
    assert!(stopped.stderr.contains("query ended"), "{}", stopped.stderr);
    record("stdout", stopped.stdout);
    record("the log", stopped.stderr);
    for (surface, bytes) in &surfaces {
        assert_no_marker(surface, bytes);
    }

    // Every file of the state directory but the secret backend's, the store
    // and its WAL and the artifact files included, is free of the marker;
    // the backend's file holds it, which shows the scan finds it.
    let secrets = state_dir.join("secrets");
    let mut found_in_backend = false;
    for file in files_under(&state_dir) {
        let bytes = fs::read(&file).unwrap();
        if file.starts_with(&secrets) {
            found_in_backend |= marker_in(&bytes).is_some();
        } else {
            assert_no_marker(&file.display().to_string(), &bytes);
        }
    }
    assert!(
        found_in_backend,
        "the scan does not find the stored password"
    );
}

#[test]
fn an_export_holds_no_marker_password_no_local_token_and_no_secret_item() {
    let Some(server) = server() else { return };
    let dir = scratch("export");
    let state_dir = dir.join("state");
    let daemon = Daemon::start_with(&state_dir, |command| {
        command.env(PASSWORD_VAR, READER_PASSWORD);
    });
    let mut desk = Desk::open(&daemon, "export");
    let referenced = by_reference(&mut desk, server);
    let stored = inline(&mut desk, server);
    for source_id in [&referenced, &stored] {
        let query = desk.run(source_id, CUSTOMERS, &json!({}));
        assert_eq!(query.state, ExecutionState::Completed, "{query:?}");
    }

    let dest = dir.join("export");
    let output = Command::new(env!("CARGO_BIN_EXE_noetaxisd"))
        .arg("--state-dir")
        .arg(&state_dir)
        .arg("export")
        .arg(&dest)
        .env_remove("NOETAXIS_STATE_DIR")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("ok {}\n", dest.display())
    );

    // The store and the two artifact files, and nothing else.
    let names = |dir: &Path| -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    assert_eq!(names(&dest), ["artifacts", "store.sqlite3"]);
    let artifacts = names(&dest.join("artifacts"));
    assert_eq!(artifacts.len(), 2, "{artifacts:?}");
    assert!(artifacts.iter().all(|name| name.ends_with(".arrow")));

    // The secret backend holds the stored password, which shows the scan
    // finds it; no file of the export holds it, the token or an item.
    let items = names(&state_dir.join("secrets"));
    assert!(!items.is_empty());
    assert!(
        files_under(&state_dir.join("secrets"))
            .iter()
            .any(|file| marker_in(&fs::read(file).unwrap()).is_some()),
        "the scan does not find the stored password"
    );
    let token = daemon.token().to_owned();
    for file in files_under(&dest) {
        let surface = file.display().to_string();
        let bytes = fs::read(&file).unwrap();
        assert_no_marker(&surface, &bytes);
        assert!(
            !bytes
                .windows(token.len())
                .any(|window| window == token.as_bytes()),
            "the local token is in {surface}"
        );
        let name = file.file_name().unwrap().to_str().unwrap().to_owned();
        assert!(
            name != TOKEN_FILE && name != ADDRESS_FILE && !items.contains(&name),
            "{surface} is not part of an export"
        );
    }
}
