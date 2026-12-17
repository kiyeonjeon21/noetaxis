//! Workspaces, sessions, blocks and events through the store: their
//! operations and errors, the IDs the store mints (prefixes, independence
//! from names and state directories, renames, and no reuse after a record is
//! deleted), block types, lifecycle states and versions, exactly one event per
//! transition, per-workspace sequence numbers across reopens and concurrent
//! writers, and a write failed after its event leaving neither state nor
//! event.
//!
//! Deleted and corrupted records are made by hand with `rusqlite`, since the
//! store offers no delete.
//! Every path a test creates lives in its own directory under
//! `CARGO_TARGET_TMPDIR`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;

use noetaxis_core::Engine;
use noetaxis_daemon::id::{ArtifactId, BlockId, SessionId, SourceId, WorkspaceId};
use noetaxis_daemon::store::{
    Block, BlockConfig, BlockLifecycle, BlockLimits, BlockType, DATABASE_FILE, Event, EventKind,
    SessionState, SqlBlock, Store, StoreError, TableBlock, TableColumn,
};
use rusqlite::Connection;
use serde_json::json;

/// A fresh state directory for one test, under the target tmp dir; it does
/// not exist yet.
fn scratch(test: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("noetaxis-daemon-store")
        .join(test);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(dir.parent().unwrap()).unwrap();
    dir
}

/// A plain read-write connection to the store database of `dir`.
fn raw(dir: &Path) -> Connection {
    Connection::open(dir.join(DATABASE_FILE)).unwrap()
}

fn sql_config(statement: &str) -> BlockConfig {
    BlockConfig::Sql(SqlBlock {
        statement: statement.to_owned(),
        source_id: Some(SourceId::mint().unwrap()),
        route: Some(Engine::Sqlite),
        limits: BlockLimits {
            max_rows: Some(100),
            max_batch_rows: Some(10),
            statement_timeout_ms: None,
        },
    })
}

fn table_config(row_count: u64) -> BlockConfig {
    BlockConfig::Table(TableBlock {
        artifact_id: ArtifactId::mint().unwrap(),
        schema: vec![
            TableColumn {
                name: "id".to_owned(),
                data_type: "Int64".to_owned(),
            },
            TableColumn {
                name: "name".to_owned(),
                data_type: "Utf8".to_owned(),
            },
        ],
        row_count: Some(row_count),
    })
}

