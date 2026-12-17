//! Opening the workspace store: every migration step applied and recorded
//! on a fresh database, none on a reopen, the missing steps of an older
//! database, a version 1 store and a version 2 store with data migrated to
//! the current version with their data intact, the table set, the shape of
//! the sources table, the connection settings, the file modes, and the
//! refusal of a newer or foreign database with its bytes unchanged.
//!
//! Older, newer and foreign databases are built by hand with `rusqlite`.
//! Every path a test creates lives in its own directory under
//! `CARGO_TARGET_TMPDIR`.

mod scratch_support;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use noetaxis_daemon::id::{EventId, SessionId, WorkspaceId};
use noetaxis_daemon::store::{
    BUSY_TIMEOUT, Committed, DATABASE_FILE, EventKind, JOURNAL_SIZE_LIMIT_BYTES, KeyedWrite,
    MIGRATIONS, NewSource, SCHEMA_VERSION, SYNCHRONOUS_FULL, Session, SessionState, SourceKind,
    Store, StoreError, WAL_AUTOCHECKPOINT_PAGES,
};
use rusqlite::Connection;
use rusqlite::config::DbConfig;

use scratch_support::Scratch;

/// A fresh state directory for one test, under the target tmp dir, that no
/// other test or run uses; it does not exist yet.
fn scratch(test: &str) -> Scratch {
    scratch_support::scratch("noetaxis-daemon-store-migrations", test)
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn side_file(database: &Path, suffix: &str) -> PathBuf {
    let mut path = database.as_os_str().to_owned();
    path.push(suffix);
    PathBuf::from(path)
}

fn versions(store: &Store) -> Vec<u32> {
    store
        .applied_migrations()
        .unwrap()
        .iter()
        .map(|applied| applied.version)
        .collect()
}

fn all_versions() -> Vec<u32> {
    MIGRATIONS.iter().map(|step| step.version).collect()
}

/// A database in `dir` with the first `steps` migration steps applied and
/// recorded by hand, each as applied at Unix millisecond `version`.
fn older_database(dir: &Path, steps: usize) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let path = dir.join(DATABASE_FILE);
    let connection = Connection::open(&path).unwrap();
    for step in &MIGRATIONS[..steps] {
        connection.execute_batch(step.sql).unwrap();
        connection
            .execute(
                "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?1)",
                [step.version],
            )
            .unwrap();
    }
    path
}

/// A database in `dir` that records `version` in a `schema_migrations` table
/// of the store's shape.
fn database_at_version(dir: &Path, version: i64, wal: bool) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let path = dir.join(DATABASE_FILE);
    let connection = Connection::open(&path).unwrap();
    if wal {
        // The WAL keeps the version row: nothing is checkpointed on close.
        let mode: String = connection
            .pragma_update_and_check(None, "journal_mode", "wal", |row| row.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        connection
            .set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
            .unwrap();
    }
    connection
        .execute_batch(
            "CREATE TABLE schema_migrations (
                 version INTEGER PRIMARY KEY CHECK (version >= 1),
                 applied_at INTEGER NOT NULL
             ) STRICT;
             CREATE TABLE from_the_future (id TEXT PRIMARY KEY) STRICT;",
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, 0)",
            [version],
        )
        .unwrap();
    drop(connection);
    path
}

#[test]
fn a_fresh_store_applies_and_records_every_step() {
    let dir = scratch("fresh");
    let store = Store::open(&dir).unwrap();
    assert_eq!(store.database_path(), dir.join(DATABASE_FILE));
    assert_eq!(store.state_dir(), &*dir);
    assert_eq!(versions(&store), all_versions());
    let applied = store.applied_migrations().unwrap();
    assert!(
        applied.iter().all(|step| step.applied_at > 0),
        "{applied:?}"
    );
    assert_eq!(store.schema_version().unwrap(), i64::from(SCHEMA_VERSION));
    assert_eq!(
        MIGRATIONS.last().map(|step| step.version),
        Some(SCHEMA_VERSION)
    );
}

#[test]
fn reopening_applies_nothing_more() {
    let dir = scratch("reopen");
    let first = Store::open(&dir).unwrap().applied_migrations().unwrap();
    let second = Store::open(&dir).unwrap().applied_migrations().unwrap();
    assert_eq!(first, second);
    assert_eq!(second.len(), MIGRATIONS.len());
}

