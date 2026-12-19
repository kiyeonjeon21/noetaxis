//! Opening the workspace store: every migration step applied and recorded
//! on a fresh database, none on a reopen, the missing steps of an older
//! database, a version 1, a version 2, a version 3, a version 4, a version
//! 5, a version 6, a version 7, a version 8 and a version 9 store with data
//! migrated to the current version with their data intact, the table set,
//! the shape of the sources, queries, artifacts, devices, query policy,
//! approvals, approval policy, terminals, Agent blocks and transcript items
//! tables, the connection settings, the file modes, and the refusal of a
//! newer or foreign database with its bytes unchanged.
//!
//! Older, newer and foreign databases are built by hand with `rusqlite`.
//! Every path a test creates lives in its own directory under
//! `CARGO_TARGET_TMPDIR`.

mod scratch_support;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use noetaxis_daemon::id::{
    ApprovalId, ArtifactId, BlockId, DeviceId, EventId, QueryId, SessionId, SourceId, WorkspaceId,
};
use noetaxis_daemon::policy::{ApprovalPolicy, QueryPolicy};
use noetaxis_daemon::store::{
    AgentPermissionDecision, AgentState, AgentStateReason, ApprovalDecider, ApprovalState,
    BUSY_TIMEOUT, BlockConfig, BlockLifecycle, BlockLimits, BlockType, Committed, DATABASE_FILE,
    Device, EventKind, ExecutionState, JOURNAL_SIZE_LIMIT_BYTES, KeyedWrite, MIGRATIONS, NewAgent,
    NewAgentPermission, NewAgentQuery, NewApproval, NewSource, NewTerminal, Query, SCHEMA_VERSION,
    SYNCHRONOUS_FULL, Session, SessionState, SettleOutcome, Settlement, SourceKind, SqlBlock,
    Store, StoreError, TerminalExitReason, TerminalExitStatus, TerminalSize, TerminalState,
    WAL_AUTOCHECKPOINT_PAGES,
};
use noetaxis_protocol::{AgentTranscriptEntry, BoundedText, Principal};
use rusqlite::Connection;
use rusqlite::config::DbConfig;
use serde_json::json;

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
fn the_store_is_at_version_10_with_keys_sources_queries_device_secret_hashes_attributions_query_policies_approvals_terminals_and_agent_blocks_by_step()
 {
    assert_eq!(SCHEMA_VERSION, 10);
    assert_eq!(all_versions(), [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
    assert!(!MIGRATIONS[0].sql.contains("idempotency_keys"));
    assert!(MIGRATIONS[1].sql.contains("CREATE TABLE idempotency_keys"));
    assert!(!MIGRATIONS[1].sql.contains("sources"));
    assert!(MIGRATIONS[2].sql.contains("CREATE TABLE sources"));
    assert!(!MIGRATIONS[2].sql.contains("queries"));
    assert!(MIGRATIONS[3].sql.contains("CREATE TABLE queries"));
    assert!(MIGRATIONS[3].sql.contains("CREATE TABLE artifacts"));
    assert!(!MIGRATIONS[3].sql.contains("devices"));
    assert!(
        MIGRATIONS[4]
            .sql
            .contains("ALTER TABLE devices ADD COLUMN secret_hash")
    );
    assert!(!MIGRATIONS[4].sql.contains("attribution"));
    assert!(
        MIGRATIONS[5]
            .sql
            .contains("ALTER TABLE queries ADD COLUMN attribution")
    );
    assert!(
        MIGRATIONS[5]
            .sql
            .contains("ALTER TABLE artifacts ADD COLUMN attribution")
    );
    assert!(
        MIGRATIONS[..6]
            .iter()
            .all(|step| !step.sql.contains("workspace_query_policies"))
    );
    assert!(
        MIGRATIONS[6]
            .sql
            .contains("CREATE TABLE workspace_query_policies")
    );
    assert!(
        MIGRATIONS[..7]
            .iter()
            .all(|step| !step.sql.contains("approval") && !step.sql.contains("terminal_input"))
    );
    assert!(MIGRATIONS[7].sql.contains("CREATE TABLE approvals"));
    assert!(
        MIGRATIONS[7]
            .sql
            .contains("CREATE TABLE workspace_approval_policies")
    );
    assert!(
        MIGRATIONS[7]
            .sql
            .contains("ALTER TABLE devices ADD COLUMN terminal_input_granted_at")
    );
    // The ledger of step 1 is left as it is: its kinds are fixed.
    assert!(!MIGRATIONS[7].sql.contains("minted_ids"));
    // Step 9 adds the terminal blocks in a table of their own, rebuilding
    // neither `blocks` nor the ledger.
    assert!(
        MIGRATIONS[..8]
            .iter()
            .all(|step| !step.sql.contains("CREATE TABLE terminals"))
    );
    assert!(MIGRATIONS[8].sql.contains("CREATE TABLE terminals"));
    for untouched in ["TABLE minted_ids", "TABLE blocks", "DROP TABLE"] {
        assert!(!MIGRATIONS[8].sql.contains(untouched), "{untouched}");
    }
    // Step 10 adds the Agent blocks and their transcripts in tables of
    // their own, rebuilds `approvals`, which no table references, and adds
    // the origin Agent block of a query and an artifact, rebuilding neither
    // `blocks` nor the ledger.
    assert!(
        MIGRATIONS[..9]
            .iter()
            .all(|step| !step.sql.contains("agent") && !step.sql.contains("origin_block_id"))
    );
    for added in [
        "CREATE TABLE agents",
        "CREATE TABLE agent_transcript_items",
        "CREATE TABLE approvals_rebuilt",
        "DROP TABLE approvals;",
        "ALTER TABLE queries ADD COLUMN origin_block_id",
        "ALTER TABLE artifacts ADD COLUMN origin_block_id",
    ] {
        assert!(MIGRATIONS[9].sql.contains(added), "{added}");
    }
    for untouched in ["TABLE minted_ids", "TABLE blocks", "DROP TABLE queries"] {
        assert!(!MIGRATIONS[9].sql.contains(untouched), "{untouched}");
    }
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
fn a_version_2_store_with_data_is_migrated_to_the_current_version_with_its_data_intact() {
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
    assert_eq!(versions(&store), all_versions());
    assert_eq!(store.schema_version().unwrap(), i64::from(SCHEMA_VERSION));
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
fn a_version_3_store_with_data_is_migrated_to_version_4_with_its_data_intact() {
    let dir = scratch("version-3-data");
    let path = older_database(&dir, 3);
    let workspace = WorkspaceId::mint().unwrap();
    let session = SessionId::mint().unwrap();
    let source = SourceId::mint().unwrap();
    let block = BlockId::mint().unwrap();
    let events = [
        EventId::mint().unwrap(),
        EventId::mint().unwrap(),
        EventId::mint().unwrap(),
    ];
    let connection = Connection::open(&path).unwrap();
    for (id, kind) in [
        (workspace.as_str(), "ws"),
        (session.as_str(), "ses"),
        (source.as_str(), "src"),
        (block.as_str(), "blk"),
        (events[0].as_str(), "evt"),
        (events[1].as_str(), "evt"),
        (events[2].as_str(), "evt"),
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
             VALUES (?1, 'kept', 10, 10, 3)",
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
    connection
        .execute(
            "INSERT INTO sources (id, workspace_id, name, kind, location, credential, \
             created_at, updated_at) VALUES (?1, ?2, 'warehouse', 'sqlite', '/data/w.sqlite3', \
             NULL, 12, 12)",
            [source.as_str(), workspace.as_str()],
        )
        .unwrap();
    // A block written before artifacts could be deleted.
    let config = format!(
        r#"{{"statement":"SELECT 1","source_id":"{source}","route":"sqlite","max_rows":null,"max_batch_rows":null,"statement_timeout_ms":null}}"#
    );
    connection
        .execute(
            "INSERT INTO blocks (id, workspace_id, session_id, block_type, lifecycle, version, \
             config, source_id, artifact_id, created_at, updated_at) \
             VALUES (?1, ?2, ?3, 'sql', 'draft', 1, ?4, ?5, NULL, 13, 13)",
            [
                block.as_str(),
                workspace.as_str(),
                session.as_str(),
                config.as_str(),
                source.as_str(),
            ],
        )
        .unwrap();
    for (seq, (event, kind, subject)) in [
        (events[0].as_str(), "session.created", session.as_str()),
        (events[1].as_str(), "source.registered", source.as_str()),
        (events[2].as_str(), "block.created", block.as_str()),
    ]
    .into_iter()
    .enumerate()
    {
        connection
            .execute(
                "INSERT INTO events (id, workspace_id, seq, kind, subject_id, payload, recorded_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, '{}', 14)",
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
    connection
        .execute(
            "INSERT INTO idempotency_keys (key, fingerprint, response, workspace_id, seq, created_at) \
             VALUES ('key-source', 'register', '{}', ?1, 2, 14)",
            [workspace.as_str()],
        )
        .unwrap();
    // The step 1 queries and artifacts tables are in the database, empty: no
    // release ever wrote to them.
    for table in ["queries", "artifacts"] {
        let rows: i64 = connection
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(rows, 0, "{table}");
    }
    drop(connection);

    let store = Store::open(&dir).unwrap();
    assert_eq!(versions(&store), all_versions());
    assert!(versions(&store).contains(&4));
    assert_eq!(store.schema_version().unwrap(), i64::from(SCHEMA_VERSION));
    assert_eq!(
        store.applied_migrations().unwrap()[..3]
            .iter()
            .map(|step| step.applied_at)
            .collect::<Vec<_>>(),
        [1, 2, 3],
        "the recorded steps are kept"
    );

    let kept = store.workspace(&workspace).unwrap();
    assert_eq!((kept.name.as_str(), kept.last_seq), ("kept", 3));
    assert_eq!(store.sessions(&workspace).unwrap()[0].id, session);
    let sources = store.sources(&workspace).unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(
        (&sources[0].id, sources[0].name.as_str()),
        (&source, "warehouse")
    );
    let blocks = store.blocks(&workspace).unwrap();
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].id, block);
    assert!(
        matches!(&blocks[0].config, BlockConfig::Sql(sql) if sql.source_id.as_ref() == Some(&source))
    );
    let recorded: Vec<(EventId, u64)> = store
        .events(&workspace)
        .unwrap()
        .into_iter()
        .map(|event| (event.id, event.seq))
        .collect();
    assert_eq!(
        recorded,
        [
            (events[0].clone(), 1),
            (events[1].clone(), 2),
            (events[2].clone(), 3)
        ]
    );
    assert_eq!(
        store.keyed_response("key-source", "register").unwrap(),
        Some("{}".to_owned())
    );
    let snapshot = store.snapshot(&workspace).unwrap();
    assert!(snapshot.queries.is_empty());
    assert!(snapshot.artifacts.is_empty());

    // The migrated store queues a query on the kept block at the next
    // sequence number.
    let render = |committed: &Committed<Query>| Ok::<_, String>(committed.record.id.to_string());
    match store
        .start_query_keyed(&block, None, "key-run", "run", render)
        .unwrap()
    {
        KeyedWrite::Applied { committed, .. } => {
            assert_eq!(committed.record.state, ExecutionState::Queued);
            let event = committed.event.unwrap();
            assert_eq!((event.seq, event.kind), (4, EventKind::QueryQueued));
        }
        other => panic!("expected Applied, got {other:?}"),
    }
    assert_eq!(
        store.block(&block).unwrap().lifecycle,
        BlockLifecycle::Queued
    );
}

#[test]
fn a_version_4_store_with_data_is_migrated_to_version_5_with_its_data_intact() {
    let dir = scratch("version-4-data");
    let path = older_database(&dir, 4);
    let workspace = WorkspaceId::mint().unwrap();
    let session = SessionId::mint().unwrap();
    let source = SourceId::mint().unwrap();
    let sql_block = BlockId::mint().unwrap();
    let table_block = BlockId::mint().unwrap();
    let completed = QueryId::mint().unwrap();
    let failed = QueryId::mint().unwrap();
    let artifact = ArtifactId::mint().unwrap();
    let events: Vec<EventId> = (0..8).map(|_| EventId::mint().unwrap()).collect();
    let connection = Connection::open(&path).unwrap();
    let mut minted = vec![
        (workspace.to_string(), "ws"),
        (session.to_string(), "ses"),
        (source.to_string(), "src"),
        (sql_block.to_string(), "blk"),
        (table_block.to_string(), "blk"),
        (completed.to_string(), "qry"),
        (failed.to_string(), "qry"),
        (artifact.to_string(), "art"),
    ];
    minted.extend(events.iter().map(|event| (event.to_string(), "evt")));
    for (id, kind) in &minted {
        connection
            .execute(
                "INSERT INTO minted_ids (id, kind, minted_at) VALUES (?1, ?2, 10)",
                [id.as_str(), kind],
            )
            .unwrap();
    }
    connection
        .execute(
            "INSERT INTO workspaces (id, name, created_at, updated_at, last_seq) \
             VALUES (?1, 'kept', 10, 10, 8)",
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
    connection
        .execute(
            "INSERT INTO sources (id, workspace_id, name, kind, location, credential, \
             created_at, updated_at) VALUES (?1, ?2, 'warehouse', 'sqlite', '/data/w.sqlite3', \
             NULL, 12, 12)",
            [source.as_str(), workspace.as_str()],
        )
        .unwrap();
    let sql_config = format!(
        r#"{{"statement":"SELECT 1","source_id":"{source}","route":"sqlite","max_rows":null,"max_batch_rows":null,"statement_timeout_ms":null}}"#
    );
    let table_config = format!(
        r#"{{"artifact_id":"{artifact}","schema":[{{"name":"one","data_type":"Int64"}}],"row_count":1,"artifact_available":true}}"#
    );
    for (block, block_type, lifecycle, version, config, source_id, artifact_id) in [
        (
            sql_block.as_str(),
            "sql",
            "failed",
            5,
            sql_config.as_str(),
            Some(source.as_str()),
            None,
        ),
        (
            table_block.as_str(),
            "table",
            "completed",
            1,
            table_config.as_str(),
            None,
            Some(artifact.as_str()),
        ),
    ] {
        connection
            .execute(
                "INSERT INTO blocks (id, workspace_id, session_id, block_type, lifecycle, \
                 version, config, source_id, artifact_id, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 13, 20)",
                rusqlite::params![
                    block,
                    workspace.as_str(),
                    session.as_str(),
                    block_type,
                    lifecycle,
                    version,
                    config,
                    source_id,
                    artifact_id
                ],
            )
            .unwrap();
    }
    for (query, state, error, artifact_id, table_block_id, created_at, started_at) in [
        (
            completed.as_str(),
            "completed",
            None,
            Some(artifact.as_str()),
            Some(table_block.as_str()),
            14,
            Some(15),
        ),
        (
            failed.as_str(),
            "failed",
            Some(r#"{"code":"read_only","message":"the statement writes"}"#),
            None,
            None,
            17,
            None,
        ),
    ] {
        connection
            .execute(
                "INSERT INTO queries (id, workspace_id, session_id, block_id, source_id, \
                 statement, route, max_rows, statement_timeout_ms, execution_state, error, \
                 artifact_id, table_block_id, created_at, started_at, finished_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, 'SELECT 1', 'sqlite', 100, NULL, ?6, ?7, ?8, ?9, \
                 ?10, ?11, ?10 + 2, ?10 + 2)",
                rusqlite::params![
                    query,
                    workspace.as_str(),
                    session.as_str(),
                    sql_block.as_str(),
                    source.as_str(),
                    state,
                    error,
                    artifact_id,
                    table_block_id,
                    created_at,
                    started_at
                ],
            )
            .unwrap();
    }
    connection
        .execute(
            "INSERT INTO artifacts (id, workspace_id, query_id, block_id, content_type, \
             relative_path, schema, row_count, byte_size, batch_rows, truncated, retention, \
             provenance, execution, created_at) \
             VALUES (?1, ?2, ?3, ?4, 'application/vnd.apache.arrow.file', ?5, \
             '{\"fields\":[]}', 1, 512, '[1]', 0, 'keep_until_deleted', \
             '{\"source_id\":\"kept\"}', '{\"route\":\"sqlite\"}', 16)",
            rusqlite::params![
                artifact.as_str(),
                workspace.as_str(),
                completed.as_str(),
                table_block.as_str(),
                format!("artifacts/{completed}.arrow")
            ],
        )
        .unwrap();
    let recorded_events = [
        ("session.created", session.as_str()),
        ("source.registered", source.as_str()),
        ("block.created", sql_block.as_str()),
        ("query.queued", completed.as_str()),
        ("query.completed", completed.as_str()),
        ("artifact.created", artifact.as_str()),
        ("block.created", table_block.as_str()),
        ("query.failed", failed.as_str()),
    ];
    for (seq, (event, (kind, subject))) in events.iter().zip(recorded_events).enumerate() {
        connection
            .execute(
                "INSERT INTO events (id, workspace_id, seq, kind, subject_id, payload, recorded_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, '{}', 18)",
                rusqlite::params![
                    event.as_str(),
                    workspace.as_str(),
                    i64::try_from(seq + 1).unwrap(),
                    kind,
                    subject
                ],
            )
            .unwrap();
    }
    connection
        .execute(
            "INSERT INTO idempotency_keys (key, fingerprint, response, workspace_id, seq, created_at) \
             VALUES ('key-run', 'run', '{}', ?1, 4, 18)",
            [workspace.as_str()],
        )
        .unwrap();
    // The step 1 devices and enrollment_tokens tables are in the database,
    // empty: no release before version 5 wrote to them.
    for table in ["devices", "enrollment_tokens"] {
        let rows: i64 = connection
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(rows, 0, "{table}");
    }
    drop(connection);

    let store = Store::open(&dir).unwrap();
    assert_eq!(versions(&store), all_versions());
    assert_eq!(store.schema_version().unwrap(), i64::from(SCHEMA_VERSION));
    let applied = store.applied_migrations().unwrap();
    assert_eq!(
        applied[..4]
            .iter()
            .map(|step| step.applied_at)
            .collect::<Vec<_>>(),
        [1, 2, 3, 4],
        "the recorded steps are kept"
    );
    assert_eq!(applied[4].version, 5);
    assert!(applied[4].applied_at > 5, "{:?}", applied[4]);

    let kept = store.workspace(&workspace).unwrap();
    assert_eq!((kept.name.as_str(), kept.last_seq), ("kept", 8));
    assert_eq!(store.sessions(&workspace).unwrap()[0].id, session);
    assert_eq!(store.source(&source).unwrap().name, "warehouse");
    let blocks = store.blocks(&workspace).unwrap();
    assert_eq!(
        blocks
            .iter()
            .map(|block| (&block.id, block.lifecycle, block.version))
            .collect::<Vec<_>>(),
        [
            (&sql_block, BlockLifecycle::Failed, 5),
            (&table_block, BlockLifecycle::Completed, 1),
        ]
    );
    assert!(
        matches!(&blocks[1].config, BlockConfig::Table(table) if table.artifact_id == artifact)
    );

    let query = store.query(&completed).unwrap();
    assert_eq!(query.state, ExecutionState::Completed);
    assert_eq!(query.artifact_id.as_ref(), Some(&artifact));
    assert_eq!(query.table_block_id.as_ref(), Some(&table_block));
    assert_eq!(
        (query.created_at, query.started_at, query.finished_at),
        (14, Some(15), Some(16))
    );
    assert_eq!(query.max_rows, Some(100));
    let refused = store.query(&failed).unwrap();
    assert_eq!(refused.state, ExecutionState::Failed);
    assert_eq!(refused.started_at, None);
    assert_eq!(
        refused.error.map(|error| error.code),
        Some("read_only".to_owned())
    );

    let kept_artifact = store.artifact(&artifact).unwrap();
    assert_eq!(kept_artifact.query_id, completed);
    assert_eq!(kept_artifact.block_id, table_block);
    assert_eq!(
        kept_artifact.relative_path,
        format!("artifacts/{completed}.arrow")
    );
    assert_eq!(
        (
            kept_artifact.row_count,
            kept_artifact.byte_size,
            kept_artifact.batch_rows.as_slice()
        ),
        (1, 512, &[1_u64][..])
    );
    assert_eq!(store.workspace_artifact_bytes(&workspace).unwrap(), 512);

    let recorded: Vec<(EventId, u64, &str)> = store
        .events(&workspace)
        .unwrap()
        .into_iter()
        .map(|event| (event.id, event.seq, event.kind.as_str()))
        .collect();
    let expected: Vec<(EventId, u64, &str)> = events
        .iter()
        .zip(recorded_events)
        .enumerate()
        .map(|(index, (id, (kind, _)))| (id.clone(), u64::try_from(index + 1).unwrap(), kind))
        .collect();
    assert_eq!(recorded, expected);
    assert_eq!(
        store.keyed_response("key-run", "run").unwrap(),
        Some("{}".to_owned())
    );
    let snapshot = store.snapshot(&workspace).unwrap();
    assert_eq!(snapshot.seq(), 8);
    assert_eq!(snapshot.queries.len(), 2);
    assert_eq!(snapshot.artifacts.len(), 1);

    // The migrated store enrolls a device with a digest of its secret, and
    // still queues a query at the next sequence number.
    assert!(store.devices().unwrap().is_empty());
    let issued = store
        .issue_enrollment_token(std::time::Duration::from_secs(60))
        .unwrap();
    let enrolled = store
        .enroll_device(issued.token.as_str(), "laptop")
        .unwrap();
    assert_eq!(
        store.devices().unwrap(),
        std::slice::from_ref(&enrolled.device)
    );
    let render = |committed: &Committed<Query>| Ok::<_, String>(committed.record.id.to_string());
    match store
        .start_query_keyed(&sql_block, None, "key-again", "again", render)
        .unwrap()
    {
        KeyedWrite::Applied { committed, .. } => {
            let event = committed.event.unwrap();
            assert_eq!((event.seq, event.kind), (9, EventKind::QueryQueued));
        }
        other => panic!("expected Applied, got {other:?}"),
    }
}

#[test]
fn a_version_5_store_with_data_is_migrated_to_version_6_and_its_queries_and_artifacts_have_no_attribution()
 {
    let dir = scratch("version-5-data");
    let path = older_database(&dir, 5);
    let workspace = WorkspaceId::mint().unwrap();
    let session = SessionId::mint().unwrap();
    let source = SourceId::mint().unwrap();
    let sql_block = BlockId::mint().unwrap();
    let table_block = BlockId::mint().unwrap();
    let query = QueryId::mint().unwrap();
    let artifact = ArtifactId::mint().unwrap();
    let connection = Connection::open(&path).unwrap();
    for (id, kind) in [
        (workspace.as_str(), "ws"),
        (session.as_str(), "ses"),
        (source.as_str(), "src"),
        (sql_block.as_str(), "blk"),
        (table_block.as_str(), "blk"),
        (query.as_str(), "qry"),
        (artifact.as_str(), "art"),
    ] {
        connection
            .execute(
                "INSERT INTO minted_ids (id, kind, minted_at) VALUES (?1, ?2, 10)",
                [id, kind],
            )
            .unwrap();
    }
    connection
        .execute_batch(&format!(
            "INSERT INTO workspaces (id, name, created_at, updated_at, last_seq) \
             VALUES ('{workspace}', 'kept', 10, 10, 0);
             INSERT INTO sessions (id, workspace_id, state, created_at, closed_at) \
             VALUES ('{session}', '{workspace}', 'open', 11, NULL);
             INSERT INTO sources (id, workspace_id, name, kind, location, credential, \
             created_at, updated_at) VALUES ('{source}', '{workspace}', 'warehouse', 'sqlite', \
             '/data/w.sqlite3', NULL, 12, 12);
             INSERT INTO blocks (id, workspace_id, session_id, block_type, lifecycle, version, \
             config, source_id, artifact_id, created_at, updated_at) \
             VALUES ('{sql_block}', '{workspace}', '{session}', 'sql', 'completed', 4, \
             '{{\"statement\":\"SELECT 1\",\"source_id\":\"{source}\"}}', '{source}', NULL, 13, 16);
             INSERT INTO blocks (id, workspace_id, session_id, block_type, lifecycle, version, \
             config, source_id, artifact_id, created_at, updated_at) \
             VALUES ('{table_block}', '{workspace}', '{session}', 'table', 'completed', 1, \
             '{{\"artifact_id\":\"{artifact}\",\"schema\":[],\"row_count\":1,\
             \"artifact_available\":true}}', NULL, '{artifact}', 16, 16);
             INSERT INTO queries (id, workspace_id, session_id, block_id, source_id, statement, \
             route, max_rows, statement_timeout_ms, execution_state, error, artifact_id, \
             table_block_id, created_at, started_at, finished_at, updated_at) \
             VALUES ('{query}', '{workspace}', '{session}', '{sql_block}', '{source}', \
             'SELECT 1', 'sqlite', NULL, NULL, 'completed', NULL, '{artifact}', '{table_block}', \
             14, 15, 16, 16);
             INSERT INTO artifacts (id, workspace_id, query_id, block_id, content_type, \
             relative_path, schema, row_count, byte_size, batch_rows, truncated, retention, \
             provenance, execution, created_at) \
             VALUES ('{artifact}', '{workspace}', '{query}', '{table_block}', \
             'application/vnd.apache.arrow.file', 'artifacts/{query}.arrow', '[]', 1, 512, \
             '[1]', 0, 'keep_until_deleted', '{{}}', '{{}}', 16);"
        ))
        .unwrap();
    drop(connection);

    // The export reads a copy it does not migrate: a version 5 one has no
    // attribution column, and its artifacts read with none.
    let recorded = Store::recorded_artifacts(&path).unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].id, artifact);
    assert_eq!(recorded[0].attribution, None);

    let store = Store::open(&dir).unwrap();
    assert_eq!(versions(&store), all_versions());
    assert_eq!(store.schema_version().unwrap(), i64::from(SCHEMA_VERSION));
    let applied = store.applied_migrations().unwrap();
    assert_eq!(
        applied[..5]
            .iter()
            .map(|step| step.applied_at)
            .collect::<Vec<_>>(),
        [1, 2, 3, 4, 5],
        "the recorded steps are kept"
    );
    assert!(applied[5].applied_at > 6, "{:?}", applied[5]);

    let kept = store.query(&query).unwrap();
    assert_eq!(kept.state, ExecutionState::Completed);
    assert_eq!(kept.artifact_id.as_ref(), Some(&artifact));
    assert_eq!(kept.attribution, None);
    let kept_artifact = store.artifact(&artifact).unwrap();
    assert_eq!(kept_artifact.query_id, query);
    assert_eq!(kept_artifact.byte_size, 512);
    assert_eq!(kept_artifact.attribution, None);
    let snapshot = store.snapshot(&workspace).unwrap();
    assert_eq!(snapshot.queries[0].attribution, None);
    assert_eq!(snapshot.artifacts[0].attribution, None);
    assert_eq!(
        Store::recorded_artifacts(&dir.join(DATABASE_FILE)).unwrap(),
        [kept_artifact]
    );
}

#[test]
fn a_version_6_store_with_data_is_migrated_to_version_7_and_its_workspaces_run_under_the_default_policy()
 {
    let dir = scratch("version-6-data");
    let path = older_database(&dir, 6);
    let workspace = WorkspaceId::mint().unwrap();
    let source = SourceId::mint().unwrap();
    let connection = Connection::open(&path).unwrap();
    for (id, kind) in [(workspace.as_str(), "ws"), (source.as_str(), "src")] {
        connection
            .execute(
                "INSERT INTO minted_ids (id, kind, minted_at) VALUES (?1, ?2, 10)",
                [id, kind],
            )
            .unwrap();
    }
    connection
        .execute_batch(&format!(
            "INSERT INTO workspaces (id, name, created_at, updated_at, last_seq) \
             VALUES ('{workspace}', 'kept', 10, 10, 4);
             INSERT INTO sources (id, workspace_id, name, kind, location, credential, \
             created_at, updated_at) VALUES ('{source}', '{workspace}', 'warehouse', 'sqlite', \
             '/data/w.sqlite3', NULL, 12, 12);"
        ))
        .unwrap();
    drop(connection);

    let store = Store::open(&dir).unwrap();
    assert_eq!(versions(&store), all_versions());
    assert_eq!(store.schema_version().unwrap(), i64::from(SCHEMA_VERSION));
    let applied = store.applied_migrations().unwrap();
    assert_eq!(
        applied[..6]
            .iter()
            .map(|step| step.applied_at)
            .collect::<Vec<_>>(),
        [1, 2, 3, 4, 5, 6],
        "the recorded steps are kept"
    );
    assert!(applied[6].applied_at > 7, "{:?}", applied[6]);

    // The workspace has no policy of its own, so it runs under the default.
    assert_eq!(store.query_policy(&workspace).unwrap(), None);
    let kept = store.workspace(&workspace).unwrap();
    assert_eq!((kept.name.as_str(), kept.last_seq), ("kept", 4));

    // A policy set on the migrated store is read back, records no event and
    // moves no sequence; resetting it brings the default back.
    let policy = QueryPolicy {
        max_rows: 3,
        max_result_bytes: 65_536,
        statement_timeout_ms: 250,
        allowed_source_ids: Some(vec![source.clone()]),
    };
    store.set_query_policy(&workspace, &policy).unwrap();
    assert_eq!(store.query_policy(&workspace).unwrap(), Some(policy));
    assert_eq!(store.workspace(&workspace).unwrap().last_seq, 4);
    assert!(store.events(&workspace).unwrap().is_empty());
    assert!(store.reset_query_policy(&workspace).unwrap());
    assert!(!store.reset_query_policy(&workspace).unwrap());
    assert_eq!(store.query_policy(&workspace).unwrap(), None);
}

#[test]
fn a_version_7_store_with_data_is_migrated_to_version_8_with_its_data_intact() {
    let dir = scratch("version-7-data");
    let path = older_database(&dir, 7);
    let workspace = WorkspaceId::mint().unwrap();
    let session = SessionId::mint().unwrap();
    let source = SourceId::mint().unwrap();
    let device = DeviceId::mint().unwrap();
    let revoked = DeviceId::mint().unwrap();
    let events = [EventId::mint().unwrap(), EventId::mint().unwrap()];
    let connection = Connection::open(&path).unwrap();
    for (id, kind) in [
        (workspace.as_str(), "ws"),
        (session.as_str(), "ses"),
        (source.as_str(), "src"),
        (device.as_str(), "dev"),
        (revoked.as_str(), "dev"),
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
    let hash = "x'0000000000000000000000000000000000000000000000000000000000000000'";
    connection
        .execute_batch(&format!(
            "INSERT INTO workspaces (id, name, created_at, updated_at, last_seq) \
             VALUES ('{workspace}', 'kept', 10, 10, 2);
             INSERT INTO sessions (id, workspace_id, state, created_at, closed_at) \
             VALUES ('{session}', '{workspace}', 'open', 11, NULL);
             INSERT INTO sources (id, workspace_id, name, kind, location, credential, \
             created_at, updated_at) VALUES ('{source}', '{workspace}', 'warehouse', 'sqlite', \
             '/data/w.sqlite3', NULL, 12, 12);
             INSERT INTO events (id, workspace_id, seq, kind, subject_id, payload, recorded_at) \
             VALUES ('{event_1}', '{workspace}', 1, 'workspace.created', '{workspace}', \
             '{{\"name\":\"kept\"}}', 10);
             INSERT INTO events (id, workspace_id, seq, kind, subject_id, payload, recorded_at) \
             VALUES ('{event_2}', '{workspace}', 2, 'session.created', '{session}', '{{}}', 11);
             INSERT INTO devices (id, name, enrolled_at, revoked_at, secret_hash) \
             VALUES ('{device}', 'laptop', 13, NULL, {hash});
             INSERT INTO devices (id, name, enrolled_at, revoked_at, secret_hash) \
             VALUES ('{revoked}', 'lost phone', 14, 15, {hash});
             INSERT INTO workspace_query_policies (workspace_id, max_rows, max_result_bytes, \
             statement_timeout_ms, allowed_source_ids, updated_at) \
             VALUES ('{workspace}', 3, 65536, 250, '[\"{source}\"]', 16);",
            event_1 = events[0],
            event_2 = events[1],
        ))
        .unwrap();
    drop(connection);

    let store = Store::open(&dir).unwrap();
    assert_eq!(versions(&store), all_versions());
    assert_eq!(store.schema_version().unwrap(), i64::from(SCHEMA_VERSION));
    let applied = store.applied_migrations().unwrap();
    assert_eq!(
        applied[..7]
            .iter()
            .map(|step| step.applied_at)
            .collect::<Vec<_>>(),
        [1, 2, 3, 4, 5, 6, 7],
        "the recorded steps are kept"
    );
    assert!(applied[7].applied_at > 8, "{:?}", applied[7]);

    // The workspace, its session, its events and its query policy are kept.
    let kept = store.workspace(&workspace).unwrap();
    assert_eq!((kept.name.as_str(), kept.last_seq), ("kept", 2));
    assert_eq!(store.session(&session).unwrap().state, SessionState::Open);
    let recorded: Vec<(EventId, u64, EventKind)> = store
        .events(&workspace)
        .unwrap()
        .into_iter()
        .map(|event| (event.id, event.seq, event.kind))
        .collect();
    assert_eq!(
        recorded,
        [
            (events[0].clone(), 1, EventKind::WorkspaceCreated),
            (events[1].clone(), 2, EventKind::SessionCreated),
        ]
    );
    assert_eq!(
        store.query_policy(&workspace).unwrap(),
        Some(QueryPolicy {
            max_rows: 3,
            max_result_bytes: 65_536,
            statement_timeout_ms: 250,
            allowed_source_ids: Some(vec![source.clone()]),
        })
    );

    // The devices are kept, without a terminal input grant.
    assert_eq!(
        store.devices().unwrap(),
        [
            Device {
                id: device.clone(),
                name: "laptop".to_owned(),
                enrolled_at: 13,
                revoked_at: None,
                terminal_input_granted_at: None,
            },
            Device {
                id: revoked.clone(),
                name: "lost phone".to_owned(),
                enrolled_at: 14,
                revoked_at: Some(15),
                terminal_input_granted_at: None,
            },
        ]
    );
    assert!(
        store
            .devices()
            .unwrap()
            .iter()
            .all(|device| !device.holds_terminal_input())
    );

    // The workspace has no approval and runs under the default approval
    // policy.
    assert!(store.approvals(&workspace, false).unwrap().is_empty());
    assert!(store.pending_approvals().unwrap().is_empty());
    assert_eq!(store.approval_policy(&workspace).unwrap(), None);

    // The migrated store takes an approval, its decision and its events,
    // which continue the workspace's sequence.
    let requested = match store
        .request_approval_keyed(
            &session,
            &NewApproval {
                requester: json!({"kind": "agent", "principal": {"type": "local_owner"}}),
                block_id: None,
                action: json!({"kind": "semantic_correction"}),
                timeout_ms: 300_000,
            },
            "migrated-approval",
            "fingerprint",
            |_| Ok::<_, String>("{}".to_owned()),
        )
        .unwrap()
    {
        KeyedWrite::Applied { committed, .. } => committed,
        other => panic!("expected Applied, got {other:?}"),
    };
    assert_eq!(requested.event.as_ref().map(|event| event.seq), Some(3));
    let SettleOutcome::Settled(settled) = store
        .settle_approval(
            &requested.record.id,
            Settlement::Denied,
            &ApprovalDecider::LocalOwner,
            requested.record.requested_at + 1,
        )
        .unwrap()
    else {
        panic!("expected the approval to settle");
    };
    assert_eq!(settled.record.state, ApprovalState::Denied);
    assert_eq!(settled.event.as_ref().map(|event| event.seq), Some(4));
    assert_eq!(store.workspace(&workspace).unwrap().last_seq, 4);
}

#[test]
fn a_version_8_store_with_data_is_migrated_to_version_9_with_its_data_intact() {
    let dir = scratch("version-8-data");
    let path = older_database(&dir, 8);
    let workspace = WorkspaceId::mint().unwrap();
    let session = SessionId::mint().unwrap();
    let source = SourceId::mint().unwrap();
    let block = BlockId::mint().unwrap();
    let device = DeviceId::mint().unwrap();
    let approval = ApprovalId::mint().unwrap();
    let events = [
        EventId::mint().unwrap(),
        EventId::mint().unwrap(),
        EventId::mint().unwrap(),
    ];
    let config = BlockConfig::Sql(SqlBlock {
        statement: "SELECT 1".to_owned(),
        source_id: Some(source.clone()),
        route: None,
        limits: BlockLimits::default(),
    });
    let connection = Connection::open(&path).unwrap();
    for (id, kind) in [
        (workspace.as_str(), "ws"),
        (session.as_str(), "ses"),
        (source.as_str(), "src"),
        (block.as_str(), "blk"),
        (device.as_str(), "dev"),
        (events[0].as_str(), "evt"),
        (events[1].as_str(), "evt"),
        (events[2].as_str(), "evt"),
    ] {
        connection
            .execute(
                "INSERT INTO minted_ids (id, kind, minted_at) VALUES (?1, ?2, 10)",
                [id, kind],
            )
            .unwrap();
    }
    let hash = "x'0000000000000000000000000000000000000000000000000000000000000000'";
    connection
        .execute_batch(&format!(
            "INSERT INTO workspaces (id, name, created_at, updated_at, last_seq) \
             VALUES ('{workspace}', 'kept', 10, 10, 3);
             INSERT INTO sessions (id, workspace_id, state, created_at, closed_at) \
             VALUES ('{session}', '{workspace}', 'open', 11, NULL);
             INSERT INTO sources (id, workspace_id, name, kind, location, credential, \
             created_at, updated_at) VALUES ('{source}', '{workspace}', 'warehouse', 'sqlite', \
             '/data/w.sqlite3', NULL, 12, 12);
             INSERT INTO blocks (id, workspace_id, session_id, block_type, lifecycle, version, \
             config, source_id, artifact_id, created_at, updated_at) VALUES ('{block}', \
             '{workspace}', '{session}', 'sql', 'draft', 1, '{config}', '{source}', NULL, 13, 13);
             INSERT INTO events (id, workspace_id, seq, kind, subject_id, payload, recorded_at) \
             VALUES ('{event_1}', '{workspace}', 1, 'workspace.created', '{workspace}', \
             '{{\"name\":\"kept\"}}', 10);
             INSERT INTO events (id, workspace_id, seq, kind, subject_id, payload, recorded_at) \
             VALUES ('{event_2}', '{workspace}', 2, 'session.created', '{session}', '{{}}', 11);
             INSERT INTO events (id, workspace_id, seq, kind, subject_id, payload, recorded_at) \
             VALUES ('{event_3}', '{workspace}', 3, 'block.created', '{block}', '{{}}', 13);
             INSERT INTO devices (id, name, enrolled_at, revoked_at, secret_hash, \
             terminal_input_granted_at) VALUES ('{device}', 'laptop', 14, NULL, {hash}, 15);
             INSERT INTO approvals (id, workspace_id, session_id, requester, block_id, \
             action_kind, action, state, decided_by, requested_at, expires_at, decided_at) \
             VALUES ('{approval}', '{workspace}', '{session}', '{{\"kind\":\"agent\"}}', \
             '{block}', 'semantic_correction', '{{\"kind\":\"semantic_correction\"}}', \
             'pending', NULL, 16, 9999999999999, NULL);",
            config = config.to_value(),
            event_1 = events[0],
            event_2 = events[1],
            event_3 = events[2],
        ))
        .unwrap();
    drop(connection);

    let store = Store::open(&dir).unwrap();
    assert_eq!(versions(&store), all_versions());
    assert_eq!(store.schema_version().unwrap(), i64::from(SCHEMA_VERSION));
    let applied = store.applied_migrations().unwrap();
    assert_eq!(
        applied[..8]
            .iter()
            .map(|step| step.applied_at)
            .collect::<Vec<_>>(),
        [1, 2, 3, 4, 5, 6, 7, 8],
        "the recorded steps are kept"
    );
    assert!(applied[8].applied_at > 9, "{:?}", applied[8]);

    // The workspace, its session, its SQL block, its events, the device's
    // grant and the pending approval are kept.
    let kept = store.workspace(&workspace).unwrap();
    assert_eq!((kept.name.as_str(), kept.last_seq), ("kept", 3));
    assert_eq!(store.session(&session).unwrap().state, SessionState::Open);
    let stored = store.block(&block).unwrap();
    assert_eq!(
        (&stored.config, stored.lifecycle, stored.version),
        (&config, BlockLifecycle::Draft, 1)
    );
    let recorded: Vec<(EventId, u64, EventKind)> = store
        .events(&workspace)
        .unwrap()
        .into_iter()
        .map(|event| (event.id, event.seq, event.kind))
        .collect();
    assert_eq!(
        recorded,
        [
            (events[0].clone(), 1, EventKind::WorkspaceCreated),
            (events[1].clone(), 2, EventKind::SessionCreated),
            (events[2].clone(), 3, EventKind::BlockCreated),
        ]
    );
    let devices = store.devices().unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].terminal_input_granted_at, Some(15));
    assert!(devices[0].holds_terminal_input());
    let approvals = store.approvals(&workspace, false).unwrap();
    assert_eq!(approvals.len(), 1);
    assert_eq!(approvals[0].id, approval);
    assert_eq!(approvals[0].state, ApprovalState::Pending);

    // The workspace has no terminal, and its snapshot only its SQL block.
    assert!(store.terminals(&workspace).unwrap().is_empty());
    let snapshot = store.snapshot(&workspace).unwrap();
    assert_eq!(snapshot.blocks, std::slice::from_ref(&stored));
    assert_eq!(snapshot.seq(), 3);

    // The migrated store takes a terminal and its end, whose events continue
    // the workspace's sequence, and its snapshot lists the terminal's block
    // after the older SQL block.
    let created = match store
        .create_terminal_keyed(
            &session,
            &NewTerminal {
                command: "/bin/sh".to_owned(),
                args: vec!["-c".to_owned(), "exit 3".to_owned()],
                working_directory: "/".to_owned(),
                env_names: vec!["PATH".to_owned()],
                size: TerminalSize { rows: 24, cols: 80 },
                scrollback_max_bytes: 4096,
            },
            "migrated-terminal",
            "fingerprint",
            |_| Ok::<_, String>("{}".to_owned()),
        )
        .unwrap()
    {
        KeyedWrite::Applied { committed, .. } => committed,
        other => panic!("expected Applied, got {other:?}"),
    };
    assert_eq!(created.event.as_ref().map(|event| event.seq), Some(4));
    let terminal = created.record;
    assert!(terminal.id.as_str().starts_with("blk_"));
    let exited = store
        .exit_terminal(&terminal.id, TerminalExitStatus::Code(3), 0)
        .unwrap();
    assert_eq!(exited.record.state, TerminalState::Exited);
    assert_eq!(exited.event.as_ref().map(|event| event.seq), Some(5));
    let snapshot = store.snapshot(&workspace).unwrap();
    assert_eq!(snapshot.seq(), 5);
    assert_eq!(snapshot.blocks, [stored, exited.record.block()]);
    assert_eq!(snapshot.blocks[1].block_type(), BlockType::Terminal);
    assert_eq!(snapshot.blocks[1].lifecycle, BlockLifecycle::Exited);
}

#[test]
fn a_version_9_store_with_data_is_migrated_to_version_10_with_its_data_intact() {
    let dir = scratch("version-9-data");
    let path = older_database(&dir, 9);
    let workspace = WorkspaceId::mint().unwrap();
    let session = SessionId::mint().unwrap();
    let source = SourceId::mint().unwrap();
    let block = BlockId::mint().unwrap();
    let terminal = BlockId::mint().unwrap();
    let query = QueryId::mint().unwrap();
    let artifact = ArtifactId::mint().unwrap();
    let approvals = [ApprovalId::mint().unwrap(), ApprovalId::mint().unwrap()];
    let events = [
        EventId::mint().unwrap(),
        EventId::mint().unwrap(),
        EventId::mint().unwrap(),
    ];
    let config = BlockConfig::Sql(SqlBlock {
        statement: "SELECT 1".to_owned(),
        source_id: Some(source.clone()),
        route: None,
        limits: BlockLimits::default(),
    });
    let connection = Connection::open(&path).unwrap();
    for (id, kind) in [
        (workspace.as_str(), "ws"),
        (session.as_str(), "ses"),
        (source.as_str(), "src"),
        (block.as_str(), "blk"),
        (terminal.as_str(), "blk"),
        (query.as_str(), "qry"),
        (artifact.as_str(), "art"),
        (events[0].as_str(), "evt"),
        (events[1].as_str(), "evt"),
        (events[2].as_str(), "evt"),
    ] {
        connection
            .execute(
                "INSERT INTO minted_ids (id, kind, minted_at) VALUES (?1, ?2, 10)",
                [id, kind],
            )
            .unwrap();
    }
    let attribution = r#"{"kind":"agent","principal":{"type":"local_owner"}}"#;
    connection
        .execute_batch(&format!(
            "INSERT INTO workspaces (id, name, created_at, updated_at, last_seq) \
             VALUES ('{workspace}', 'kept', 10, 10, 3);
             INSERT INTO sessions (id, workspace_id, state, created_at, closed_at) \
             VALUES ('{session}', '{workspace}', 'open', 11, NULL);
             INSERT INTO sources (id, workspace_id, name, kind, location, credential, \
             created_at, updated_at) VALUES ('{source}', '{workspace}', 'warehouse', 'sqlite', \
             '/data/w.sqlite3', NULL, 12, 12);
             INSERT INTO blocks (id, workspace_id, session_id, block_type, lifecycle, version, \
             config, source_id, artifact_id, created_at, updated_at) VALUES ('{block}', \
             '{workspace}', '{session}', 'sql', 'completed', 3, '{config}', '{source}', NULL, \
             13, 13);
             INSERT INTO queries (id, workspace_id, session_id, block_id, source_id, statement, \
             execution_state, artifact_id, created_at, started_at, finished_at, updated_at, \
             attribution) VALUES ('{query}', '{workspace}', '{session}', '{block}', '{source}', \
             'SELECT 1', 'completed', '{artifact}', 14, 14, 15, 15, '{attribution}');
             INSERT INTO artifacts (id, workspace_id, query_id, block_id, content_type, \
             relative_path, schema, row_count, byte_size, batch_rows, truncated, retention, \
             provenance, execution, created_at, attribution) VALUES ('{artifact}', \
             '{workspace}', '{query}', '{block}', 'application/vnd.apache.arrow.file', \
             'artifacts/{artifact}.arrow', '{{}}', 1, 10, '[1]', 0, 'until_deleted', '{{}}', \
             '{{}}', 15, '{attribution}');
             INSERT INTO terminals (id, workspace_id, session_id, lifecycle, version, command, \
             args, working_directory, env_names, size_rows, size_cols, scrollback_max_bytes, \
             state, exit_code, exit_reason, final_output_offset, created_at, updated_at, \
             ended_at) VALUES ('{terminal}', '{workspace}', '{session}', 'exited', 2, 'sh', \
             '[]', '/', '[]', 24, 80, 4096, 'exited', 0, 'process_exited', 7, 16, 17, 17);
             INSERT INTO events (id, workspace_id, seq, kind, subject_id, payload, recorded_at) \
             VALUES ('{event_1}', '{workspace}', 1, 'workspace.created', '{workspace}', \
             '{{\"name\":\"kept\"}}', 10);
             INSERT INTO events (id, workspace_id, seq, kind, subject_id, payload, recorded_at) \
             VALUES ('{event_2}', '{workspace}', 2, 'session.created', '{session}', '{{}}', 11);
             INSERT INTO events (id, workspace_id, seq, kind, subject_id, payload, recorded_at) \
             VALUES ('{event_3}', '{workspace}', 3, 'block.created', '{block}', '{{}}', 13);
             INSERT INTO approvals (id, workspace_id, session_id, requester, block_id, \
             action_kind, action, state, decided_by, requested_at, expires_at, decided_at) \
             VALUES ('{approval_1}', '{workspace}', '{session}', '{{\"kind\":\"agent\"}}', \
             '{block}', 'semantic_correction', '{{\"kind\":\"semantic_correction\"}}', \
             'pending', NULL, 18, 9999999999999, NULL);
             INSERT INTO approvals (id, workspace_id, session_id, requester, block_id, \
             action_kind, action, state, decided_by, requested_at, expires_at, decided_at) \
             VALUES ('{approval_2}', '{workspace}', '{session}', '{{\"kind\":\"agent\"}}', \
             NULL, 'semantic_correction', '{{\"kind\":\"semantic_correction\"}}', \
             'denied', '{{\"kind\":\"timeout\"}}', 18, 19, 19);",
            config = config.to_value(),
            event_1 = events[0],
            event_2 = events[1],
            event_3 = events[2],
            approval_1 = approvals[0],
            approval_2 = approvals[1],
        ))
        .unwrap();
    drop(connection);
    // A copy that no migration touches reads its artifact with no origin.
    let unmigrated = dir.join("version-9.sqlite3");
    fs::copy(&path, &unmigrated).unwrap();
    let recorded = Store::recorded_artifacts(&unmigrated).unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].origin_block_id, None);
    assert!(recorded[0].attribution.is_some());

    let store = Store::open(&dir).unwrap();
    assert_eq!(versions(&store), all_versions());
    assert_eq!(store.schema_version().unwrap(), 10);
    let applied = store.applied_migrations().unwrap();
    assert_eq!(
        applied[..9]
            .iter()
            .map(|step| step.applied_at)
            .collect::<Vec<_>>(),
        [1, 2, 3, 4, 5, 6, 7, 8, 9],
        "the recorded steps are kept"
    );
    assert!(applied[9].applied_at > 10, "{:?}", applied[9]);
    assert!(
        !store
            .table_names()
            .unwrap()
            .contains(&"approvals_rebuilt".to_owned())
    );

    // The workspace, its blocks, its query and artifact, which have no
    // origin, its terminal and its approvals, in their order, are kept.
    let kept = store.workspace(&workspace).unwrap();
    assert_eq!((kept.name.as_str(), kept.last_seq), ("kept", 3));
    let stored = store.block(&block).unwrap();
    assert_eq!(
        (&stored.config, stored.lifecycle, stored.version),
        (&config, BlockLifecycle::Completed, 3)
    );
    let stored_query = store.query(&query).unwrap();
    assert_eq!(stored_query.state, ExecutionState::Completed);
    assert!(stored_query.attribution.is_some());
    assert_eq!(stored_query.origin_block_id, None);
    let stored_artifact = store.artifact(&artifact).unwrap();
    assert_eq!(stored_artifact.origin_block_id, None);
    assert_eq!(stored_artifact.attribution, recorded[0].attribution.clone());
    let stored_terminal = store.terminal(&terminal).unwrap();
    assert_eq!(
        (stored_terminal.state, stored_terminal.final_output_offset),
        (TerminalState::Exited, Some(7))
    );
    let listed = store.approvals(&workspace, false).unwrap();
    assert_eq!(
        listed
            .iter()
            .map(|approval| (approval.id.clone(), approval.state))
            .collect::<Vec<_>>(),
        [
            (approvals[0].clone(), ApprovalState::Pending),
            (approvals[1].clone(), ApprovalState::Denied),
        ]
    );
    assert_eq!(listed[0].block_id.as_ref(), Some(&block));
    assert_eq!(listed[1].decided_by, Some(ApprovalDecider::Timeout));
    assert!(store.agents(&workspace).unwrap().is_empty());
    let snapshot = store.snapshot(&workspace).unwrap();
    assert_eq!(snapshot.seq(), 3);
    assert_eq!(snapshot.blocks, [stored.clone(), stored_terminal.block()]);

    // The rebuilt approvals table keeps its rules.
    let connection = Connection::open(&path).unwrap();
    let refused = connection
        .execute("DELETE FROM approvals", [])
        .unwrap_err()
        .to_string();
    assert!(refused.contains("approvals are never deleted"), "{refused}");
    let refused = connection
        .execute(
            "UPDATE approvals SET state = 'pending', decided_by = NULL, decided_at = NULL \
             WHERE id = ?1",
            [approvals[1].as_str()],
        )
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("a settled approval is never changed"),
        "{refused}"
    );
    assert_eq!(
        index_columns(&connection, "approvals_pending_by_expiry"),
        ["expires_at"]
    );
    drop(connection);

    // The migrated store takes an Agent block, whose events continue the
    // workspace's sequence, an approval of its tool permission, which
    // belongs to it, and an agent query it made; the pending approval of
    // version 9 is still decided.
    let agent = match store
        .create_agent_keyed(
            &session,
            &NewAgent {
                creator: Principal::LocalOwner,
                message: "How many rows?".to_owned(),
            },
            "migrated-agent",
            "fingerprint",
            |_| Ok::<_, String>("{}".to_owned()),
        )
        .unwrap()
    {
        KeyedWrite::Applied { committed, .. } => {
            assert_eq!(
                committed
                    .events
                    .iter()
                    .map(|event| event.seq)
                    .collect::<Vec<_>>(),
                [4, 5]
            );
            committed.record
        }
        other => panic!("expected Applied, got {other:?}"),
    };
    let permission = match store
        .request_agent_permission_keyed(
            &agent.id,
            &NewAgentPermission {
                tool_use_id: "toolu_01".to_owned(),
                tool: "Bash".to_owned(),
                input: BoundedText::new("{}", 16),
                decision: AgentPermissionDecision::NeedsApproval {
                    requester: json!({"kind": "agent"}),
                    timeout_ms: 300_000,
                },
            },
            "migrated-permission",
            "fingerprint",
            |_| Ok::<_, String>("{}".to_owned()),
        )
        .unwrap()
    {
        KeyedWrite::Applied { committed, .. } => committed.record,
        other => panic!("expected Applied, got {other:?}"),
    };
    let requested = permission.approval.unwrap();
    assert_eq!(requested.block_id.as_ref(), Some(&agent.id));
    assert_eq!(store.approvals(&workspace, false).unwrap().len(), 3);
    assert!(matches!(
        store
            .settle_approval(
                &approvals[0],
                Settlement::Approved,
                &ApprovalDecider::LocalOwner,
                20,
            )
            .unwrap(),
        SettleOutcome::Settled(_)
    ));
    let queued = match store
        .queue_agent_query_keyed(
            &session,
            NewAgentQuery {
                sql: SqlBlock {
                    statement: "SELECT 2".to_owned(),
                    source_id: Some(source),
                    route: None,
                    limits: BlockLimits::default(),
                },
                route: None,
                attribution: json!({"kind": "agent"}),
                origin_block_id: Some(agent.id.clone()),
            },
            "migrated-query",
            "fingerprint",
            |_| Ok::<_, String>("{}".to_owned()),
        )
        .unwrap()
    {
        KeyedWrite::Applied { committed, .. } => committed.record.query,
        other => panic!("expected Applied, got {other:?}"),
    };
    assert_eq!(queued.origin_block_id, Some(agent.id.clone()));
    let snapshot = store.snapshot(&workspace).unwrap();
    assert_eq!(snapshot.blocks[2], store.agent(&agent.id).unwrap().block());
    assert_eq!(snapshot.blocks[2].block_type(), BlockType::Agent);
}

/// Whether `result` is a refusal by a constraint or a trigger of the
/// schema, not an error of the statement itself.
fn violates(result: rusqlite::Result<usize>) -> bool {
    matches!(
        result,
        Err(rusqlite::Error::SqliteFailure(error, _))
            if error.code == rusqlite::ErrorCode::ConstraintViolation
    )
}

#[test]
fn the_agent_tables_keep_each_block_and_its_transcript_in_order() {
    let dir = scratch("agents-shape");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("agents").unwrap().record.id;
    let other_workspace = store.create_workspace("other").unwrap().record.id;
    let session = store.create_session(&workspace).unwrap().record.id;
    let other_session = store.create_session(&workspace).unwrap().record.id;
    let connection = Connection::open(dir.join(DATABASE_FILE)).unwrap();
    connection
        .pragma_update(None, "foreign_keys", true)
        .unwrap();
    assert_eq!(
        columns(&connection, "agents"),
        expected_columns(&[
            ("id", "TEXT", true),
            ("workspace_id", "TEXT", true),
            ("session_id", "TEXT", true),
            ("creator", "TEXT", true),
            ("lifecycle", "TEXT", true),
            ("version", "INTEGER", true),
            ("state", "TEXT", true),
            ("state_reason", "TEXT", false),
            ("claude_code_session_id", "TEXT", false),
            ("last_turn", "TEXT", false),
            ("transcript_len", "INTEGER", true),
            ("created_at", "INTEGER", true),
            ("updated_at", "INTEGER", true),
        ])
    );
    assert_eq!(
        columns(&connection, "agent_transcript_items"),
        expected_columns(&[
            ("block_id", "TEXT", true),
            ("item_index", "INTEGER", true),
            ("kind", "TEXT", true),
            ("entry", "TEXT", true),
            ("truncated", "INTEGER", true),
            ("recorded_at", "INTEGER", true),
        ])
    );
    assert_eq!(
        index_columns(&connection, "agents_by_workspace"),
        ["workspace_id", "created_at"]
    );
    assert_eq!(index_columns(&connection, "agents_running"), ["created_at"]);

    // An Agent block's ID is a block ID minted into the ledger.
    let mint_block = || {
        let id = BlockId::mint().unwrap();
        connection
            .execute(
                "INSERT INTO minted_ids (id, kind, minted_at) VALUES (?1, 'blk', 1)",
                [id.as_str()],
            )
            .unwrap();
        id
    };
    // Inserts a running Agent block with the columns of `changes` changed.
    let insert = |id: &str, changes: &[(&str, &str)]| {
        let mut row = vec![
            ("id", format!("'{id}'")),
            ("workspace_id", format!("'{workspace}'")),
            ("session_id", format!("'{session}'")),
            ("creator", "'{\"type\": \"local_owner\"}'".to_owned()),
            ("lifecycle", "'running'".to_owned()),
            ("version", "1".to_owned()),
            ("state", "'running'".to_owned()),
            ("state_reason", "NULL".to_owned()),
            ("claude_code_session_id", "NULL".to_owned()),
            ("last_turn", "NULL".to_owned()),
            ("transcript_len", "0".to_owned()),
            ("created_at", "10".to_owned()),
            ("updated_at", "10".to_owned()),
        ];
        for (column, value) in changes {
            let slot = row.iter_mut().find(|(name, _)| name == column).unwrap();
            slot.1 = (*value).to_owned();
        }
        let names: Vec<&str> = row.iter().map(|(name, _)| *name).collect();
        let values: Vec<&str> = row.iter().map(|(_, value)| value.as_str()).collect();
        connection.execute(
            &format!(
                "INSERT INTO agents ({}) VALUES ({})",
                names.join(", "),
                values.join(", ")
            ),
            [],
        )
    };
    let ended = |state: &'static str, reason: &'static str| {
        vec![
            ("lifecycle", state),
            ("state", state),
            ("state_reason", reason),
        ]
    };
    let with = |mut base: Vec<(&'static str, &'static str)>,
                more: &[(&'static str, &'static str)]| {
        base.extend_from_slice(more);
        base
    };

    let id = mint_block();
    let unminted = BlockId::mint().unwrap();
    assert!(violates(insert(unminted.as_str(), &[])), "an unminted ID");
    let source = SourceId::mint().unwrap();
    connection
        .execute(
            "INSERT INTO minted_ids (id, kind, minted_at) VALUES (?1, 'src', 1)",
            [source.as_str()],
        )
        .unwrap();
    assert!(violates(insert(source.as_str(), &[])), "a source ID");
    let long_session = format!("'{}'", "s".repeat(1025));
    let refused: Vec<Vec<(&str, &str)>> = vec![
        // An unknown workspace or session.
        vec![("workspace_id", "'ws_01jfz8m7r1n5c2h3k4p5q6r7s8'")],
        vec![("session_id", "'ses_01jfz8m7r1n5c2h3k4p5q6r7s8'")],
        // A creator that is not a principal's object.
        vec![("creator", "'not json'")],
        vec![("creator", "'[]'")],
        vec![("creator", "'{\"kind\": \"local_owner\"}'")],
        // A lifecycle that is not the state, an unknown state, a version
        // below 1, a transcript length below 0.
        vec![("lifecycle", "'idle'")],
        vec![("lifecycle", "'paused'"), ("state", "'paused'")],
        vec![("version", "0")],
        vec![("transcript_len", "-1")],
        // A session ID out of bounds, a last turn that is not an object.
        vec![("claude_code_session_id", "''")],
        vec![("claude_code_session_id", long_session.as_str())],
        vec![("last_turn", "'[]'")],
        // A running block with a reason, and every other state without its
        // own.
        vec![("state_reason", "'turn_completed'")],
        ended("'idle'", "NULL"),
        ended("'idle'", "'process_failed'"),
        ended("'failed'", "'turn_completed'"),
        ended("'interrupted'", "'process_failed'"),
        ended("'interrupted'", "'crashed'"),
        // A transcript length its items do not have.
        vec![("transcript_len", "1")],
    ];
    for changes in &refused {
        assert!(violates(insert(id.as_str(), changes)), "{changes:?}");
    }
    // Every state with its reasons is accepted.
    for changes in [
        ended("'idle'", "'turn_completed'"),
        ended("'failed'", "'process_failed'"),
        ended("'interrupted'", "'daemon_shutdown'"),
        with(
            ended("'interrupted'", "'daemon_restart'"),
            &[
                ("claude_code_session_id", "'6e1f0a2b'"),
                (
                    "last_turn",
                    "'{\"outcome\": \"success\", \"text\": {\"text\": \"done\", \
                     \"truncated\": false}, \"duration_ms\": 5}'",
                ),
            ],
        ),
    ] {
        insert(mint_block().as_str(), &changes).unwrap();
    }
    insert(id.as_str(), &[]).unwrap();

    // A block keeps its workspace, its session and its creator, and is
    // never deleted.
    for change in [
        format!("UPDATE agents SET workspace_id = '{other_workspace}'"),
        format!("UPDATE agents SET session_id = '{other_session}'"),
        "UPDATE agents SET creator = '{\"type\": \"device\", \"device_id\": \"x\"}'".to_owned(),
        "UPDATE agents SET created_at = 1".to_owned(),
    ] {
        let refused = connection
            .execute(&format!("{change} WHERE id = ?1"), [id.as_str()])
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("an Agent block keeps its workspace, its session and its creator"),
            "{change}: {refused}"
        );
    }
    let refused = connection
        .execute("DELETE FROM agents WHERE id = ?1", [id.as_str()])
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("Agent blocks are never deleted"),
        "{refused}"
    );

    // Items take the next index of their block, with their kind and a
    // bounded entry, and are never changed or deleted.
    let item = |index: i64, kind: &str, entry: &str, truncated: i64| {
        connection.execute(
            "INSERT INTO agent_transcript_items \
             (block_id, item_index, kind, entry, truncated, recorded_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, 11)",
            rusqlite::params![id.as_str(), index, kind, entry, truncated],
        )
    };
    let progress = r#"{"kind": "progress", "text": {"text": "started", "truncated": false}}"#;
    let huge = format!(
        r#"{{"kind": "progress", "text": {{"text": "{}", "truncated": false}}}}"#,
        "x".repeat(1_048_576)
    );
    for (index, kind, entry, truncated) in [
        (2, "progress", progress, 0),
        (0, "progress", progress, 0),
        (1, "assistant_message", progress, 0),
        (1, "progress", "not json", 0),
        (1, "progress", "[]", 0),
        (1, "progress", huge.as_str(), 0),
        (1, "progress", progress, 2),
    ] {
        assert!(
            violates(item(index, kind, entry, truncated)),
            "{index} {kind} {truncated}"
        );
    }
    let unknown = connection.execute(
        "INSERT INTO agent_transcript_items \
         (block_id, item_index, kind, entry, truncated, recorded_at) \
         VALUES (?1, 1, 'progress', ?2, 0, 11)",
        [mint_block().as_str(), progress],
    );
    assert!(violates(unknown), "an item of no Agent block");
    item(1, "progress", progress, 0).unwrap();
    // The length follows the last item, and only it.
    for length in [0, 2] {
        let refused = connection
            .execute(
                "UPDATE agents SET transcript_len = ?2 WHERE id = ?1",
                rusqlite::params![id.as_str(), length],
            )
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("transcript length is the index of its last item"),
            "{length}: {refused}"
        );
    }
    connection
        .execute(
            "UPDATE agents SET transcript_len = 1, lifecycle = 'idle', state = 'idle', \
             state_reason = 'turn_completed', version = 2, updated_at = 12 WHERE id = ?1",
            [id.as_str()],
        )
        .unwrap();
    assert!(violates(item(1, "progress", progress, 0)), "a taken index");
    for change in [
        "UPDATE agent_transcript_items SET truncated = 1",
        "DELETE FROM agent_transcript_items",
    ] {
        let refused = connection.execute(change, []).unwrap_err().to_string();
        assert!(
            refused.contains("transcript items are never"),
            "{change}: {refused}"
        );
    }
    drop(connection);

    // The store reads the rows back as they were written.
    let agent = store.agent(&id).unwrap();
    assert_eq!(
        (
            agent.state,
            agent.state_reason,
            agent.version,
            agent.transcript_len
        ),
        (
            AgentState::Idle,
            Some(AgentStateReason::TurnCompleted),
            2,
            1
        )
    );
    let page = store.agent_transcript(&id, 0, 10).unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(
        page.items[0].entry,
        AgentTranscriptEntry::Progress {
            text: BoundedText::new("started", 64),
        }
    );
    assert_eq!(store.agents(&workspace).unwrap().len(), 5);
}