/// Every ID in the ledger.
fn ledger(dir: &Path) -> HashSet<String> {
    raw(dir)
        .prepare("SELECT id FROM minted_ids")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn seqs(events: &[Event]) -> Vec<u64> {
    events.iter().map(|event| event.seq).collect()
}

/// `1..=count`, the sequence numbers a workspace with `count` events has.
fn one_to(count: usize) -> Vec<u64> {
    (1..=u64::try_from(count).unwrap()).collect()
}

#[test]
fn workspaces_are_created_listed_shown_and_renamed() {
    let dir = scratch("workspaces");
    let store = Store::open(&dir).unwrap();
    assert!(store.workspaces().unwrap().is_empty());

    let first = store.create_workspace("Revenue").unwrap();
    let second = store.create_workspace("Churn").unwrap();
    assert_eq!(first.record.name, "Revenue");
    assert_eq!(first.record.last_seq, 1);
    assert_eq!(first.event.as_ref().unwrap().seq, 1);
    assert_eq!(
        store.workspaces().unwrap(),
        [first.record.clone(), second.record.clone()]
    );
    assert_eq!(store.workspace(&first.record.id).unwrap(), first.record);

    let renamed = store
        .rename_workspace(&first.record.id, "Revenue 2026")
        .unwrap();
    assert_eq!(renamed.record.id, first.record.id);
    assert_eq!(renamed.record.name, "Revenue 2026");
    assert_eq!(renamed.record.created_at, first.record.created_at);
    assert_eq!(renamed.record.last_seq, 2);
    let event = renamed.event.unwrap();
    assert_eq!(event.kind, EventKind::WorkspaceRenamed);
    assert_eq!(
        event.payload,
        json!({"from": "Revenue", "to": "Revenue 2026"})
    );
    assert_eq!(store.workspace(&first.record.id).unwrap(), renamed.record);

    // Renaming to the same name changes nothing and records no event.
    let unchanged = store
        .rename_workspace(&first.record.id, "Revenue 2026")
        .unwrap();
    assert_eq!(unchanged.event, None);
    assert_eq!(unchanged.record, renamed.record);
    assert_eq!(store.events(&first.record.id).unwrap().len(), 2);

    // Everything is there again after a reopen.
    drop(store);
    let store = Store::open(&dir).unwrap();
    assert_eq!(store.workspaces().unwrap(), [renamed.record, second.record]);
}

#[test]
fn an_empty_workspace_name_is_refused() {
    let dir = scratch("empty-name");
    let store = Store::open(&dir).unwrap();
    for name in ["", "  "] {
        assert!(matches!(
            store.create_workspace(name),
            Err(StoreError::EmptyName)
        ));
    }
    let workspace = store.create_workspace("kept").unwrap().record;
    assert!(matches!(
        store.rename_workspace(&workspace.id, ""),
        Err(StoreError::EmptyName)
    ));
    assert_eq!(store.workspace(&workspace.id).unwrap().name, "kept");
    assert!(store.workspaces().unwrap().len() == 1);
}

#[test]
fn an_unknown_workspace_is_a_structured_error() {
    let dir = scratch("unknown-workspace");
    let store = Store::open(&dir).unwrap();
    store.create_workspace("other").unwrap();
    let unknown = WorkspaceId::mint().unwrap();
    let is_unknown = |result: Result<(), StoreError>| match result {
        Err(StoreError::UnknownWorkspace { id }) => assert_eq!(id, unknown),
        other => panic!("expected UnknownWorkspace, got {other:?}"),
    };
    is_unknown(store.workspace(&unknown).map(drop));
    is_unknown(store.rename_workspace(&unknown, "x").map(drop));
    is_unknown(store.create_session(&unknown).map(drop));
    is_unknown(store.sessions(&unknown).map(drop));
    is_unknown(store.blocks(&unknown).map(drop));
    is_unknown(store.events(&unknown).map(drop));
    let message = store.workspace(&unknown).unwrap_err().to_string();
    assert_eq!(message, format!("no workspace has the ID {unknown}"));
}

#[test]
fn sessions_are_created_listed_and_closed_and_stay_recorded_as_closed() {
    let dir = scratch("sessions");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let other = store.create_workspace("other").unwrap().record;

    let first = store.create_session(&workspace.id).unwrap();
    let second = store.create_session(&workspace.id).unwrap();
    store.create_session(&other.id).unwrap();
    assert_eq!(first.record.workspace_id, workspace.id);
    assert_eq!(first.record.state, SessionState::Open);
    assert_eq!(first.record.closed_at, None);
    let event = first.event.unwrap();
    assert_eq!(event.kind, EventKind::SessionCreated);
    assert_eq!(event.subject_id, first.record.id.as_str());
    assert_eq!(event.workspace_id, workspace.id);

    let closed = store.close_session(&first.record.id).unwrap();
    assert_eq!(closed.record.id, first.record.id);
    assert_eq!(closed.record.state, SessionState::Closed);
    assert!(closed.record.closed_at.is_some());
    assert_eq!(closed.event.unwrap().kind, EventKind::SessionClosed);

    let listed = store.sessions(&workspace.id).unwrap();
    assert_eq!(listed.len(), 2);
    assert!(listed.contains(&closed.record));
    assert!(listed.contains(&second.record));
    assert_eq!(store.session(&first.record.id).unwrap(), closed.record);
    assert_eq!(store.sessions(&other.id).unwrap().len(), 1);

    // A closed session is kept as closed across a reopen.
    drop(store);
    let store = Store::open(&dir).unwrap();
    assert_eq!(store.session(&first.record.id).unwrap(), closed.record);
    assert_eq!(store.sessions(&workspace.id).unwrap(), listed);
}

#[test]
fn closing_an_unknown_or_closed_session_is_a_distinct_error() {
    let dir = scratch("close-errors");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let session = store.create_session(&workspace.id).unwrap().record;
    store.close_session(&session.id).unwrap();
    let events = store.events(&workspace.id).unwrap();

    match store.close_session(&session.id) {
        Err(StoreError::SessionClosed { id }) => assert_eq!(id, session.id),
        other => panic!("expected SessionClosed, got {other:?}"),
    }
    let unknown = SessionId::mint().unwrap();
    match store.close_session(&unknown) {
        Err(StoreError::UnknownSession { id }) => assert_eq!(id, unknown),
        other => panic!("expected UnknownSession, got {other:?}"),
    }
    assert!(matches!(
        store.session(&unknown),
        Err(StoreError::UnknownSession { .. })
    ));
    assert_eq!(
        store.close_session(&session.id).unwrap_err().to_string(),
        format!("session {} is already closed", session.id)
    );
    // A refused close records nothing.
    assert_eq!(store.events(&workspace.id).unwrap(), events);
}

#[test]
fn ids_carry_their_kind_prefix() {
    let dir = scratch("prefixes");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap();
    let session = store.create_session(&workspace.record.id).unwrap();
    let block = store
        .create_block(
            &workspace.record.id,
            &session.record.id,
            sql_config("SELECT 1"),
        )
        .unwrap();
    assert!(workspace.record.id.as_str().starts_with("ws_"));
    assert!(session.record.id.as_str().starts_with("ses_"));
    assert!(block.record.id.as_str().starts_with("blk_"));
    for event in store.events(&workspace.record.id).unwrap() {
        assert!(event.id.as_str().starts_with("evt_"), "{}", event.id);
    }
    // Every ID the store handed out is in the ledger.
    let ledger = ledger(&dir);
    for id in [
        workspace.record.id.as_str(),
        session.record.id.as_str(),
        block.record.id.as_str(),
    ] {
        assert!(ledger.contains(id), "{id}");
    }
    assert_eq!(ledger.len(), 3 + 3);
}

#[test]
fn workspace_ids_never_depend_on_the_name_or_the_state_directory() {
    let first_dir = scratch("same-name-first");
    let second_dir = scratch("same-name-second");
    let first = Store::open(&first_dir).unwrap();
    let second = Store::open(&second_dir).unwrap();
    let name = "Quarterly Revenue";

    let a = first.create_workspace(name).unwrap().record;
    let b = first.create_workspace(name).unwrap().record;
    let c = second.create_workspace(name).unwrap().record;
    assert_ne!(a.id, b.id);
    assert_ne!(a.id, c.id);
    assert_ne!(b.id, c.id);
    for workspace in [&a, &b, &c] {
        let id = workspace.id.as_str().to_lowercase();
        assert!(!id.contains("quarterly"), "{id}");
        assert!(!id.contains("revenue"), "{id}");
    }
    assert_eq!(first.workspaces().unwrap().len(), 2);

    // A rename never changes the ID.
    let renamed = first.rename_workspace(&a.id, "Something else").unwrap();
    assert_eq!(renamed.record.id, a.id);
    assert_eq!(first.workspace(&a.id).unwrap().name, "Something else");
}

#[test]
fn a_deleted_record_id_and_every_earlier_id_are_never_minted_again() {
    let dir = scratch("no-reuse");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let deleted = store.create_session(&workspace.id).unwrap().record;
    store.create_session(&workspace.id).unwrap();
    let earlier = ledger(&dir);
    assert!(earlier.contains(deleted.id.as_str()));

    // Delete the session by hand; the ledger refuses to forget its ID.
    let connection = raw(&dir);
    let removed = connection
        .execute("DELETE FROM sessions WHERE id = ?1", [deleted.id.as_str()])
        .unwrap();
    assert_eq!(removed, 1);
    let refused = connection.execute(
        "DELETE FROM minted_ids WHERE id = ?1",
        [deleted.id.as_str()],
    );
    assert!(refused.is_err(), "{refused:?}");
    drop(connection);
    assert!(matches!(
        store.session(&deleted.id),
        Err(StoreError::UnknownSession { .. })
    ));
    assert!(ledger(&dir).contains(deleted.id.as_str()));

    // Mint many more IDs of every entity kind, also after a reopen.
    let mut minted = Vec::new();
    for round in 0..2 {
        let store = Store::open(&dir).unwrap();
        for _ in 0..100 {
            let workspace = store.create_workspace(&format!("w{round}")).unwrap();
            let session = store.create_session(&workspace.record.id).unwrap();
            let block = store
                .create_block(&workspace.record.id, &session.record.id, table_config(1))
                .unwrap();
            minted.push(workspace.record.id.to_string());
            minted.push(session.record.id.to_string());
            minted.push(block.record.id.to_string());
            for committed in [workspace.event, session.event, block.event] {
                minted.push(committed.unwrap().id.to_string());
            }
        }
    }
    drop(store);
    let distinct: HashSet<&String> = minted.iter().collect();
    assert_eq!(distinct.len(), minted.len());
    for id in &minted {
        assert_ne!(id, deleted.id.as_str());
        assert!(!earlier.contains(id), "{id} was minted before");
    }
}

#[test]
fn blocks_keep_their_type_and_id_and_advance_their_version_only_on_a_change() {
    let dir = scratch("blocks");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let session = store.create_session(&workspace.id).unwrap().record;

    for (config, other_type) in [
        (sql_config("SELECT 1"), table_config(3)),
        (table_config(3), sql_config("SELECT 1")),
    ] {
        let created = store
            .create_block(&workspace.id, &session.id, config.clone())
            .unwrap();
        let block = created.record.clone();
        assert_eq!(block.block_type(), config.block_type());
        assert_eq!(block.lifecycle, BlockLifecycle::Draft);
        assert_eq!(block.version, 1);
        assert_eq!(block.workspace_id, workspace.id);
        assert_eq!(block.session_id, session.id);
        let event = created.event.unwrap();
        assert_eq!(event.kind, EventKind::BlockCreated);
        assert_eq!(
            event.payload,
            json!({
                "session_id": session.id.as_str(),
                "block_type": config.block_type().as_str(),
                "lifecycle": "draft",
                "version": 1,
            })
        );
        assert_eq!(store.block(&block.id).unwrap(), block);

        // The same configuration changes nothing.
        let same = store
            .update_block_config(&block.id, config.clone())
            .unwrap();
        assert_eq!(same.event, None);
        assert_eq!(same.record.version, 1);

        // A new configuration advances the version by one.
        let changed_config = match &config {
            BlockConfig::Sql(_) => sql_config("SELECT 2"),
            BlockConfig::Table(_) => table_config(4),
        };
        let changed = store
            .update_block_config(&block.id, changed_config.clone())
            .unwrap();
        assert_eq!(changed.record.version, 2);
        assert_eq!(changed.record.config, changed_config);
        let event = changed.event.unwrap();
        assert_eq!(event.kind, EventKind::BlockConfigUpdated);
        assert_eq!(event.payload, json!({"version": 2}));

        // A configuration of the other type is refused: the type is fixed.
        match store.update_block_config(&block.id, other_type.clone()) {
            Err(StoreError::BlockTypeFixed {
                id,
                stored,
                requested,
            }) => {
                assert_eq!(id, block.id);
                assert_eq!(stored, config.block_type());
                assert_eq!(requested, other_type.block_type());
            }
            other => panic!("expected BlockTypeFixed, got {other:?}"),
        }

        // Each lifecycle change advances the version by one; staying put
        // does not.
        let running = store
            .set_block_state(&block.id, BlockLifecycle::Running)
            .unwrap();
        assert_eq!(running.record.version, 3);
        assert_eq!(running.record.lifecycle, BlockLifecycle::Running);
        let event = running.event.unwrap();
        assert_eq!(event.kind, EventKind::BlockStateChanged);
        assert_eq!(
            event.payload,
            json!({"from": "draft", "to": "running", "version": 3})
        );
        let again = store
            .set_block_state(&block.id, BlockLifecycle::Running)
            .unwrap();
        assert_eq!(again.event, None);
        assert_eq!(again.record.version, 3);
        let completed = store
            .set_block_state(&block.id, BlockLifecycle::Completed)
            .unwrap();
        assert_eq!(completed.record.version, 4);

        let stored = store.block(&block.id).unwrap();
        assert_eq!(stored.id, block.id);
        assert_eq!(stored.block_type(), config.block_type());
        assert_eq!(stored.version, 4);
        assert_eq!(stored.lifecycle, BlockLifecycle::Completed);
        assert_eq!(stored.config, changed_config);
        assert_eq!(stored, completed.record);
    }

    let blocks = store.blocks(&workspace.id).unwrap();
    let types: Vec<BlockType> = blocks.iter().map(Block::block_type).collect();
    assert_eq!(types.len(), 2);
    assert!(types.contains(&BlockType::Sql) && types.contains(&BlockType::Table));
    // The workspace and session events, then 4 per block: created, one
    // configuration change and two lifecycle changes.
    assert_eq!(
        seqs(&store.events(&workspace.id).unwrap()),
        one_to(2 + 2 * 4)
    );
}

#[test]
fn a_block_needs_an_open_session_of_its_workspace() {
    let dir = scratch("block-errors");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let other = store.create_workspace("other").unwrap().record;
    let session = store.create_session(&workspace.id).unwrap().record;
    let foreign = store.create_session(&other.id).unwrap().record;

    match store.create_block(&workspace.id, &foreign.id, sql_config("SELECT 1")) {
        Err(StoreError::SessionInOtherWorkspace {
            session,
            workspace: named,
            actual,
        }) => {
            assert_eq!(session, foreign.id);
            assert_eq!(named, workspace.id);
            assert_eq!(actual, other.id);
        }
        other => panic!("expected SessionInOtherWorkspace, got {other:?}"),
    }
    assert!(matches!(
        store.create_block(&workspace.id, &SessionId::mint().unwrap(), sql_config("x")),
        Err(StoreError::UnknownSession { .. })
    ));
    assert!(matches!(
        store.create_block(&WorkspaceId::mint().unwrap(), &session.id, sql_config("x")),
        Err(StoreError::UnknownWorkspace { .. })
    ));
    store.close_session(&session.id).unwrap();
    assert!(matches!(
        store.create_block(&workspace.id, &session.id, sql_config("x")),
        Err(StoreError::SessionClosed { .. })
    ));
    let unknown = BlockId::mint().unwrap();
    assert!(matches!(
        store.block(&unknown),
        Err(StoreError::UnknownBlock { .. })
    ));
    assert!(matches!(
        store.set_block_state(&unknown, BlockLifecycle::Failed),
        Err(StoreError::UnknownBlock { .. })
    ));
    assert!(matches!(
        store.update_block_config(&unknown, sql_config("x")),
        Err(StoreError::UnknownBlock { .. })
    ));
    assert!(store.blocks(&workspace.id).unwrap().is_empty());
}

#[test]
fn a_stored_block_type_and_configuration_are_validated_on_read() {
    let dir = scratch("block-validation");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let session = store.create_session(&workspace.id).unwrap().record;
    let block = store
        .create_block(&workspace.id, &session.id, sql_config("SELECT 1"))
        .unwrap()
        .record;

    let connection = raw(&dir);
    // The schema itself refuses to change a block's type.
    let refused = connection.execute(
        "UPDATE blocks SET block_type = 'table' WHERE id = ?1",
        [block.id.as_str()],
    );
    assert!(refused.is_err(), "{refused:?}");

    // A configuration of another type is reported, not guessed at.
    connection
        .execute(
            "UPDATE blocks SET config = '{\"artifact_id\": \"x\", \"schema\": []}' WHERE id = ?1",
            [block.id.as_str()],
        )
        .unwrap();
    let error = store.block(&block.id).unwrap_err();
    assert!(matches!(error, StoreError::Corrupt { .. }), "{error:?}");
    assert!(
        error.to_string().contains("invalid sql configuration"),
        "{error}"
    );

    // So is a type the store does not know, written past the schema's
    // checks.
    connection
        .execute_batch("DROP TRIGGER blocks_keep_their_type; PRAGMA ignore_check_constraints = ON;")
        .unwrap();
    connection
        .execute(
            "UPDATE blocks SET block_type = 'chart' WHERE id = ?1",
            [block.id.as_str()],
        )
        .unwrap();
    let error = store.block(&block.id).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("the block type `chart` is unknown"),
        "{error}"
    );
    assert!(matches!(
        store.blocks(&workspace.id),
        Err(StoreError::Corrupt { .. })
    ));
}