#[test]
fn an_older_database_is_migrated_forward() {
    for steps in 0..MIGRATIONS.len() {
        let dir = scratch(&format!("older-{steps}"));
        older_database(&dir, steps);
        let store = Store::open(&dir).unwrap();
        assert_eq!(versions(&store), all_versions(), "from {steps} steps");
        let applied = store.applied_migrations().unwrap();
        for (index, step) in applied.iter().enumerate() {
            if index < steps {
                // Recorded by hand, so kept: the step was not applied again.
                assert_eq!(step.applied_at, i64::from(step.version), "{step:?}");
            } else {
                assert!(step.applied_at > i64::from(SCHEMA_VERSION), "{step:?}");
            }
        }
    }
}

#[test]
fn the_store_is_at_version_3_with_idempotency_keys_from_step_2_and_sources_from_step_3() {
    assert_eq!(SCHEMA_VERSION, 3);
    assert_eq!(all_versions(), [1, 2, 3]);
    assert!(!MIGRATIONS[0].sql.contains("idempotency_keys"));
    assert!(MIGRATIONS[1].sql.contains("CREATE TABLE idempotency_keys"));
    assert!(!MIGRATIONS[1].sql.contains("sources"));
    assert!(MIGRATIONS[2].sql.contains("CREATE TABLE sources"));
}

#[test]
fn a_version_1_store_with_data_is_migrated_to_the_current_version_with_its_data_intact() {
    let dir = scratch("version-1-data");
    let path = older_database(&dir, 1);
    let workspace = WorkspaceId::mint().unwrap();
    let session = SessionId::mint().unwrap();
    let events = [EventId::mint().unwrap(), EventId::mint().unwrap()];
    let connection = Connection::open(&path).unwrap();
    for (id, kind) in [
        (workspace.as_str(), "ws"),
        (session.as_str(), "ses"),
        (events[0].as_str(), "evt"),
        (events[1].as_str(), "evt"),
    ] {
        connection
            .execute(
                "INSERT INTO minted_ids (id, kind, minted_at) VALUES (?1, ?2, 10)",
                [id, kind],
            )
            .unwrap();
    }
    connection
        .execute(
            "INSERT INTO workspaces (id, name, created_at, updated_at, last_seq) \
             VALUES (?1, 'kept', 10, 10, 2)",
            [workspace.as_str()],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO sessions (id, workspace_id, state, created_at, closed_at) \
             VALUES (?1, ?2, 'open', 11, NULL)",
            [session.as_str(), workspace.as_str()],
        )
        .unwrap();
    for (seq, (event, kind, subject, payload)) in [
        (
            events[0].as_str(),
            "workspace.created",
            workspace.as_str(),
            r#"{"name":"kept"}"#,
        ),
        (
            events[1].as_str(),
            "session.created",
            session.as_str(),
            "{}",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        connection
            .execute(
                "INSERT INTO events (id, workspace_id, seq, kind, subject_id, payload, recorded_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 12)",
                rusqlite::params![
                    event,
                    workspace.as_str(),
                    i64::try_from(seq + 1).unwrap(),
                    kind,
                    subject,
                    payload
                ],
            )
            .unwrap();
    }
    drop(connection);

    let store = Store::open(&dir).unwrap();
    assert_eq!(versions(&store), all_versions());
    assert_eq!(store.schema_version().unwrap(), i64::from(SCHEMA_VERSION));
    assert!(
        store
            .table_names()
            .unwrap()
            .contains(&"idempotency_keys".to_owned())
    );
    let kept = store.workspace(&workspace).unwrap();
    assert_eq!((kept.name.as_str(), kept.last_seq), ("kept", 2));
    let sessions = store.sessions(&workspace).unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, session);
    assert_eq!(sessions[0].state, SessionState::Open);
    let recorded = store.events(&workspace).unwrap();
    let recorded: Vec<(&EventId, u64, EventKind)> = recorded
        .iter()
        .map(|event| (&event.id, event.seq, event.kind))
        .collect();
    assert_eq!(
        recorded,
        [
            (&events[0], 1, EventKind::WorkspaceCreated),
            (&events[1], 2, EventKind::SessionCreated),
        ]
    );

    // The migrated store takes keyed writes, at the next sequence number.
    let render = |committed: &Committed<Session>| Ok::<_, String>(committed.record.id.to_string());
    match store
        .create_session_keyed(&workspace, "key", "open", render)
        .unwrap()
    {
        KeyedWrite::Applied { committed, .. } => assert_eq!(committed.event.unwrap().seq, 3),
        other => panic!("expected Applied, got {other:?}"),
    }
    assert!(matches!(
        store.create_session_keyed(&workspace, "key", "open", render),
        Ok(KeyedWrite::Replayed { .. })
    ));
}