#[test]
fn the_terminals_table_keeps_what_a_terminal_runs_and_ends_it_once() {
    let dir = scratch("terminals-shape");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("terminals").unwrap().record.id;
    let other_workspace = store.create_workspace("other").unwrap().record.id;
    let session = store.create_session(&workspace).unwrap().record.id;
    let other_session = store.create_session(&workspace).unwrap().record.id;
    let connection = Connection::open(dir.join(DATABASE_FILE)).unwrap();
    connection
        .pragma_update(None, "foreign_keys", true)
        .unwrap();
    assert_eq!(
        columns(&connection, "terminals"),
        expected_columns(&[
            ("id", "TEXT", true),
            ("workspace_id", "TEXT", true),
            ("session_id", "TEXT", true),
            ("lifecycle", "TEXT", true),
            ("version", "INTEGER", true),
            ("command", "TEXT", true),
            ("args", "TEXT", true),
            ("working_directory", "TEXT", true),
            ("env_names", "TEXT", true),
            ("size_rows", "INTEGER", true),
            ("size_cols", "INTEGER", true),
            ("scrollback_max_bytes", "INTEGER", true),
            ("state", "TEXT", true),
            ("exit_code", "INTEGER", false),
            ("exit_signal", "INTEGER", false),
            ("exit_reason", "TEXT", false),
            ("final_output_offset", "INTEGER", false),
            ("created_at", "INTEGER", true),
            ("updated_at", "INTEGER", true),
            ("ended_at", "INTEGER", false),
        ])
    );
    assert_eq!(
        index_columns(&connection, "terminals_by_workspace"),
        ["workspace_id", "created_at"]
    );
    assert_eq!(
        index_columns(&connection, "terminals_running"),
        ["created_at"]
    );

    // A terminal's ID is a block ID minted into the ledger.
    let mint_block = || {
        let id = BlockId::mint().unwrap();
        connection
            .execute(
                "INSERT INTO minted_ids (id, kind, minted_at) VALUES (?1, 'blk', 1)",
                [id.as_str()],
            )
            .unwrap();
        id
    };
    // Inserts a running terminal with the columns of `changes` changed.
    let insert = |id: &str, changes: &[(&str, &str)]| {
        let mut row = vec![
            ("id", format!("'{id}'")),
            ("workspace_id", format!("'{workspace}'")),
            ("session_id", format!("'{session}'")),
            ("lifecycle", "'running'".to_owned()),
            ("version", "1".to_owned()),
            ("command", "'sh'".to_owned()),
            ("args", "'[\"-c\", \"top\"]'".to_owned()),
            ("working_directory", "'/'".to_owned()),
            ("env_names", "'[\"PATH\"]'".to_owned()),
            ("size_rows", "24".to_owned()),
            ("size_cols", "80".to_owned()),
            ("scrollback_max_bytes", "4096".to_owned()),
            ("state", "'running'".to_owned()),
            ("exit_code", "NULL".to_owned()),
            ("exit_signal", "NULL".to_owned()),
            ("exit_reason", "NULL".to_owned()),
            ("final_output_offset", "NULL".to_owned()),
            ("created_at", "10".to_owned()),
            ("updated_at", "10".to_owned()),
            ("ended_at", "NULL".to_owned()),
        ];
        for (column, value) in changes {
            let slot = row.iter_mut().find(|(name, _)| name == column).unwrap();
            slot.1 = (*value).to_owned();
        }
        let names: Vec<&str> = row.iter().map(|(name, _)| *name).collect();
        let values: Vec<&str> = row.iter().map(|(_, value)| value.as_str()).collect();
        connection.execute(
            &format!(
                "INSERT INTO terminals ({}) VALUES ({})",
                names.join(", "),
                values.join(", ")
            ),
            [],
        )
    };
    let exited: &[(&str, &str)] = &[
        ("lifecycle", "'exited'"),
        ("state", "'exited'"),
        ("exit_reason", "'process_exited'"),
        ("final_output_offset", "0"),
        ("ended_at", "11"),
    ];
    let interrupted: &[(&str, &str)] = &[
        ("lifecycle", "'interrupted'"),
        ("state", "'interrupted'"),
        ("final_output_offset", "0"),
        ("ended_at", "11"),
    ];
    let with = |base: &[(&'static str, &'static str)], more: &[(&'static str, &'static str)]| {
        let mut changes = base.to_vec();
        changes.extend_from_slice(more);
        changes
    };

    let id = mint_block();
    let unminted = BlockId::mint().unwrap();
    assert!(insert(unminted.as_str(), &[]).is_err(), "an unminted ID");
    let source = SourceId::mint().unwrap();
    connection
        .execute(
            "INSERT INTO minted_ids (id, kind, minted_at) VALUES (?1, 'src', 1)",
            [source.as_str()],
        )
        .unwrap();
    assert!(insert(source.as_str(), &[]).is_err(), "a source ID");
    let refused: Vec<Vec<(&str, &str)>> = vec![
        // An unknown workspace or session.
        vec![("workspace_id", "'ws_01jfz8m7r1n5c2h3k4p5q6r7s8'")],
        vec![("session_id", "'ses_01jfz8m7r1n5c2h3k4p5q6r7s8'")],
        // A lifecycle that is not the state, an unknown state, a version
        // below 1.
        vec![("lifecycle", "'exited'")],
        vec![("lifecycle", "'paused'"), ("state", "'paused'")],
        vec![("version", "0")],
        // What it runs, out of shape.
        vec![("command", "''")],
        vec![("args", "'not json'")],
        vec![("args", "'{}'")],
        vec![("working_directory", "'relative/dir'")],
        vec![("env_names", "'\"PATH\"'")],
        vec![("size_rows", "0")],
        vec![("size_cols", "0")],
        vec![("size_rows", "65536")],
        vec![("scrollback_max_bytes", "-1")],
        // A running terminal with any part of an end.
        vec![("exit_reason", "'process_exited'")],
        vec![("exit_code", "0")],
        vec![("exit_signal", "9")],
        vec![("final_output_offset", "0")],
        vec![("ended_at", "11")],
        // An exited terminal without a status, with both, with another
        // reason, without its end time or final offset, or with a signal
        // below 1.
        exited.to_vec(),
        with(exited, &[("exit_code", "0"), ("exit_signal", "9")]),
        with(
            exited,
            &[("exit_code", "0"), ("exit_reason", "'daemon_shutdown'")],
        ),
        with(exited, &[("exit_code", "0"), ("ended_at", "NULL")]),
        with(
            exited,
            &[("exit_code", "0"), ("final_output_offset", "NULL")],
        ),
        with(exited, &[("exit_signal", "0")]),
        // An interrupted terminal without a reason or with the process's, a
        // restart that saw a status, and an unknown reason.
        interrupted.to_vec(),
        with(interrupted, &[("exit_reason", "'process_exited'")]),
        with(
            interrupted,
            &[("exit_reason", "'daemon_restart'"), ("exit_code", "0")],
        ),
        with(interrupted, &[("exit_reason", "'crashed'")]),
    ];
    for changes in &refused {
        assert!(insert(id.as_str(), changes).is_err(), "{changes:?}");
    }
    // Every end the store records is accepted.
    for changes in [
        with(exited, &[("exit_code", "3")]),
        with(exited, &[("exit_signal", "15")]),
        with(
            interrupted,
            &[("exit_reason", "'daemon_shutdown'"), ("exit_signal", "9")],
        ),
        with(interrupted, &[("exit_reason", "'daemon_shutdown'")]),
        with(interrupted, &[("exit_reason", "'daemon_restart'")]),
    ] {
        insert(mint_block().as_str(), &changes).unwrap();
    }
    insert(id.as_str(), &[]).unwrap();

    // A running terminal keeps its workspace, its session and what it runs;
    // only its size and its end change.
    for change in [
        format!("UPDATE terminals SET workspace_id = '{other_workspace}'"),
        format!("UPDATE terminals SET session_id = '{other_session}'"),
        "UPDATE terminals SET command = 'bash'".to_owned(),
        "UPDATE terminals SET args = '[]'".to_owned(),
        "UPDATE terminals SET working_directory = '/tmp'".to_owned(),
        "UPDATE terminals SET env_names = '[]'".to_owned(),
        "UPDATE terminals SET scrollback_max_bytes = 1".to_owned(),
        "UPDATE terminals SET created_at = 1".to_owned(),
    ] {
        let refused = connection
            .execute(&format!("{change} WHERE id = ?1"), [id.as_str()])
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("a terminal keeps its workspace, its session and what it runs"),
            "{change}: {refused}"
        );
    }
    connection
        .execute(
            "UPDATE terminals SET size_rows = 50, size_cols = 132, updated_at = 11 WHERE id = ?1",
            [id.as_str()],
        )
        .unwrap();
    connection
        .execute(
            "UPDATE terminals SET state = 'exited', lifecycle = 'exited', version = 2, \
             exit_code = 0, exit_reason = 'process_exited', final_output_offset = 7, \
             updated_at = 12, ended_at = 12 WHERE id = ?1",
            [id.as_str()],
        )
        .unwrap();
    // A terminal that left running is never changed again, not even back.
    for change in [
        "UPDATE terminals SET size_rows = 30",
        "UPDATE terminals SET exit_code = 1",
        "UPDATE terminals SET state = 'running', lifecycle = 'running', exit_code = NULL, \
         exit_reason = NULL, final_output_offset = NULL, ended_at = NULL",
    ] {
        let refused = connection
            .execute(&format!("{change} WHERE id = ?1"), [id.as_str()])
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("a terminal that left running is never changed"),
            "{change}: {refused}"
        );
    }
    drop(connection);

    // The store reads the row back as it was ended.
    let terminal = store.terminal(&id).unwrap();
    assert_eq!(terminal.state, TerminalState::Exited);
    assert_eq!(terminal.exit_status, Some(TerminalExitStatus::Code(0)));
    assert_eq!(
        terminal.exit_reason,
        Some(TerminalExitReason::ProcessExited)
    );
    assert_eq!(terminal.final_output_offset, Some(7));
    assert_eq!(
        terminal.size,
        TerminalSize {
            rows: 50,
            cols: 132
        }
    );
    assert_eq!(terminal.args, ["-c", "top"]);
    assert_eq!(terminal.env_names, ["PATH"]);
    assert_eq!((terminal.version, terminal.ended_at), (2, Some(12)));
    assert_eq!(store.terminals(&workspace).unwrap().len(), 6);
}