#[test]
fn every_transition_writes_exactly_one_event_with_the_next_sequence_number() {
    let dir = scratch("one-event-each");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap();
    let id = workspace.record.id.clone();
    let mut expected = vec![(EventKind::WorkspaceCreated, id.to_string())];

    let session = store.create_session(&id).unwrap().record;
    expected.push((EventKind::SessionCreated, session.id.to_string()));
    store.rename_workspace(&id, "renamed").unwrap();
    expected.push((EventKind::WorkspaceRenamed, id.to_string()));
    let block = store
        .create_block(&id, &session.id, sql_config("SELECT 1"))
        .unwrap()
        .record;
    expected.push((EventKind::BlockCreated, block.id.to_string()));
    store
        .update_block_config(&block.id, sql_config("SELECT 2"))
        .unwrap();
    expected.push((EventKind::BlockConfigUpdated, block.id.to_string()));
    store
        .set_block_state(&block.id, BlockLifecycle::Queued)
        .unwrap();
    expected.push((EventKind::BlockStateChanged, block.id.to_string()));
    store.close_session(&session.id).unwrap();
    expected.push((EventKind::SessionClosed, session.id.to_string()));

    let events = store.events(&id).unwrap();
    let recorded: Vec<(EventKind, String)> = events
        .iter()
        .map(|event| (event.kind, event.subject_id.clone()))
        .collect();
    assert_eq!(recorded, expected);
    assert_eq!(seqs(&events), one_to(expected.len()));
    assert!(events.iter().all(|event| event.workspace_id == id));
    assert_eq!(
        store.workspace(&id).unwrap().last_seq,
        u64::try_from(expected.len()).unwrap()
    );
    let ids: HashSet<_> = events.iter().map(|event| event.id.clone()).collect();
    assert_eq!(ids.len(), events.len());
}