#[test]
fn a_version_2_store_with_data_is_migrated_to_version_3_with_its_data_intact() {
    let dir = scratch("version-2-data");
    let path = older_database(&dir, 2);
    let workspace = WorkspaceId::mint().unwrap();
    let session = SessionId::mint().unwrap();
    let events = [EventId::mint().unwrap(), EventId::mint().unwrap()];
    let connection = Connection::open(&path).unwrap();
    for (id, kind) in [
        (workspace.as_str(), "ws"),
        (session.as_str(), "ses"),
        (events[0].as_str(), "evt"),
        (events[1].as_str(), "evt"),
    ] {
        connection
            .execute(
                "INSERT INTO minted_ids (id, kind, minted_at) VALUES (?1, ?2, 10)",
                [id, kind],
            )
            .unwrap();
    }
    connection
        .execute(
            "INSERT INTO workspaces (id, name, created_at, updated_at, last_seq) \
             VALUES (?1, 'kept', 10, 10, 2)",
            [workspace.as_str()],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO sessions (id, workspace_id, state, created_at, closed_at) \
             VALUES (?1, ?2, 'closed', 11, 13)",
            [session.as_str(), workspace.as_str()],
        )
        .unwrap();
    for (seq, (event, kind, subject)) in [
        (events[0].as_str(), "session.created", session.as_str()),
        (events[1].as_str(), "session.closed", session.as_str()),
    ]
    .into_iter()
    .enumerate()
    {
        connection
            .execute(
                "INSERT INTO events (id, workspace_id, seq, kind, subject_id, payload, recorded_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, '{}', 12)",
                rusqlite::params![
                    event,
                    workspace.as_str(),
                    i64::try_from(seq + 1).unwrap(),
                    kind,
                    subject
                ],
            )
            .unwrap();
    }
    // A key of a session write, at the sequence position of its event.
    connection
        .execute(
            "INSERT INTO idempotency_keys (key, fingerprint, response, workspace_id, seq, created_at) \
             VALUES ('key-open', 'open', ?1, ?2, 1, 12)",
            [format!(r#"{{"id":"{session}"}}"#), workspace.to_string()],
        )
        .unwrap();
    // The step 1 sources table is in the database, empty: no release ever
    // wrote to it.
    let old_sources: i64 = connection
        .query_row("SELECT count(*) FROM sources", [], |row| row.get(0))
        .unwrap();
    assert_eq!(old_sources, 0);
    drop(connection);

    let store = Store::open(&dir).unwrap();
    assert_eq!(versions(&store), [1, 2, 3]);
    assert_eq!(store.schema_version().unwrap(), 3);
    let applied = store.applied_migrations().unwrap();
    assert_eq!(
        applied[..2]
            .iter()
            .map(|step| step.applied_at)
            .collect::<Vec<_>>(),
        [1, 2],
        "the recorded steps are kept"
    );

    let kept = store.workspace(&workspace).unwrap();
    assert_eq!((kept.name.as_str(), kept.last_seq), ("kept", 2));
    let sessions = store.sessions(&workspace).unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, session);
    assert_eq!(sessions[0].state, SessionState::Closed);
    assert_eq!(sessions[0].closed_at, Some(13));
    let recorded: Vec<(EventId, u64, EventKind)> = store
        .events(&workspace)
        .unwrap()
        .into_iter()
        .map(|event| (event.id, event.seq, event.kind))
        .collect();
    assert_eq!(
        recorded,
        [
            (events[0].clone(), 1, EventKind::SessionCreated),
            (events[1].clone(), 2, EventKind::SessionClosed),
        ]
    );
    // The stored key still answers with its response.
    assert_eq!(
        store.keyed_response("key-open", "open").unwrap(),
        Some(format!(r#"{{"id":"{session}"}}"#))
    );
    assert!(store.sources(&workspace).unwrap().is_empty());
    assert!(store.snapshot(&workspace).unwrap().sources.is_empty());

    // The migrated store registers a source at the next sequence number.
    let registered = store
        .register_source(
            &workspace,
            &NewSource {
                name: "warehouse".to_owned(),
                kind: SourceKind::Sqlite,
                location: "/data/warehouse.sqlite3".to_owned(),
                credential: None,
            },
        )
        .unwrap();
    assert_eq!(registered.event.unwrap().seq, 3);
    assert_eq!(store.sources(&workspace).unwrap(), [registered.record]);
}

#[test]
fn the_sources_table_belongs_to_workspaces_with_unique_names_and_known_kinds() {
    let dir = scratch("sources-shape");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    drop(store);
    let connection = Connection::open(dir.join(DATABASE_FILE)).unwrap();
    let columns: Vec<(String, String, bool)> = connection
        .prepare("SELECT name, type, \"notnull\" FROM pragma_table_info('sources') ORDER BY cid")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let expected = [
        ("id", "TEXT", true),
        ("workspace_id", "TEXT", true),
        ("name", "TEXT", true),
        ("kind", "TEXT", true),
        ("location", "TEXT", true),
        ("credential", "TEXT", false),
        ("created_at", "INTEGER", true),
        ("updated_at", "INTEGER", true),
    ]
    .map(|(name, kind, not_null)| (name.to_owned(), kind.to_owned(), not_null));
    assert_eq!(columns, expected);

    let foreign: Vec<(String, String)> = connection
        .prepare(
            "SELECT \"from\", \"table\" FROM pragma_foreign_key_list('sources') ORDER BY \"from\"",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        foreign,
        [
            ("id".to_owned(), "minted_ids".to_owned()),
            ("workspace_id".to_owned(), "workspaces".to_owned()),
        ]
    );
    let index: Vec<String> = connection
        .prepare("SELECT name FROM pragma_index_info('sources_by_workspace') ORDER BY seqno")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(index, ["workspace_id", "created_at"]);

    // The constraints hold for a write that bypasses the store.
    connection
        .execute_batch("PRAGMA foreign_keys = ON")
        .unwrap();
    let insert = |id: &str, workspace: &str, name: &str, kind: &str, credential: Option<&str>| {
        connection.execute(
            "INSERT INTO minted_ids (id, kind, minted_at) VALUES (?1, 'src', 1) \
             ON CONFLICT (id) DO NOTHING",
            [id],
        )?;
        connection.execute(
            "INSERT INTO sources (id, workspace_id, name, kind, location, credential, \
             created_at, updated_at) VALUES (?1, ?2, ?3, ?4, '/data', ?5, 1, 1)",
            rusqlite::params![id, workspace, name, kind, credential],
        )
    };
    let ids: Vec<String> = (0..6)
        .map(|_| noetaxis_daemon::id::SourceId::mint().unwrap().to_string())
        .collect();
    let workspace = workspace.id.to_string();
    for (index, kind) in ["sqlite", "duckdb", "csv", "parquet", "json", "postgres"]
        .into_iter()
        .enumerate()
    {
        // Each kind is accepted, with or without a credential reference.
        let (name, credential) = if index == 0 {
            ("first", Some(r#"{"env":"PGPASSWORD"}"#))
        } else {
            (kind, None)
        };
        insert(&ids[index], &workspace, name, kind, credential).unwrap();
    }
    // A taken name, an unknown kind, a blank name, a credential that is not
    // JSON and an unknown workspace are each refused.
    let other = noetaxis_daemon::id::SourceId::mint().unwrap().to_string();
    for (workspace, name, kind, credential) in [
        (workspace.as_str(), "first", "sqlite", None),
        (workspace.as_str(), "mysql", "mysql", None),
        (workspace.as_str(), " ", "sqlite", None),
        (workspace.as_str(), "bad", "sqlite", Some("not json")),
        ("ws_00000000000000000000000000", "orphan", "sqlite", None),
    ] {
        assert!(
            insert(&other, workspace, name, kind, credential).is_err(),
            "{name} {kind} {credential:?}"
        );
    }
}

#[test]
fn every_entity_table_exists_after_migration() {
    let dir = scratch("tables");
    let store = Store::open(&dir).unwrap();
    assert_eq!(
        store.table_names().unwrap(),
        [
            "artifacts",
            "blocks",
            "devices",
            "enrollment_tokens",
            "events",
            "idempotency_keys",
            "minted_ids",
            "queries",
            "schema_migrations",
            "sessions",
            "sources",
            "workspaces",
        ]
    );
}

#[test]
fn the_queries_table_has_an_execution_state() {
    let dir = scratch("queries-execution-state");
    drop(Store::open(&dir).unwrap());
    let connection = Connection::open(dir.join(DATABASE_FILE)).unwrap();
    let columns: Vec<String> = connection
        .prepare("SELECT name FROM pragma_table_info('queries')")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(
        columns.iter().any(|column| column == "execution_state"),
        "{columns:?}"
    );
}

#[test]
fn the_store_is_in_wal_mode_with_full_synchronous_and_explicit_settings() {
    let dir = scratch("settings");
    let store = Store::open(&dir).unwrap();
    assert_eq!(store.journal_mode().unwrap(), "wal");
    assert_eq!(store.synchronous().unwrap(), SYNCHRONOUS_FULL);
    assert_eq!(SYNCHRONOUS_FULL, 2);
    assert!(store.foreign_keys().unwrap());
    assert_eq!(
        store.busy_timeout_millis().unwrap(),
        i64::try_from(BUSY_TIMEOUT.as_millis()).unwrap()
    );
    assert_eq!(
        store.wal_autocheckpoint().unwrap(),
        WAL_AUTOCHECKPOINT_PAGES
    );
    assert_eq!(
        store.journal_size_limit().unwrap(),
        JOURNAL_SIZE_LIMIT_BYTES
    );
    // WAL mode is recorded in the file, so a plain connection sees it too.
    let connection = Connection::open(dir.join(DATABASE_FILE)).unwrap();
    let mode: String = connection
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
}

#[test]
fn the_state_directory_is_0700_and_the_database_files_0600() {
    let dir = scratch("modes");
    let store = Store::open(&dir).unwrap();
    assert_eq!(mode(&dir), 0o700);
    let database = store.database_path().to_path_buf();
    assert_eq!(mode(&database), 0o600);
    // The WAL and shared-memory files exist while the store is open.
    for suffix in ["-wal", "-shm"] {
        let side = side_file(&database, suffix);
        assert!(side.is_file(), "{}", side.display());
        assert_eq!(mode(&side), 0o600, "{}", side.display());
    }
}

#[test]
fn an_existing_permissive_database_file_is_narrowed_to_0600() {
    let dir = scratch("narrowed");
    drop(Store::open(&dir).unwrap());
    let database = dir.join(DATABASE_FILE);
    fs::set_permissions(&database, fs::Permissions::from_mode(0o644)).unwrap();
    drop(Store::open(&dir).unwrap());
    assert_eq!(mode(&database), 0o600);
}

#[test]
fn a_newer_database_is_refused_with_found_and_supported_versions_and_unchanged_bytes() {
    let newer = i64::from(SCHEMA_VERSION) + 1;
    for wal in [false, true] {
        let dir = scratch(&format!("newer-wal-{wal}"));
        let path = database_at_version(&dir, newer, wal);
        let wal_file = side_file(&path, "-wal");
        assert_eq!(wal_file.is_file(), wal);
        let before = fs::read(&path).unwrap();
        let wal_before = wal.then(|| fs::read(&wal_file).unwrap());

        let error = Store::open(&dir).unwrap_err();
        match &error {
            StoreError::NewerVersion {
                path: refused,
                found,
                supported,
            } => {
                assert_eq!(refused, &path);
                assert_eq!(*found, newer);
                assert_eq!(*supported, SCHEMA_VERSION);
            }
            other => panic!("expected NewerVersion, got {other:?}"),
        }
        let message = error.to_string();
        assert!(
            message.contains(&format!("schema version {newer}")),
            "{message}"
        );
        assert!(
            message.contains(&format!(
                "version {SCHEMA_VERSION} that this noetaxisd supports"
            )),
            "{message}"
        );

        // Compared without printing the bytes on a failure.
        assert!(
            fs::read(&path).unwrap() == before,
            "the database bytes changed (wal {wal})"
        );
        if let Some(wal_before) = wal_before {
            assert!(
                fs::read(&wal_file).unwrap() == wal_before,
                "the WAL bytes changed"
            );
        }
        // Refused again: nothing was migrated in between.
        assert!(matches!(
            Store::open(&dir),
            Err(StoreError::NewerVersion { .. })
        ));
    }
}

#[test]
fn a_database_without_a_store_schema_is_refused_unchanged() {
    let dir = scratch("foreign");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(DATABASE_FILE);
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch("CREATE TABLE notes (body TEXT); INSERT INTO notes VALUES ('kept');")
        .unwrap();
    drop(connection);
    let before = fs::read(&path).unwrap();

    let error = Store::open(&dir).unwrap_err();
    assert!(matches!(error, StoreError::NotAStore { .. }), "{error:?}");
    assert!(
        error.to_string().contains("not a noetaxisd store"),
        "{error}"
    );
    assert!(
        fs::read(&path).unwrap() == before,
        "the database bytes changed"
    );
}