#[test]
fn the_approvals_table_keeps_each_request_and_settles_it_once() {
    let dir = scratch("approvals-shape");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("approving").unwrap().record.id;
    let session = store.create_session(&workspace).unwrap().record.id;
    let other_session = store.create_session(&workspace).unwrap().record.id;
    let connection = Connection::open(dir.join(DATABASE_FILE)).unwrap();
    assert_eq!(
        columns(&connection, "approvals"),
        expected_columns(&[
            ("id", "TEXT", true),
            ("workspace_id", "TEXT", true),
            ("session_id", "TEXT", true),
            ("requester", "TEXT", true),
            ("block_id", "TEXT", false),
            ("action_kind", "TEXT", true),
            ("action", "TEXT", true),
            ("state", "TEXT", true),
            ("decided_by", "TEXT", false),
            ("requested_at", "INTEGER", true),
            ("expires_at", "INTEGER", true),
            ("decided_at", "INTEGER", false),
        ])
    );
    assert_eq!(
        index_columns(&connection, "approvals_by_workspace"),
        ["workspace_id", "requested_at"]
    );
    assert_eq!(
        index_columns(&connection, "approvals_pending_by_expiry"),
        ["expires_at"]
    );
    assert_eq!(
        columns(&connection, "workspace_approval_policies"),
        expected_columns(&[
            ("workspace_id", "TEXT", true),
            ("timeout_ms", "INTEGER", true),
            ("claude_code_allowed_tools", "TEXT", true),
            ("updated_at", "INTEGER", true),
        ])
    );

    let id = "apr_01jfz8m7r1n5c2h3k4p5q6r7sh";
    let insert = |id: &str, action: &str, state: &str, decided_by: Option<&str>| {
        connection.execute(
            "INSERT INTO approvals (id, workspace_id, session_id, requester, block_id, \
             action_kind, action, state, decided_by, requested_at, expires_at, decided_at) \
             VALUES (?1, ?2, ?3, '{}', NULL, 'semantic_correction', ?4, ?5, ?6, 10, 20, ?7)",
            rusqlite::params![
                id,
                workspace.as_str(),
                session.as_str(),
                action,
                state,
                decided_by,
                decided_by.map(|_| 15)
            ],
        )
    };
    let correction = r#"{"kind": "semantic_correction"}"#;
    for (row_id, action, state, decided_by) in [
        // Not an approval ID.
        ("ws_01jfz8m7r1n5c2h3k4p5q6r7sh", correction, "pending", None),
        ("apr_short", correction, "pending", None),
        // An action whose kind is not the column's, or not an object.
        (id, r#"{"kind": "terminal_input"}"#, "pending", None),
        (id, "[]", "pending", None),
        // An unknown state, a pending row with a decider and a settled one
        // without.
        (id, correction, "withdrawn", None),
        (
            id,
            correction,
            "pending",
            Some(r#"{"kind": "local_owner"}"#),
        ),
        (id, correction, "denied", None),
        // A decider without a kind, and the timeout approving.
        (id, correction, "denied", Some("{}")),
        (id, correction, "approved", Some(r#"{"kind": "timeout"}"#)),
    ] {
        assert!(
            insert(row_id, action, state, decided_by).is_err(),
            "{row_id} {action} {state} {decided_by:?}"
        );
    }
    insert(id, correction, "pending", None).unwrap();
    // Only the decision changes, and once: the request is kept as it was.
    for change in [
        "UPDATE approvals SET action = '{\"kind\": \"semantic_correction\", \"x\": 1}'".to_owned(),
        "UPDATE approvals SET expires_at = 30".to_owned(),
        "UPDATE approvals SET requester = '{\"kind\": \"agent\"}'".to_owned(),
        format!("UPDATE approvals SET session_id = '{other_session}'"),
    ] {
        let refused = connection.execute(&change, []).unwrap_err().to_string();
        assert!(
            refused.contains("an approval keeps what was requested"),
            "{change}: {refused}"
        );
    }
    connection
        .execute(
            "UPDATE approvals SET state = 'approved', \
             decided_by = '{\"kind\": \"local_owner\"}', decided_at = 15",
            [],
        )
        .unwrap();
    for change in [
        "UPDATE approvals SET state = 'denied'",
        "UPDATE approvals SET decided_at = 16",
        "UPDATE approvals SET state = 'pending', decided_by = NULL, decided_at = NULL",
    ] {
        let refused = connection.execute(change, []).unwrap_err().to_string();
        assert!(
            refused.contains("a settled approval is never changed"),
            "{change}: {refused}"
        );
    }
    let refused = connection
        .execute("DELETE FROM approvals", [])
        .unwrap_err()
        .to_string();
    assert!(refused.contains("approvals are never deleted"), "{refused}");

    // The approval policy has a timeout of at least 1 and a JSON array of
    // tools, one row per workspace.
    let policy = |timeout_ms: i64, tools: &str| {
        connection.execute(
            "INSERT INTO workspace_approval_policies (workspace_id, timeout_ms, \
             claude_code_allowed_tools, updated_at) VALUES (?1, ?2, ?3, 1)",
            rusqlite::params![workspace.as_str(), timeout_ms, tools],
        )
    };
    for (timeout_ms, tools) in [(0, "[]"), (100, "not json"), (100, r#"{"Read": 1}"#)] {
        assert!(policy(timeout_ms, tools).is_err(), "{timeout_ms} {tools}");
    }
    policy(100, r#"["Read"]"#).unwrap();
    assert!(policy(200, "[]").is_err());
    drop(connection);
    assert_eq!(
        store.approval_policy(&workspace).unwrap(),
        Some(ApprovalPolicy {
            timeout_ms: 100,
            claude_code_allowed_tools: vec!["Read".to_owned()],
        })
    );
}

#[test]
fn the_query_policies_table_holds_one_bounded_policy_per_workspace() {
    let dir = scratch("query-policies-shape");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("policed").unwrap().record.id;
    let other = store.create_workspace("other").unwrap().record.id;
    let foreign = store
        .register_source(
            &other,
            &NewSource {
                name: "foreign".to_owned(),
                kind: SourceKind::Sqlite,
                location: "/data/f.sqlite3".to_owned(),
                credential: None,
            },
        )
        .unwrap()
        .record
        .id;
    let connection = Connection::open(dir.join(DATABASE_FILE)).unwrap();
    assert_eq!(
        columns(&connection, "workspace_query_policies"),
        expected_columns(&[
            ("workspace_id", "TEXT", true),
            ("max_rows", "INTEGER", true),
            ("max_result_bytes", "INTEGER", true),
            ("statement_timeout_ms", "INTEGER", true),
            ("allowed_source_ids", "TEXT", false),
            ("updated_at", "INTEGER", true),
        ])
    );

    // Each limit is at least 1, and the allowed sources are NULL or a JSON
    // array; a workspace has one row at most.
    let insert = |limits: (i64, i64, i64), allowed: Option<&str>| {
        connection.execute(
            "INSERT INTO workspace_query_policies (workspace_id, max_rows, max_result_bytes, \
             statement_timeout_ms, allowed_source_ids, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, 1)",
            rusqlite::params![workspace.as_str(), limits.0, limits.1, limits.2, allowed],
        )
    };
    for (limits, allowed) in [
        ((0, 65_536, 1), None),
        ((1, 0, 1), None),
        ((1, 65_536, 0), None),
        ((1, 65_536, 1), Some("not json")),
        ((1, 65_536, 1), Some(r#"{"src": 1}"#)),
    ] {
        assert!(insert(limits, allowed).is_err(), "{limits:?} {allowed:?}");
    }
    insert((1, 65_536, 1), Some("[]")).unwrap();
    assert!(insert((2, 65_536, 1), None).is_err());
    drop(connection);
    assert_eq!(
        store.query_policy(&workspace).unwrap(),
        Some(QueryPolicy {
            max_rows: 1,
            max_result_bytes: 65_536,
            statement_timeout_ms: 1,
            allowed_source_ids: Some(Vec::new()),
        })
    );

    // The store refuses a policy outside its bounds, a source of another
    // workspace and an unknown workspace, and keeps the policy it had.
    let kept = store.query_policy(&workspace).unwrap();
    for (refused, expected) in [
        (
            store.set_query_policy(
                &workspace,
                &QueryPolicy {
                    max_result_bytes: 1024,
                    ..QueryPolicy::DEFAULT
                },
            ),
            "the max_result_bytes of a query policy is from 65536",
        ),
        (
            store.set_query_policy(
                &workspace,
                &QueryPolicy {
                    allowed_source_ids: Some(vec![foreign.clone()]),
                    ..QueryPolicy::DEFAULT
                },
            ),
            "no source has the ID",
        ),
        (
            store.set_query_policy(&WorkspaceId::mint().unwrap(), &QueryPolicy::DEFAULT),
            "no workspace has the ID",
        ),
    ] {
        let error = refused.unwrap_err();
        assert!(error.to_string().starts_with(expected), "{error}");
    }
    assert!(matches!(
        store.reset_query_policy(&WorkspaceId::mint().unwrap()),
        Err(StoreError::UnknownWorkspace { .. })
    ));
    assert!(matches!(
        store.query_policy(&WorkspaceId::mint().unwrap()),
        Err(StoreError::UnknownWorkspace { .. })
    ));
    assert_eq!(store.query_policy(&workspace).unwrap(), kept);
}

#[test]
fn the_devices_table_keeps_a_secret_hash_and_never_the_secret() {
    let dir = scratch("devices-shape");
    drop(Store::open(&dir).unwrap());
    let connection = Connection::open(dir.join(DATABASE_FILE)).unwrap();
    assert_eq!(
        columns(&connection, "devices"),
        expected_columns(&[
            ("id", "TEXT", true),
            ("name", "TEXT", true),
            ("enrolled_at", "INTEGER", true),
            ("revoked_at", "INTEGER", false),
            ("secret_hash", "BLOB", false),
            ("terminal_input_granted_at", "INTEGER", false),
        ])
    );
    assert_eq!(
        columns(&connection, "enrollment_tokens"),
        expected_columns(&[
            ("id", "TEXT", true),
            ("token_hash", "BLOB", true),
            ("created_at", "INTEGER", true),
            ("expires_at", "INTEGER", true),
            ("used_at", "INTEGER", false),
            ("device_id", "TEXT", false),
        ])
    );
}

/// The name, declared type and NOT NULL flag of each column of `table`, in
/// order.
fn columns(connection: &Connection, table: &str) -> Vec<(String, String, bool)> {
    connection
        .prepare(&format!(
            "SELECT name, type, \"notnull\" FROM pragma_table_info('{table}') ORDER BY cid"
        ))
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// The columns of the index `index`, in order.
fn index_columns(connection: &Connection, index: &str) -> Vec<String> {
    connection
        .prepare(&format!(
            "SELECT name FROM pragma_index_info('{index}') ORDER BY seqno"
        ))
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn expected_columns(expected: &[(&str, &str, bool)]) -> Vec<(String, String, bool)> {
    expected
        .iter()
        .map(|(name, kind, not_null)| ((*name).to_owned(), (*kind).to_owned(), *not_null))
        .collect()
}

#[test]
fn the_queries_and_artifacts_tables_hold_what_their_records_need() {
    let dir = scratch("queries-artifacts-shape");
    drop(Store::open(&dir).unwrap());
    let connection = Connection::open(dir.join(DATABASE_FILE)).unwrap();
    assert_eq!(
        columns(&connection, "queries"),
        expected_columns(&[
            ("id", "TEXT", true),
            ("workspace_id", "TEXT", true),
            ("session_id", "TEXT", true),
            ("block_id", "TEXT", true),
            ("source_id", "TEXT", false),
            ("statement", "TEXT", true),
            ("route", "TEXT", false),
            ("max_rows", "INTEGER", false),
            ("statement_timeout_ms", "INTEGER", false),
            ("execution_state", "TEXT", true),
            ("error", "TEXT", false),
            ("artifact_id", "TEXT", false),
            ("table_block_id", "TEXT", false),
            ("created_at", "INTEGER", true),
            ("started_at", "INTEGER", false),
            ("finished_at", "INTEGER", false),
            ("updated_at", "INTEGER", true),
            ("attribution", "TEXT", false),
            ("origin_block_id", "TEXT", false),
        ])
    );
    assert_eq!(
        columns(&connection, "artifacts"),
        expected_columns(&[
            ("id", "TEXT", true),
            ("workspace_id", "TEXT", true),
            ("query_id", "TEXT", true),
            ("block_id", "TEXT", true),
            ("content_type", "TEXT", true),
            ("relative_path", "TEXT", true),
            ("schema", "TEXT", true),
            ("row_count", "INTEGER", true),
            ("byte_size", "INTEGER", true),
            ("batch_rows", "TEXT", true),
            ("truncated", "INTEGER", true),
            ("retention", "TEXT", true),
            ("provenance", "TEXT", true),
            ("execution", "TEXT", true),
            ("created_at", "INTEGER", true),
            ("attribution", "TEXT", false),
            ("origin_block_id", "TEXT", false),
        ])
    );
    assert_eq!(
        index_columns(&connection, "queries_by_workspace"),
        ["workspace_id", "created_at"]
    );
    assert_eq!(
        index_columns(&connection, "queries_by_execution_state"),
        ["execution_state"]
    );
    assert_eq!(
        index_columns(&connection, "artifacts_by_workspace"),
        ["workspace_id", "created_at"]
    );
    // The relative path and the query of an artifact are each unique.
    let unique: Vec<String> = connection
        .prepare(
            "SELECT info.name FROM pragma_index_list('artifacts') AS list, \
             pragma_index_info(list.name) AS info WHERE list.\"unique\" = 1 \
             AND list.origin = 'u' ORDER BY info.name",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(unique, ["query_id", "relative_path"]);

    // The constraints hold for a write that bypasses the store.
    connection
        .execute_batch("PRAGMA foreign_keys = ON")
        .unwrap();
    let workspace = WorkspaceId::mint().unwrap();
    let session = SessionId::mint().unwrap();
    let block = BlockId::mint().unwrap();
    for (id, kind) in [
        (workspace.as_str(), "ws"),
        (session.as_str(), "ses"),
        (block.as_str(), "blk"),
    ] {
        connection
            .execute(
                "INSERT INTO minted_ids (id, kind, minted_at) VALUES (?1, ?2, 1)",
                [id, kind],
            )
            .unwrap();
    }
    connection
        .execute_batch(&format!(
            "INSERT INTO workspaces (id, name, created_at, updated_at, last_seq) \
             VALUES ('{workspace}', 'w', 1, 1, 0);
             INSERT INTO sessions (id, workspace_id, state, created_at, closed_at) \
             VALUES ('{session}', '{workspace}', 'open', 1, NULL);
             INSERT INTO blocks (id, workspace_id, session_id, block_type, lifecycle, version, \
             config, source_id, artifact_id, created_at, updated_at) \
             VALUES ('{block}', '{workspace}', '{session}', 'sql', 'draft', 1, '{{}}', NULL, \
             NULL, 1, 1);"
        ))
        .unwrap();
    let insert = |state: &str, route: Option<&str>, error: Option<&str>| {
        let id = QueryId::mint().unwrap();
        connection.execute(
            "INSERT INTO minted_ids (id, kind, minted_at) VALUES (?1, 'qry', 1)",
            [id.as_str()],
        )?;
        connection.execute(
            "INSERT INTO queries (id, workspace_id, session_id, block_id, source_id, statement, \
             route, max_rows, statement_timeout_ms, execution_state, error, created_at, \
             started_at, finished_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, NULL, 'SELECT 1', ?5, NULL, NULL, ?6, ?7, 1, NULL, NULL, 1)",
            rusqlite::params![
                id.as_str(),
                workspace.as_str(),
                session.as_str(),
                block.as_str(),
                route,
                state,
                error
            ],
        )
    };
    for state in ExecutionState::ALL {
        insert(state.as_str(), Some("duckdb"), None).unwrap();
    }
    insert(
        "failed",
        None,
        Some(r#"{"code":"read_only","message":"refused"}"#),
    )
    .unwrap();
    for (state, route, error) in [
        ("paused", None, None),
        ("queued", Some("oracle"), None),
        ("failed", None, Some("not json")),
        ("failed", None, Some(r#"{"code":"read_only"}"#)),
        ("failed", None, Some(r#"{"code":1,"message":"m"}"#)),
    ] {
        assert!(
            insert(state, route, error).is_err(),
            "{state} {route:?} {error:?}"
        );
    }

    // An attribution is a JSON object, kept as the query was queued with it.
    let attributed = |attribution: &str| {
        let id = QueryId::mint().unwrap();
        connection.execute(
            "INSERT INTO minted_ids (id, kind, minted_at) VALUES (?1, 'qry', 1)",
            [id.as_str()],
        )?;
        connection
            .execute(
                "INSERT INTO queries (id, workspace_id, session_id, block_id, statement, \
                 execution_state, created_at, updated_at, attribution) \
                 VALUES (?1, ?2, ?3, ?4, 'SELECT 1', 'queued', 1, 1, ?5)",
                rusqlite::params![
                    id.as_str(),
                    workspace.as_str(),
                    session.as_str(),
                    block.as_str(),
                    attribution
                ],
            )
            .map(|_| id)
    };
    let kept = attributed(r#"{"kind":"agent","principal":{"type":"local_owner"}}"#).unwrap();
    for refused in ["not json", "[1]", r#""agent""#] {
        assert!(attributed(refused).is_err(), "{refused}");
    }
    assert!(
        connection
            .execute(
                "UPDATE queries SET attribution = '{}' WHERE id = ?1",
                [kept.as_str()],
            )
            .is_err()
    );

    // An origin Agent block is one the `agents` table holds, only for a
    // query with an attribution, kept as the query was queued with it.
    let agent = BlockId::mint().unwrap();
    connection
        .execute(
            "INSERT INTO minted_ids (id, kind, minted_at) VALUES (?1, 'blk', 1)",
            [agent.as_str()],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO agents (id, workspace_id, session_id, creator, lifecycle, version, \
             state, transcript_len, created_at, updated_at) \
             VALUES (?1, ?2, ?3, '{\"type\":\"local_owner\"}', 'running', 1, 'running', 0, 1, 1)",
            [agent.as_str(), workspace.as_str(), session.as_str()],
        )
        .unwrap();
    let originated = |attribution: Option<&str>, origin: &str| {
        let id = QueryId::mint().unwrap();
        connection.execute(
            "INSERT INTO minted_ids (id, kind, minted_at) VALUES (?1, 'qry', 1)",
            [id.as_str()],
        )?;
        connection
            .execute(
                "INSERT INTO queries (id, workspace_id, session_id, block_id, statement, \
                 execution_state, created_at, updated_at, attribution, origin_block_id) \
                 VALUES (?1, ?2, ?3, ?4, 'SELECT 1', 'queued', 1, 1, ?5, ?6)",
                rusqlite::params![
                    id.as_str(),
                    workspace.as_str(),
                    session.as_str(),
                    block.as_str(),
                    attribution,
                    origin
                ],
            )
            .map(|_| id)
    };
    let attribution = r#"{"kind":"agent"}"#;
    let from_agent = originated(Some(attribution), agent.as_str()).unwrap();
    assert!(originated(None, agent.as_str()).is_err(), "no attribution");
    assert!(
        originated(Some(attribution), block.as_str()).is_err(),
        "not an Agent block"
    );
    let refused = connection
        .execute(
            "UPDATE queries SET origin_block_id = NULL WHERE id = ?1",
            [from_agent.as_str()],
        )
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("a query keeps the Agent block it was queued from"),
        "{refused}"
    );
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
            "agent_transcript_items",
            "agents",
            "approvals",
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
            "terminals",
            "workspace_approval_policies",
            "workspace_query_policies",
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