#[test]
fn each_workspace_has_its_own_sequence_that_continues_across_a_reopen() {
    let dir = scratch("sequence-reopen");
    let (first, second) = {
        let store = Store::open(&dir).unwrap();
        let first = store.create_workspace("first").unwrap().record.id;
        let second = store.create_workspace("second").unwrap().record.id;
        store.create_session(&first).unwrap();
        store.create_session(&first).unwrap();
        store.create_session(&second).unwrap();
        (first, second)
    };
    for round in 0..3 {
        let store = Store::open(&dir).unwrap();
        let committed = store.create_session(&first).unwrap();
        assert_eq!(committed.event.unwrap().seq, 4 + round);
        store
            .rename_workspace(&second, &format!("second {round}"))
            .unwrap();
    }
    let store = Store::open(&dir).unwrap();
    assert_eq!(seqs(&store.events(&first).unwrap()), one_to(6));
    assert_eq!(seqs(&store.events(&second).unwrap()), one_to(5));
}

#[test]
fn concurrent_writers_never_duplicate_or_skip_a_sequence_number() {
    let dir = scratch("concurrent");
    let first_store = Store::open(&dir).unwrap();
    // A second store on the same file writes through its own connection.
    let second_store = Store::open(&dir).unwrap();
    let workspaces = [
        first_store.create_workspace("a").unwrap().record.id,
        first_store.create_workspace("b").unwrap().record.id,
    ];
    let threads = 8;
    let writes = 40;
    thread::scope(|scope| {
        for thread in 0..threads {
            let store = if thread % 2 == 0 {
                &first_store
            } else {
                &second_store
            };
            let workspaces = &workspaces;
            scope.spawn(move || {
                for write in 0..writes {
                    let workspace = &workspaces[(thread + write) % 2];
                    if write % 3 == 0 {
                        store
                            .rename_workspace(workspace, &format!("t{thread} w{write}"))
                            .unwrap();
                    } else {
                        store.create_session(workspace).unwrap();
                    }
                }
            });
        }
    });

    let mut total = 0;
    let mut by_id = HashMap::new();
    for workspace in &workspaces {
        let events = first_store.events(workspace).unwrap();
        assert_eq!(seqs(&events), one_to(events.len()), "{workspace}");
        assert_eq!(
            first_store.workspace(workspace).unwrap().last_seq,
            u64::try_from(events.len()).unwrap()
        );
        total += events.len();
        for event in events {
            assert!(by_id.insert(event.id.clone(), event).is_none());
        }
    }
    // One creation event per workspace, then one per write; no rename is a
    // no-op, since every new name is distinct.
    assert_eq!(total, 2 + threads * writes);
}

#[test]
fn a_write_failed_after_its_event_leaves_neither_state_nor_event() {
    let dir = scratch("atomic");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("before").unwrap().record;
    let session = store.create_session(&workspace.id).unwrap().record;
    let block = store
        .create_block(&workspace.id, &session.id, sql_config("SELECT 1"))
        .unwrap()
        .record;
    let workspaces = store.workspaces().unwrap();
    let sessions = store.sessions(&workspace.id).unwrap();
    let blocks = store.blocks(&workspace.id).unwrap();
    let events = store.events(&workspace.id).unwrap();
    let ledger_before = ledger(&dir);
    let last_seq = workspace.last_seq + 2;
    assert_eq!(seqs(&events), one_to(3));

    // The check sees, inside the transaction, the event the write just
    // inserted, and then fails the write.
    let event_counts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = std::sync::Arc::clone(&event_counts);
    store
        .set_before_commit(Some(Box::new(move |transaction: &Connection| {
            let count: i64 = transaction
                .query_row("SELECT count(*) FROM events", [], |row| row.get(0))
                .map_err(|error| error.to_string())?;
            seen.lock().unwrap().push(count);
            Err("injected failure".to_owned())
        })))
        .unwrap();

    let failures: Vec<StoreError> = vec![
        store.create_workspace("never").unwrap_err(),
        store.rename_workspace(&workspace.id, "never").unwrap_err(),
        store.create_session(&workspace.id).unwrap_err(),
        store.close_session(&session.id).unwrap_err(),
        store
            .create_block(&workspace.id, &session.id, table_config(1))
            .unwrap_err(),
        store
            .update_block_config(&block.id, sql_config("SELECT 2"))
            .unwrap_err(),
        store
            .set_block_state(&block.id, BlockLifecycle::Running)
            .unwrap_err(),
    ];
    for error in &failures {
        match error {
            StoreError::RolledBack { reason, .. } => assert_eq!(reason, "injected failure"),
            other => panic!("expected RolledBack, got {other:?}"),
        }
    }
    // Each failed write had inserted its event, one more than committed.
    assert_eq!(*event_counts.lock().unwrap(), vec![4; failures.len()]);

    // Neither the state change nor the event is there, nor any minted ID.
    assert_eq!(store.workspaces().unwrap(), workspaces);
    assert_eq!(store.sessions(&workspace.id).unwrap(), sessions);
    assert_eq!(store.blocks(&workspace.id).unwrap(), blocks);
    assert_eq!(store.events(&workspace.id).unwrap(), events);
    assert_eq!(store.workspace(&workspace.id).unwrap().last_seq, last_seq);
    assert_eq!(ledger(&dir), ledger_before);

    // Without the check, the next transition takes the next number.
    store.set_before_commit(None).unwrap();
    let closed = store.close_session(&session.id).unwrap();
    assert_eq!(closed.event.unwrap().seq, last_seq + 1);
    assert_eq!(seqs(&store.events(&workspace.id).unwrap()), one_to(4));
}
