//! Workspaces, sessions, blocks and events through the store: their
//! operations and errors, the IDs the store mints (prefixes, independence
//! from names and state directories, renames, and no reuse after a record is
//! deleted), block types, lifecycle states and versions, exactly one event per
//! transition, per-workspace sequence numbers across reopens and concurrent
//! writers, and a write failed after its event leaving neither state nor
//! event.
//! Keyed writes: one change and the same stored response for a key sent
//! twice, also after a reopen, a reused key refused, a keyed no-op, a failed
//! keyed write storing no key, and a key rolled back with its event.
//! Snapshots taken while a writer commits, events after a cursor, and event
//! retention with its too-old cursor.
//! Sources: registered, listed, shown and removed with one event each, a
//! taken name, an unknown workspace or source refused, a discovery event, a
//! keyed retry returning the first response, a failed write leaving no row
//! and no event, and the sources of a snapshot.
//! Queries and artifacts: keyed SQL blocks on a source of their workspace,
//! every allowed execution state transition accepted with one event, every
//! illegal one refused with the stored state and the event log unchanged,
//! a completion recording its three events atomically, the artifact quota,
//! artifact deletion freeing it, startup interruption of queued and running
//! queries only, keyed replays, and the queries and artifacts of a snapshot.
//! Agent queries: the SQL block and its queued query written in one keyed
//! transaction with two attributed events, the attribution on every later
//! event of the query and copied to its artifact, a replay and a reused key
//! changing nothing, a failure before the commit leaving neither, and no
//! attribution on the events of any other query.
//! An SQL block follows its most recent query: an older query that ends in
//! any terminal state after a newer one was queued leaves the block, its
//! version and the lifecycle its event reports to the newer one, also when
//! startup recovery interrupts two unfinished queries of one block.
//! Approvals: requested pending with their one event in one keyed
//! transaction, settled once with their one event, the same decision again
//! answered with the same record and no event, a different one refused as a
//! conflict, an unknown ID, the timeout never approving, a failure before
//! the commit leaving neither the change nor its event, an open session and
//! a block of its workspace required, and every approval read back with its
//! decision after a reopen.
//! Terminals: created `running` once per key in an open session with their
//! block's one `block.created` event, an invalid terminal, an unknown or
//! closed session and an unknown ID refused, one event per resize and none
//! for the same size, one event for the end, every change of an ended
//! terminal refused with the record and the event log unchanged, a running
//! terminal interrupted exactly once, by a graceful stop or by the restart
//! that finds it running, and the terminal blocks of a snapshot among the
//! other blocks in creation order.
//! Agent blocks: created `running` once per key in an open session with
//! their block's `block.created` and their first message in one
//! transaction, an invalid block, an unknown or closed session and an
//! unknown ID refused, one event per transcript item at the next index, the
//! entries other writes record and texts past their caps refused, a cut
//! text flagged, a session ID recorded once, a turn ended exactly once with
//! its result or without, a busy block and a resume without a session or of
//! an idle block refused, a running block interrupted exactly once, by a
//! graceful stop or by the restart that finds it running, with its
//! transcript kept, bounded transcript pages, a tool permission recorded
//! with the policy's outcome or with an approval of its block in one keyed
//! transaction and its outcome recorded once when the approval settles, and
//! an agent query that names its origin Agent block in its query, its
//! artifact and its artifact's event.
//!
//! Deleted and corrupted records are made by hand with `rusqlite`, since the
//! store offers no delete.
//! Every path a test creates lives in its own directory under
//! `CARGO_TARGET_TMPDIR`.

mod scratch_support;

use std::collections::{HashMap, HashSet};
use std::num::NonZeroU64;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use noetaxis_core::Engine;
use noetaxis_daemon::id::{
    ApprovalId, ArtifactId, BlockId, DeviceId, QueryId, SessionId, SourceId, WorkspaceId,
};
use noetaxis_daemon::store::{
    Agent, AgentInterruption, AgentPermission, AgentPermissionDecision, AgentQuery, AgentState,
    AgentStateReason, AgentTurnStart, Approval, ApprovalDecider, ApprovalState, Artifact, Block,
    BlockConfig, BlockLifecycle, BlockLimits, BlockType, Committed, DATABASE_FILE, Event,
    EventKind, EventsAfter, ExecutionState, KeyedWrite, MAX_AGENT_NAME_BYTES, NewAgent,
    NewAgentPermission, NewAgentQuery, NewAgentTurn, NewApproval, NewArtifact, NewSource,
    NewTerminal, Query, QueryError, Session, SessionState, SettleOutcome, Settlement, Snapshot,
    Source, SourceDiscovery, SourceKind, SqlBlock, Store, StoreError, TableBlock, TableColumn,
    Terminal, TerminalBlock, TerminalExitReason, TerminalExitStatus, TerminalInterruption,
    TerminalSize, TerminalState, Workspace,
};
use noetaxis_protocol::{
    AgentPermissionOutcome, AgentTranscriptEntry, AgentTranscriptItem, AgentTurnOutcome,
    AgentTurnResult, BoundedText, InvalidLineReason, MAX_AGENT_EXCERPT_BYTES,
    MAX_AGENT_MESSAGE_BYTES, MAX_AGENT_TOOL_INPUT_BYTES, MAX_AGENT_TOOL_RESULT_BYTES,
    MAX_TRANSCRIPT_PAGE_ITEMS, Principal,
};
use rusqlite::Connection;
use serde_json::json;

use scratch_support::Scratch;

/// A fresh state directory for one test, under the target tmp dir, that no
/// other test or run uses; it does not exist yet.
fn scratch(test: &str) -> Scratch {
    scratch_support::scratch("noetaxis-daemon-store", test)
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
        artifact_available: true,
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
            BlockConfig::Terminal(_) | BlockConfig::Agent => {
                panic!("a terminal or Agent block is not created here")
            }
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

/// The response the tests store for a keyed workspace write: the record's ID
/// and the sequence number of its event, if it recorded one.
fn render_workspace(committed: &Committed<Workspace>) -> Result<String, String> {
    Ok(json!({
        "id": committed.record.id.as_str(),
        "seq": committed.event.as_ref().map(|event| event.seq),
    })
    .to_string())
}

/// The response the tests store for a keyed session write.
fn render_session(committed: &Committed<Session>) -> Result<String, String> {
    Ok(json!({
        "id": committed.record.id.as_str(),
        "state": committed.record.state.as_str(),
        "seq": committed.event.as_ref().map(|event| event.seq),
    })
    .to_string())
}

/// What a keyed write that made its change committed, and its response.
fn applied<T: std::fmt::Debug>(write: KeyedWrite<T>) -> (Committed<T>, String) {
    match write {
        KeyedWrite::Applied {
            committed,
            response,
        } => (committed, response),
        other => panic!("expected Applied, got {other:?}"),
    }
}

/// The stored response a keyed write that changed nothing returned.
fn replayed<T: std::fmt::Debug>(write: KeyedWrite<T>) -> String {
    match write {
        KeyedWrite::Replayed { response } => response,
        other => panic!("expected Replayed, got {other:?}"),
    }
}

/// Every idempotency key of the store of `dir`, with the workspace and the
/// sequence position it belongs to, by workspace and position.
fn stored_keys(dir: &Path) -> Vec<(String, String, u64)> {
    raw(dir)
        .prepare("SELECT key, workspace_id, seq FROM idempotency_keys ORDER BY workspace_id, seq")
        .unwrap()
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get::<_, i64>(2)?))
        })
        .unwrap()
        .map(|row| {
            let (key, workspace_id, seq) = row.unwrap();
            (key, workspace_id, u64::try_from(seq).unwrap())
        })
        .collect()
}

/// The events of `id` after `after`, at most `limit`, by sequence number,
/// with the oldest retained and the latest sequence number.
fn page(store: &Store, id: &WorkspaceId, after: u64, limit: usize) -> (Vec<u64>, u64, u64) {
    match store.events_after(id, after, limit).unwrap() {
        EventsAfter::Events {
            events,
            first_retained,
            latest,
        } => (seqs(&events), first_retained, latest),
        other => panic!("expected Events after {after}, got {other:?}"),
    }
}

#[test]
fn a_keyed_write_sent_twice_commits_once_and_returns_the_same_response() {
    let dir = scratch("keyed-twice");
    let store = Store::open(&dir).unwrap();

    let create = |store: &Store| {
        store
            .create_workspace_keyed("w", "key-create", "create w", render_workspace)
            .unwrap()
    };
    let (created, create_response) = applied(create(&store));
    let workspace = created.record;
    assert_eq!(replayed(create(&store)), create_response);

    let open = |store: &Store| {
        store
            .create_session_keyed(&workspace.id, "key-open", "open", render_session)
            .unwrap()
    };
    let (opened, open_response) = applied(open(&store));
    let session = opened.record;
    assert_eq!(replayed(open(&store)), open_response);

    let rename = |store: &Store| {
        store
            .rename_workspace_keyed(
                &workspace.id,
                "renamed",
                "key-rename",
                "rename to renamed",
                render_workspace,
            )
            .unwrap()
    };
    let (renamed, rename_response) = applied(rename(&store));
    assert_eq!(renamed.event.unwrap().seq, 3);
    assert_eq!(replayed(rename(&store)), rename_response);

    let close = |store: &Store| {
        store
            .close_session_keyed(&session.id, "key-close", "close", render_session)
            .unwrap()
    };
    let (closed, close_response) = applied(close(&store));
    assert_eq!(closed.record.state, SessionState::Closed);
    // The retry returns the first response, not the closed-session error.
    assert_eq!(replayed(close(&store)), close_response);

    // One record, one event and one sequence number per key.
    let events = store.events(&workspace.id).unwrap();
    assert_eq!(seqs(&events), one_to(4));
    assert_eq!(store.workspaces().unwrap().len(), 1);
    assert_eq!(store.sessions(&workspace.id).unwrap(), [closed.record]);
    let id = workspace.id.to_string();
    assert_eq!(
        stored_keys(&dir),
        [
            ("key-create".to_owned(), id.clone(), 1),
            ("key-open".to_owned(), id.clone(), 2),
            ("key-rename".to_owned(), id.clone(), 3),
            ("key-close".to_owned(), id.clone(), 4),
        ]
    );
    let ledger_before = ledger(&dir);

    // The keys outlive the store: after a reopen, and through a second store
    // on the same file, every retry returns its first response.
    drop(store);
    let store = Store::open(&dir).unwrap();
    let second = Store::open(&dir).unwrap();
    for store in [&store, &second] {
        assert_eq!(replayed(create(store)), create_response);
        assert_eq!(replayed(open(store)), open_response);
        assert_eq!(replayed(rename(store)), rename_response);
        assert_eq!(replayed(close(store)), close_response);
    }
    assert_eq!(store.events(&workspace.id).unwrap(), events);
    assert_eq!(store.workspaces().unwrap().len(), 1);
    assert_eq!(ledger(&dir), ledger_before);
}

#[test]
fn a_key_reused_with_another_request_is_refused_and_changes_nothing() {
    let dir = scratch("keyed-reused");
    let store = Store::open(&dir).unwrap();
    let (created, response) = applied(
        store
            .create_workspace_keyed("w", "key", "create w", render_workspace)
            .unwrap(),
    );
    let workspace = created.record;
    let workspaces = store.workspaces().unwrap();
    let events = store.events(&workspace.id).unwrap();
    let ledger_before = ledger(&dir);

    let is_reused = |result: Result<(), StoreError>| match result {
        Err(StoreError::IdempotencyKeyReused { key }) => assert_eq!(key, "key"),
        other => panic!("expected IdempotencyKeyReused, got {other:?}"),
    };
    is_reused(
        store
            .create_workspace_keyed("other", "key", "create other", render_workspace)
            .map(drop),
    );
    is_reused(
        store
            .create_session_keyed(&workspace.id, "key", "open", render_session)
            .map(drop),
    );
    is_reused(
        store
            .rename_workspace_keyed(&workspace.id, "x", "key", "rename", render_workspace)
            .map(drop),
    );
    assert_eq!(
        store
            .create_workspace_keyed("other", "key", "create other", render_workspace)
            .unwrap_err()
            .to_string(),
        "the idempotency key `key` was used before for another request"
    );

    assert_eq!(store.workspaces().unwrap(), workspaces);
    assert_eq!(store.events(&workspace.id).unwrap(), events);
    assert!(store.sessions(&workspace.id).unwrap().is_empty());
    assert_eq!(ledger(&dir), ledger_before);
    // The first request still gets its response.
    assert_eq!(
        replayed(
            store
                .create_workspace_keyed("w", "key", "create w", render_workspace)
                .unwrap()
        ),
        response
    );
}

#[test]
fn a_keyed_rename_to_the_same_name_stores_its_key_and_records_no_event() {
    let dir = scratch("keyed-no-op");
    let store = Store::open(&dir).unwrap();
    // An unkeyed write stores no key.
    let workspace = store.create_workspace("same").unwrap().record;
    assert!(stored_keys(&dir).is_empty());

    let rename_same = |store: &Store| {
        store
            .rename_workspace_keyed(
                &workspace.id,
                "same",
                "key-same",
                "rename to same",
                render_workspace,
            )
            .unwrap()
    };
    let (unchanged, response) = applied(rename_same(&store));
    assert_eq!(unchanged.event, None);
    assert_eq!(unchanged.record, workspace);
    assert_eq!(response, render_workspace(&unchanged).unwrap());
    // The key sits at the workspace's latest sequence number.
    assert_eq!(
        stored_keys(&dir),
        [("key-same".to_owned(), workspace.id.to_string(), 1)]
    );
    assert_eq!(seqs(&store.events(&workspace.id).unwrap()), one_to(1));
    assert_eq!(replayed(rename_same(&store)), response);

    // After a real rename, the no-op's key still answers with its first
    // response and does not rename the workspace back.
    let (renamed, _) = applied(
        store
            .rename_workspace_keyed(
                &workspace.id,
                "other",
                "key-other",
                "rename to other",
                render_workspace,
            )
            .unwrap(),
    );
    assert_eq!(renamed.event.unwrap().seq, 2);
    assert_eq!(replayed(rename_same(&store)), response);
    assert_eq!(store.workspace(&workspace.id).unwrap().name, "other");
    assert_eq!(seqs(&store.events(&workspace.id).unwrap()), one_to(2));
}

#[test]
fn a_failed_keyed_write_stores_no_key() {
    let dir = scratch("keyed-failed");
    let store = Store::open(&dir).unwrap();

    let unknown = SessionId::mint().unwrap();
    assert!(matches!(
        store.close_session_keyed(&unknown, "key", "close unknown", render_session),
        Err(StoreError::UnknownSession { .. })
    ));
    assert!(matches!(
        store.create_workspace_keyed(" ", "key", "create blank", render_workspace),
        Err(StoreError::EmptyName)
    ));
    // A response that cannot be rendered rolls the write back.
    match store.create_workspace_keyed("w", "key", "create w", |_| {
        Err::<String, _>("cannot render")
    }) {
        Err(StoreError::ResponseNotRendered { reason, .. }) => assert_eq!(reason, "cannot render"),
        other => panic!("expected ResponseNotRendered, got {other:?}"),
    }
    assert!(stored_keys(&dir).is_empty());
    assert!(store.workspaces().unwrap().is_empty());
    assert!(ledger(&dir).is_empty());

    // The key is still free, for any request.
    let (created, _) = applied(
        store
            .create_workspace_keyed("w", "key", "create w", render_workspace)
            .unwrap(),
    );
    assert_eq!(created.event.unwrap().seq, 1);
    assert_eq!(stored_keys(&dir).len(), 1);
}

#[test]
fn a_keyed_write_failed_before_its_commit_rolls_back_its_key_with_its_event() {
    let dir = scratch("keyed-atomic");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let ledger_before = ledger(&dir);

    // The check sees, inside the transaction, the key and the event the
    // write just inserted, and then fails the write.
    let counts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = std::sync::Arc::clone(&counts);
    store
        .set_before_commit(Some(Box::new(move |transaction: &Connection| {
            let count = |table: &str| {
                transaction
                    .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                        row.get::<_, i64>(0)
                    })
                    .map_err(|error| error.to_string())
            };
            seen.lock()
                .unwrap()
                .push((count("idempotency_keys")?, count("events")?));
            Err("injected failure".to_owned())
        })))
        .unwrap();

    let failures = [
        store
            .create_session_keyed(&workspace.id, "key-open", "open", render_session)
            .unwrap_err(),
        // A keyed no-op commits its key alone, and rolls it back alone.
        store
            .rename_workspace_keyed(&workspace.id, "w", "key-same", "same", render_workspace)
            .unwrap_err(),
    ];
    for error in &failures {
        match error {
            StoreError::RolledBack { reason, .. } => assert_eq!(reason, "injected failure"),
            other => panic!("expected RolledBack, got {other:?}"),
        }
    }
    assert_eq!(*counts.lock().unwrap(), [(1, 2), (1, 1)]);

    assert!(stored_keys(&dir).is_empty());
    assert_eq!(seqs(&store.events(&workspace.id).unwrap()), one_to(1));
    assert!(store.sessions(&workspace.id).unwrap().is_empty());
    assert_eq!(ledger(&dir), ledger_before);

    // Without the check, the same key makes the write.
    store.set_before_commit(None).unwrap();
    let (opened, _) = applied(
        store
            .create_session_keyed(&workspace.id, "key-open", "open", render_session)
            .unwrap(),
    );
    assert_eq!(opened.event.unwrap().seq, 2);
    assert_eq!(
        stored_keys(&dir),
        [("key-open".to_owned(), workspace.id.to_string(), 2)]
    );
}

/// What a workspace holds, as far as its events tell: its name, the
/// sequence number, its sessions with their states, its blocks with their
/// lifecycle states and versions, its sources, its queries with their
/// execution states and its artifacts, in the order they were created.
#[derive(Debug, PartialEq, Eq)]
struct Projection {
    name: String,
    seq: u64,
    sessions: Vec<(String, SessionState)>,
    blocks: Vec<(String, BlockLifecycle, u64)>,
    sources: Vec<String>,
    queries: Vec<(String, ExecutionState)>,
    artifacts: Vec<String>,
}

fn project_snapshot(snapshot: &Snapshot) -> Projection {
    Projection {
        name: snapshot.workspace.name.clone(),
        seq: snapshot.seq(),
        sessions: snapshot
            .sessions
            .iter()
            .map(|session| (session.id.to_string(), session.state))
            .collect(),
        blocks: snapshot
            .blocks
            .iter()
            .map(|block| (block.id.to_string(), block.lifecycle, block.version))
            .collect(),
        sources: snapshot
            .sources
            .iter()
            .map(|source| source.id.to_string())
            .collect(),
        queries: snapshot
            .queries
            .iter()
            .map(|query| (query.id.to_string(), query.state))
            .collect(),
        artifacts: snapshot
            .artifacts
            .iter()
            .map(|artifact| artifact.id.to_string())
            .collect(),
    }
}

/// The state the events from the first one replay to.
fn project_events(events: &[Event]) -> Projection {
    let mut projection = Projection {
        name: String::new(),
        seq: 0,
        sessions: Vec::new(),
        blocks: Vec::new(),
        sources: Vec::new(),
        queries: Vec::new(),
        artifacts: Vec::new(),
    };
    for event in events {
        assert_eq!(event.seq, projection.seq + 1);
        projection.seq = event.seq;
        let text = |key: &str| event.payload[key].as_str().unwrap().to_owned();
        match event.kind {
            EventKind::WorkspaceCreated => projection.name = text("name"),
            EventKind::WorkspaceRenamed => projection.name = text("to"),
            EventKind::SessionCreated => projection
                .sessions
                .push((event.subject_id.clone(), SessionState::Open)),
            EventKind::SessionClosed => {
                let session = projection
                    .sessions
                    .iter_mut()
                    .find(|(id, _)| *id == event.subject_id)
                    .unwrap();
                session.1 = SessionState::Closed;
            }
            EventKind::BlockCreated => {
                projection.blocks.push((
                    event.subject_id.clone(),
                    BlockLifecycle::parse(&text("lifecycle")).unwrap(),
                    1,
                ));
            }
            EventKind::BlockConfigUpdated | EventKind::BlockStateChanged => {
                let block = projection
                    .blocks
                    .iter_mut()
                    .find(|(id, _, _)| *id == event.subject_id)
                    .unwrap();
                if event.kind == EventKind::BlockStateChanged {
                    block.1 = BlockLifecycle::parse(&text("to")).unwrap();
                }
                block.2 = event.payload["version"].as_u64().unwrap();
            }
            EventKind::SourceRegistered => projection.sources.push(event.subject_id.clone()),
            EventKind::SourceRemoved => projection.sources.retain(|id| *id != event.subject_id),
            EventKind::SourceDiscovered => {}
            EventKind::QueryQueued
            | EventKind::QueryRunning
            | EventKind::QueryCompleted
            | EventKind::QueryFailed
            | EventKind::QueryCancelled
            | EventKind::QueryInterrupted => {
                let state = ExecutionState::parse(&text("state")).unwrap();
                if event.kind == EventKind::QueryQueued {
                    projection.queries.push((event.subject_id.clone(), state));
                } else {
                    let query = projection
                        .queries
                        .iter_mut()
                        .find(|(id, _)| *id == event.subject_id)
                        .unwrap();
                    query.1 = state;
                }
                // The SQL block is as the event says it is after the
                // transaction, which only its most recent query moves.
                let block = projection
                    .blocks
                    .iter_mut()
                    .find(|(id, _, _)| *id == text("block_id"))
                    .unwrap();
                block.1 = BlockLifecycle::parse(&text("block_lifecycle")).unwrap();
                block.2 = event.payload["block_version"].as_u64().unwrap();
            }
            EventKind::ArtifactCreated => projection.artifacts.push(event.subject_id.clone()),
            EventKind::ArtifactDeleted => {
                projection.artifacts.retain(|id| *id != event.subject_id);
                let block = projection
                    .blocks
                    .iter_mut()
                    .find(|(id, _, _)| *id == text("block_id"))
                    .unwrap();
                block.2 = event.payload["block_version"].as_u64().unwrap();
            }
            // A snapshot holds no approvals: they are read through their
            // list.
            EventKind::ApprovalRequested
            | EventKind::ApprovalApproved
            | EventKind::ApprovalDenied => {}
            // A terminal's end and an Agent block's turn move its block as
            // the event says; a resize, a transcript item and a recorded
            // session leave it.
            EventKind::TerminalExited
            | EventKind::TerminalInterrupted
            | EventKind::AgentTurnStarted
            | EventKind::AgentTurnEnded
            | EventKind::AgentInterrupted => {
                let block = projection
                    .blocks
                    .iter_mut()
                    .find(|(id, _, _)| *id == event.subject_id)
                    .unwrap();
                block.1 = BlockLifecycle::parse(&text("block_lifecycle")).unwrap();
                block.2 = event.payload["block_version"].as_u64().unwrap();
            }
            EventKind::TerminalResized
            | EventKind::AgentItemAppended
            | EventKind::AgentSessionRecorded => {}
        }
    }
    projection
}

#[test]
fn a_snapshot_is_the_state_at_its_sequence_number_while_a_writer_commits() {
    let dir = scratch("snapshot-concurrent");
    let store = Store::open(&dir).unwrap();
    let id = store.create_workspace("w").unwrap().record.id;
    let done = AtomicBool::new(false);

    let mut snapshots = thread::scope(|scope| {
        scope.spawn(|| {
            let mut open = Vec::new();
            let mut sources = Vec::new();
            for round in 0..80 {
                match round % 4 {
                    0 => {
                        store.rename_workspace(&id, &format!("w{round}")).unwrap();
                        let source = store
                            .register_source(
                                &id,
                                &new_source(&format!("s{round}"), SourceKind::Csv),
                            )
                            .unwrap()
                            .record;
                        sources.push(source.id);
                    }
                    1 => open.push(store.create_session(&id).unwrap().record.id),
                    2 => {
                        let session = open.last().unwrap();
                        let block = store
                            .create_block(&id, session, sql_config("SELECT 1"))
                            .unwrap()
                            .record;
                        store
                            .set_block_state(&block.id, BlockLifecycle::Running)
                            .unwrap();
                        let terminal = create_terminal(
                            &store,
                            session,
                            &new_terminal("/bin/sh"),
                            &format!("terminal-{round}"),
                        )
                        .record;
                        store
                            .resize_terminal(
                                &terminal.id,
                                TerminalSize {
                                    rows: 40,
                                    cols: 100,
                                },
                            )
                            .unwrap();
                        if round % 8 == 2 {
                            store
                                .exit_terminal(&terminal.id, TerminalExitStatus::Code(0), 0)
                                .unwrap();
                        }
                        let agent = create_agent(
                            &store,
                            session,
                            "How many rows?",
                            &format!("agent-{round}"),
                        )
                        .record;
                        store
                            .append_agent_items(&agent.id, &output_entries()[..2])
                            .unwrap();
                        if round % 8 == 2 {
                            store
                                .finish_agent_turn(&agent.id, &success("done"))
                                .unwrap();
                        }
                    }
                    _ => {
                        store.close_session(&open.remove(0)).unwrap();
                        if round % 8 == 7 {
                            store.remove_source(&sources.remove(0)).unwrap();
                        }
                    }
                }
            }
            done.store(true, Ordering::SeqCst);
        });
        let mut snapshots = Vec::new();
        loop {
            let finished = done.load(Ordering::SeqCst);
            snapshots.push(store.snapshot(&id).unwrap());
            if finished {
                return snapshots;
            }
        }
    });
    snapshots.push(store.snapshot(&id).unwrap());

    let events = store.events(&id).unwrap();
    let last = snapshots.last().unwrap();
    assert_eq!(last.seq(), u64::try_from(events.len()).unwrap());
    assert_eq!(last.workspace, store.workspace(&id).unwrap());
    assert_eq!(last.sessions, store.sessions(&id).unwrap());
    let (agent_blocks, blocks): (Vec<Block>, Vec<Block>) = last
        .blocks
        .iter()
        .cloned()
        .partition(|block| block.block_type() == BlockType::Agent);
    let agents: Vec<Block> = store
        .agents(&id)
        .unwrap()
        .iter()
        .map(Agent::block)
        .collect();
    assert_eq!(agent_blocks, agents);
    assert_eq!(agents.len(), 20);
    let (terminal_blocks, blocks): (Vec<Block>, Vec<Block>) = blocks
        .into_iter()
        .partition(|block| block.block_type() == BlockType::Terminal);
    assert_eq!(blocks, store.blocks(&id).unwrap());
    let terminals: Vec<Block> = store
        .terminals(&id)
        .unwrap()
        .iter()
        .map(Terminal::block)
        .collect();
    assert_eq!(terminal_blocks, terminals);
    assert_eq!(terminals.len(), 20);
    assert_eq!(last.sources, store.sources(&id).unwrap());
    for snapshot in &snapshots {
        let seq = usize::try_from(snapshot.seq()).unwrap();
        assert_eq!(
            project_snapshot(snapshot),
            project_events(&events[..seq]),
            "snapshot at {seq}"
        );
    }

    let unknown = WorkspaceId::mint().unwrap();
    assert!(matches!(
        store.snapshot(&unknown),
        Err(StoreError::UnknownWorkspace { .. })
    ));
}

#[test]
fn events_after_a_cursor_are_exactly_the_later_ones_in_order() {
    let dir = scratch("events-after");
    let store = Store::open(&dir).unwrap();
    let id = store.create_workspace("w").unwrap().record.id;
    let other = store.create_workspace("other").unwrap().record.id;
    for _ in 0..9 {
        store.create_session(&id).unwrap();
        store.create_session(&other).unwrap();
    }
    assert_eq!(page(&store, &id, 0, 0), (vec![], 1, 10));
    assert_eq!(page(&store, &id, 0, 100), (one_to(10), 1, 10));
    assert_eq!(page(&store, &id, 3, 4), (vec![4, 5, 6, 7], 1, 10));
    assert_eq!(page(&store, &id, 9, 100), (vec![10], 1, 10));
    assert_eq!(page(&store, &id, 10, 100), (vec![], 1, 10));
    assert_eq!(page(&store, &id, 25, 100), (vec![], 1, 10));
    match store.events_after(&id, 0, 100).unwrap() {
        EventsAfter::Events { events, .. } => assert_eq!(events, store.events(&id).unwrap()),
        other => panic!("expected Events, got {other:?}"),
    }

    // Following page by page from any cursor yields every later event once.
    for start in 0..=10 {
        let mut cursor = start;
        let mut followed = Vec::new();
        loop {
            let (seqs, _, _) = page(&store, &id, cursor, 3);
            let Some(&last) = seqs.last() else { break };
            followed.extend(seqs);
            cursor = last;
        }
        assert_eq!(followed, ((start + 1)..=10).collect::<Vec<u64>>());
    }

    assert!(matches!(
        store.events_after(&WorkspaceId::mint().unwrap(), 0, 10),
        Err(StoreError::UnknownWorkspace { .. })
    ));
}

#[test]
fn retention_keeps_the_last_events_and_answers_an_older_cursor_as_too_old() {
    let dir = scratch("retention");
    let keep = NonZeroU64::new(3);
    let store = Store::open(&dir).unwrap().with_event_retention(keep);
    assert_eq!(store.event_retention(), keep);

    let (created, _) = applied(
        store
            .create_workspace_keyed("w", "key-create", "create", render_workspace)
            .unwrap(),
    );
    let id = created.record.id.clone();
    let mut event_ids = vec![created.event.unwrap().id];
    let other = store.create_workspace("other").unwrap().record.id;
    // Sessions 0 to 8 take sequence numbers 2 to 10.
    let mut responses = Vec::new();
    for n in 0..9 {
        let (opened, response) = applied(
            store
                .create_session_keyed(
                    &id,
                    &format!("key-{n}"),
                    &format!("open {n}"),
                    render_session,
                )
                .unwrap(),
        );
        event_ids.push(opened.event.unwrap().id);
        responses.push(response);
    }

    // The last three events and their keys stay; other workspaces keep theirs.
    assert_eq!(seqs(&store.events(&id).unwrap()), [8, 9, 10]);
    assert_eq!(seqs(&store.events(&other).unwrap()), [1]);
    assert_eq!(store.workspace(&id).unwrap().last_seq, 10);
    assert_eq!(store.sessions(&id).unwrap().len(), 9);
    let workspace = id.to_string();
    assert_eq!(
        stored_keys(&dir)
            .into_iter()
            .filter(|(_, owner, _)| *owner == workspace)
            .collect::<Vec<_>>(),
        [
            ("key-6".to_owned(), workspace.clone(), 8),
            ("key-7".to_owned(), workspace.clone(), 9),
            ("key-8".to_owned(), workspace.clone(), 10),
        ]
    );
    // The IDs of deleted events stay minted.
    let ledger = ledger(&dir);
    for event_id in &event_ids {
        assert!(ledger.contains(event_id.as_str()), "{event_id}");
    }

    // A cursor at the edge of the retained range reads on; an older one is
    // answered as too old, never with a gap.
    assert_eq!(page(&store, &id, 7, 100), (vec![8, 9, 10], 8, 10));
    assert_eq!(page(&store, &id, 10, 100), (vec![], 8, 10));
    for after in [0, 1, 6] {
        assert_eq!(
            store.events_after(&id, after, 100).unwrap(),
            EventsAfter::TooOld {
                after,
                first_retained: 8,
                latest: 10,
            }
        );
    }
    // A client then takes a snapshot and follows from its sequence number.
    let snapshot = store.snapshot(&id).unwrap();
    assert_eq!(snapshot.seq(), 10);
    assert_eq!(page(&store, &id, snapshot.seq(), 100), (vec![], 8, 10));
    store.create_session(&other).unwrap();
    let (opened, _) = applied(
        store
            .create_session_keyed(&id, "key-new", "open new", render_session)
            .unwrap(),
    );
    assert_eq!(opened.event.unwrap().seq, 11);
    assert_eq!(page(&store, &id, snapshot.seq(), 100), (vec![11], 9, 11));

    // A retained key still replays; an expired one makes its write again.
    assert_eq!(
        replayed(
            store
                .create_session_keyed(&id, "key-8", "open 8", render_session)
                .unwrap()
        ),
        responses[8]
    );
    let (again, response) = applied(
        store
            .create_session_keyed(&id, "key-0", "open 0", render_session)
            .unwrap(),
    );
    assert_eq!(again.event.unwrap().seq, 12);
    assert_ne!(response, responses[0]);
    assert_eq!(seqs(&store.events(&id).unwrap()), [10, 11, 12]);

    // A store without retention on the same file deletes no event.
    drop(store);
    let plain = Store::open(&dir).unwrap();
    assert_eq!(plain.event_retention(), None);
    plain.create_session(&id).unwrap();
    assert_eq!(seqs(&plain.events(&id).unwrap()), [10, 11, 12, 13]);
}

fn new_source(name: &str, kind: SourceKind) -> NewSource {
    NewSource {
        name: name.to_owned(),
        kind,
        location: format!("/data/{name}"),
        credential: None,
    }
}

fn discovery(revision: u64) -> SourceDiscovery {
    SourceDiscovery {
        revision,
        tables: 3,
        relationships: 2,
    }
}

/// The response the tests store for a keyed source write.
fn render_source(committed: &Committed<Source>) -> Result<String, String> {
    Ok(json!({
        "id": committed.record.id.as_str(),
        "name": committed.record.name,
        "seq": committed.event.as_ref().map(|event| event.seq),
    })
    .to_string())
}

/// The rows of the sources table of the store of `dir`, read past the store.
fn source_rows(dir: &Path) -> Vec<(String, String, String)> {
    raw(dir)
        .prepare("SELECT id, workspace_id, name FROM sources ORDER BY rowid")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn sources_are_registered_listed_shown_and_removed_with_one_event_each() {
    let dir = scratch("sources");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let other = store.create_workspace("other").unwrap().record;
    assert!(store.sources(&workspace.id).unwrap().is_empty());

    let reference = json!({"env": "WAREHOUSE_PASSWORD"});
    let warehouse = store
        .register_source(
            &workspace.id,
            &NewSource {
                name: "warehouse".to_owned(),
                kind: SourceKind::Postgres,
                location: "postgresql://reader@db.example/warehouse".to_owned(),
                credential: Some(reference.clone()),
            },
        )
        .unwrap();
    let record = warehouse.record.clone();
    assert!(record.id.as_str().starts_with("src_"), "{}", record.id);
    assert_eq!(record.workspace_id, workspace.id);
    assert_eq!(record.name, "warehouse");
    assert_eq!(record.kind, SourceKind::Postgres);
    assert_eq!(record.location, "postgresql://reader@db.example/warehouse");
    assert_eq!(record.credential, Some(reference));
    assert_eq!(record.created_at, record.updated_at);
    let event = warehouse.event.unwrap();
    assert_eq!(event.kind, EventKind::SourceRegistered);
    assert_eq!(event.subject_id, record.id.as_str());
    assert_eq!(event.workspace_id, workspace.id);
    assert_eq!(event.seq, 2);
    assert_eq!(
        event.payload,
        json!({"name": "warehouse", "kind": "postgres"})
    );

    // Every kind registers; another workspace may use a taken name.
    let mut registered = vec![record.clone()];
    for kind in SourceKind::ALL {
        if kind != SourceKind::Postgres {
            registered.push(
                store
                    .register_source(&workspace.id, &new_source(kind.as_str(), kind))
                    .unwrap()
                    .record,
            );
        }
    }
    let elsewhere = store
        .register_source(&other.id, &new_source("warehouse", SourceKind::Csv))
        .unwrap()
        .record;
    assert_ne!(elsewhere.id, record.id);
    assert_eq!(store.sources(&workspace.id).unwrap(), registered);
    assert_eq!(
        store.sources(&other.id).unwrap(),
        std::slice::from_ref(&elsewhere)
    );
    assert_eq!(store.source(&record.id).unwrap(), record);

    // Removal deletes the row, keeps the minted ID and records one event.
    let last_seq = store.workspace(&workspace.id).unwrap().last_seq;
    let removed = store.remove_source(&record.id).unwrap();
    assert_eq!(removed.record, record);
    let event = removed.event.unwrap();
    assert_eq!(event.kind, EventKind::SourceRemoved);
    assert_eq!(event.subject_id, record.id.as_str());
    assert_eq!(event.seq, last_seq + 1);
    assert_eq!(
        event.payload,
        json!({"name": "warehouse", "kind": "postgres"})
    );
    assert!(matches!(
        store.source(&record.id),
        Err(StoreError::UnknownSource { id }) if id == record.id
    ));
    assert_eq!(store.sources(&workspace.id).unwrap(), registered[1..]);
    assert!(ledger(&dir).contains(record.id.as_str()));
    assert!(
        source_rows(&dir)
            .iter()
            .all(|(id, _, _)| id != record.id.as_str())
    );

    // The name is free again, for a source with a new ID.
    let again = store
        .register_source(&workspace.id, &new_source("warehouse", SourceKind::Sqlite))
        .unwrap()
        .record;
    assert_ne!(again.id, record.id);

    // Everything is there again after a reopen.
    drop(store);
    let store = Store::open(&dir).unwrap();
    let mut expected = registered[1..].to_vec();
    expected.push(again);
    assert_eq!(store.sources(&workspace.id).unwrap(), expected);
    assert_eq!(store.sources(&other.id).unwrap(), [elsewhere]);
}

#[test]
fn a_taken_name_an_empty_name_and_an_unknown_workspace_or_source_are_refused() {
    let dir = scratch("sources-refused");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let kept = store
        .register_source(&workspace.id, &new_source("orders", SourceKind::Csv))
        .unwrap()
        .record;
    let events = store.events(&workspace.id).unwrap();
    let rows = source_rows(&dir);
    let ledger_before = ledger(&dir);

    match store.register_source(&workspace.id, &new_source("orders", SourceKind::Parquet)) {
        Err(StoreError::SourceNameTaken {
            workspace: refused,
            name,
        }) => {
            assert_eq!(refused, workspace.id);
            assert_eq!(name, "orders");
        }
        other => panic!("expected SourceNameTaken, got {other:?}"),
    }
    assert_eq!(
        store
            .register_source(&workspace.id, &new_source("orders", SourceKind::Csv))
            .unwrap_err()
            .to_string(),
        format!(
            "workspace {} already has a source named `orders`",
            workspace.id
        )
    );
    for name in ["", "  "] {
        assert!(matches!(
            store.register_source(&workspace.id, &new_source(name, SourceKind::Csv)),
            Err(StoreError::EmptySourceName)
        ));
    }
    let unknown_workspace = WorkspaceId::mint().unwrap();
    match store.register_source(&unknown_workspace, &new_source("x", SourceKind::Csv)) {
        Err(StoreError::UnknownWorkspace { id }) => assert_eq!(id, unknown_workspace),
        other => panic!("expected UnknownWorkspace, got {other:?}"),
    }
    assert!(matches!(
        store.sources(&unknown_workspace),
        Err(StoreError::UnknownWorkspace { .. })
    ));
    let unknown = SourceId::mint().unwrap();
    let is_unknown = |result: Result<(), StoreError>| match result {
        Err(StoreError::UnknownSource { id }) => assert_eq!(id, unknown),
        other => panic!("expected UnknownSource, got {other:?}"),
    };
    is_unknown(store.source(&unknown).map(drop));
    is_unknown(store.remove_source(&unknown).map(drop));
    is_unknown(
        store
            .record_source_discovery(&unknown, discovery(1))
            .map(drop),
    );
    assert_eq!(
        store.source(&unknown).unwrap_err().to_string(),
        format!("no source has the ID {unknown}")
    );

    // No refusal left a row, an event or a minted ID.
    assert_eq!(source_rows(&dir), rows);
    assert_eq!(store.events(&workspace.id).unwrap(), events);
    assert_eq!(ledger(&dir), ledger_before);
    assert_eq!(
        store.sources(&workspace.id).unwrap(),
        std::slice::from_ref(&kept)
    );

    // A removed source is unknown from then on.
    store.remove_source(&kept.id).unwrap();
    assert!(matches!(
        store.remove_source(&kept.id),
        Err(StoreError::UnknownSource { .. })
    ));
    assert!(matches!(
        store.record_source_discovery(&kept.id, discovery(1)),
        Err(StoreError::UnknownSource { .. })
    ));
}

#[test]
fn a_discovery_records_one_event_and_leaves_the_source_as_it_is() {
    let dir = scratch("sources-discovery");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let source = store
        .register_source(&workspace.id, &new_source("files", SourceKind::Json))
        .unwrap()
        .record;

    for (revision, seq) in [(1, 3), (2, 4)] {
        let discovered = store
            .record_source_discovery(&source.id, discovery(revision))
            .unwrap();
        assert_eq!(discovered.record, source);
        let event = discovered.event.unwrap();
        assert_eq!(event.kind, EventKind::SourceDiscovered);
        assert_eq!(event.subject_id, source.id.as_str());
        assert_eq!(event.seq, seq);
        assert_eq!(
            event.payload,
            json!({"revision": revision, "tables": 3, "relationships": 2})
        );
    }
    assert_eq!(store.source(&source.id).unwrap(), source);
    assert_eq!(store.workspace(&workspace.id).unwrap().last_seq, 4);
}

#[test]
fn every_source_transition_writes_exactly_one_event_with_the_next_sequence_number() {
    let dir = scratch("sources-one-event-each");
    let store = Store::open(&dir).unwrap();
    let id = store.create_workspace("w").unwrap().record.id;
    let mut expected = vec![(EventKind::WorkspaceCreated, id.to_string())];

    let first = store
        .register_source(&id, &new_source("first", SourceKind::Sqlite))
        .unwrap()
        .record;
    expected.push((EventKind::SourceRegistered, first.id.to_string()));
    let session = store.create_session(&id).unwrap().record;
    expected.push((EventKind::SessionCreated, session.id.to_string()));
    let second = store
        .register_source(&id, &new_source("second", SourceKind::DuckDb))
        .unwrap()
        .record;
    expected.push((EventKind::SourceRegistered, second.id.to_string()));
    store
        .record_source_discovery(&first.id, discovery(1))
        .unwrap();
    expected.push((EventKind::SourceDiscovered, first.id.to_string()));
    store.remove_source(&first.id).unwrap();
    expected.push((EventKind::SourceRemoved, first.id.to_string()));

    let events = store.events(&id).unwrap();
    let recorded: Vec<(EventKind, String)> = events
        .iter()
        .map(|event| (event.kind, event.subject_id.clone()))
        .collect();
    assert_eq!(recorded, expected);
    assert_eq!(seqs(&events), one_to(expected.len()));
    // Event payloads hold names, kinds, revisions and counts, never the
    // location or the credential reference.
    for event in &events {
        let payload = event.payload.to_string();
        assert!(!payload.contains("/data/"), "{payload}");
    }
}

#[test]
fn a_keyed_source_write_sent_twice_commits_once_and_returns_the_same_response() {
    let dir = scratch("sources-keyed");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let source = new_source("orders", SourceKind::Csv);

    assert_eq!(
        store.keyed_response("key-register", "register").unwrap(),
        None
    );
    let register = |store: &Store| {
        store
            .register_source_keyed(
                &workspace.id,
                &source,
                "key-register",
                "register",
                render_source,
            )
            .unwrap()
    };
    let (registered, register_response) = applied(register(&store));
    assert_eq!(registered.event.unwrap().seq, 2);
    // The retry returns the first response, not the taken-name error.
    assert_eq!(replayed(register(&store)), register_response);
    assert_eq!(
        store.keyed_response("key-register", "register").unwrap(),
        Some(register_response.clone())
    );
    let id = registered.record.id;

    let discover = |store: &Store| {
        store
            .record_source_discovery_keyed(
                &id,
                discovery(1),
                "key-discover",
                "discover",
                render_source,
            )
            .unwrap()
    };
    let (discovered, discover_response) = applied(discover(&store));
    assert_eq!(discovered.event.unwrap().seq, 3);
    assert_eq!(replayed(discover(&store)), discover_response);

    let remove = |store: &Store| {
        store
            .remove_source_keyed(&id, "key-remove", "remove", render_source)
            .unwrap()
    };
    let (removed, remove_response) = applied(remove(&store));
    assert_eq!(removed.event.unwrap().seq, 4);
    // The retry returns the first response, not the unknown-source error.
    assert_eq!(replayed(remove(&store)), remove_response);
    // So does a discovery retry after the removal.
    assert_eq!(replayed(discover(&store)), discover_response);

    // One row change, one event and one sequence number per key.
    assert_eq!(seqs(&store.events(&workspace.id).unwrap()), one_to(4));
    assert!(store.sources(&workspace.id).unwrap().is_empty());
    let workspace_text = workspace.id.to_string();
    assert_eq!(
        stored_keys(&dir),
        [
            ("key-register".to_owned(), workspace_text.clone(), 2),
            ("key-discover".to_owned(), workspace_text.clone(), 3),
            ("key-remove".to_owned(), workspace_text, 4),
        ]
    );

    // A key used with another request is refused, by the lookup and by the
    // write, and changes nothing.
    assert!(matches!(
        store.keyed_response("key-register", "register other"),
        Err(StoreError::IdempotencyKeyReused { key }) if key == "key-register"
    ));
    assert!(matches!(
        store.register_source_keyed(
            &workspace.id,
            &new_source("other", SourceKind::Csv),
            "key-register",
            "register other",
            render_source,
        ),
        Err(StoreError::IdempotencyKeyReused { .. })
    ));
    assert_eq!(seqs(&store.events(&workspace.id).unwrap()), one_to(4));
    assert!(store.sources(&workspace.id).unwrap().is_empty());

    // The keys outlive the store.
    drop(store);
    let store = Store::open(&dir).unwrap();
    assert_eq!(replayed(register(&store)), register_response);
    assert_eq!(
        store.keyed_response("key-remove", "remove").unwrap(),
        Some(remove_response)
    );
}

#[test]
fn a_failed_source_write_leaves_no_row_no_event_and_no_key() {
    let dir = scratch("sources-atomic");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let kept = store
        .register_source(&workspace.id, &new_source("kept", SourceKind::Parquet))
        .unwrap()
        .record;
    let events = store.events(&workspace.id).unwrap();
    let rows = source_rows(&dir);
    let ledger_before = ledger(&dir);

    // The check sees, inside the transaction, the event the write just
    // inserted, and then fails the write.
    let counts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = std::sync::Arc::clone(&counts);
    store
        .set_before_commit(Some(Box::new(move |transaction: &Connection| {
            let count = |table: &str| {
                transaction
                    .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                        row.get::<_, i64>(0)
                    })
                    .map_err(|error| error.to_string())
            };
            seen.lock()
                .unwrap()
                .push((count("events")?, count("sources")?));
            Err("injected failure".to_owned())
        })))
        .unwrap();

    let failures = [
        store
            .register_source(&workspace.id, &new_source("never", SourceKind::Csv))
            .unwrap_err(),
        store
            .register_source_keyed(
                &workspace.id,
                &new_source("never", SourceKind::Csv),
                "key-register",
                "register",
                render_source,
            )
            .unwrap_err(),
        store.remove_source(&kept.id).unwrap_err(),
        store
            .remove_source_keyed(&kept.id, "key-remove", "remove", render_source)
            .unwrap_err(),
        store
            .record_source_discovery(&kept.id, discovery(1))
            .unwrap_err(),
        store
            .record_source_discovery_keyed(
                &kept.id,
                discovery(1),
                "key-discover",
                "discover",
                render_source,
            )
            .unwrap_err(),
    ];
    for error in &failures {
        match error {
            StoreError::RolledBack { reason, .. } => assert_eq!(reason, "injected failure"),
            other => panic!("expected RolledBack, got {other:?}"),
        }
    }
    // Each failed write had inserted its event and changed its row.
    assert_eq!(
        *counts.lock().unwrap(),
        [(3, 2), (3, 2), (3, 0), (3, 0), (3, 1), (3, 1)]
    );

    assert_eq!(source_rows(&dir), rows);
    assert_eq!(store.events(&workspace.id).unwrap(), events);
    assert_eq!(store.workspace(&workspace.id).unwrap().last_seq, 2);
    assert_eq!(ledger(&dir), ledger_before);
    assert!(stored_keys(&dir).is_empty());
    assert_eq!(
        store.keyed_response("key-register", "register").unwrap(),
        None
    );

    // Without the check, the next transition takes the next number.
    store.set_before_commit(None).unwrap();
    let removed = store.remove_source(&kept.id).unwrap();
    assert_eq!(removed.event.unwrap().seq, 3);
}

#[test]
fn a_snapshot_lists_the_sources_of_its_workspace_as_of_its_sequence_number() {
    let dir = scratch("sources-snapshot");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let other = store.create_workspace("other").unwrap().record;
    let first = store
        .register_source(&workspace.id, &new_source("first", SourceKind::Sqlite))
        .unwrap()
        .record;
    let second = store
        .register_source(&workspace.id, &new_source("second", SourceKind::Csv))
        .unwrap()
        .record;
    store
        .register_source(&other.id, &new_source("first", SourceKind::Csv))
        .unwrap();
    store.remove_source(&first.id).unwrap();

    let snapshot = store.snapshot(&workspace.id).unwrap();
    assert_eq!(snapshot.seq(), 4);
    assert_eq!(snapshot.sources, std::slice::from_ref(&second));

    // A source registered after the snapshot arrives as a later event.
    let third = store
        .register_source(&workspace.id, &new_source("third", SourceKind::Json))
        .unwrap();
    assert_eq!(page(&store, &workspace.id, snapshot.seq(), 100).0, [5]);
    assert_eq!(third.event.unwrap().seq, 5);
    assert_eq!(
        store.snapshot(&workspace.id).unwrap().sources,
        [second, third.record]
    );
}

/// An SQL block configuration reading the registered source `source`.
fn sql_on(source: &SourceId, statement: &str) -> SqlBlock {
    SqlBlock {
        statement: statement.to_owned(),
        source_id: Some(source.clone()),
        route: Some(Engine::Sqlite),
        limits: BlockLimits {
            max_rows: Some(50),
            max_batch_rows: None,
            statement_timeout_ms: Some(2000),
        },
    }
}

/// The response the tests store for a keyed block write.
fn render_block(committed: &Committed<Block>) -> Result<String, String> {
    Ok(json!({
        "id": committed.record.id.as_str(),
        "seq": committed.event.as_ref().map(|event| event.seq),
    })
    .to_string())
}

/// The response the tests store for a keyed query write.
fn render_query(committed: &Committed<Query>) -> Result<String, String> {
    Ok(json!({
        "id": committed.record.id.as_str(),
        "state": committed.record.state.as_str(),
        "seq": committed.event.as_ref().map(|event| event.seq),
    })
    .to_string())
}

/// The response the tests store for a keyed artifact deletion.
fn render_artifact(committed: &Committed<Artifact>) -> Result<String, String> {
    Ok(json!({
        "id": committed.record.id.as_str(),
        "relative_path": committed.record.relative_path,
        "seq": committed.event.as_ref().map(|event| event.seq),
    })
    .to_string())
}

/// A workspace with an open session, a registered SQLite source and a keyed
/// SQL block on that source.
struct QuerySetup {
    store: Store,
    workspace: Workspace,
    session: Session,
    source: Source,
    block: Block,
}

fn query_setup(dir: &Path) -> QuerySetup {
    let store = Store::open(dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let session = store.create_session(&workspace.id).unwrap().record;
    let source = store
        .register_source(&workspace.id, &new_source("warehouse", SourceKind::Sqlite))
        .unwrap()
        .record;
    let (created, _) = applied(
        store
            .create_block_keyed(
                &session.id,
                sql_on(&source.id, "SELECT id, name FROM users"),
                "key-block",
                "block",
                render_block,
            )
            .unwrap(),
    );
    let workspace = store.workspace(&workspace.id).unwrap();
    QuerySetup {
        store,
        workspace,
        session,
        source,
        block: created.record,
    }
}

/// Queues a query of `block` under a fresh key.
fn start(store: &Store, block: &BlockId) -> Query {
    let key = format!("start-{}", QueryId::mint().unwrap());
    applied(
        store
            .start_query_keyed(block, Some(Engine::Sqlite), &key, "start", render_query)
            .unwrap(),
    )
    .0
    .record
}

/// The artifact the tests record for the query `query`, with a file of
/// `bytes` bytes holding three batches of rows.
fn new_artifact(query: &QueryId, bytes: u64) -> NewArtifact {
    NewArtifact {
        content_type: "application/vnd.apache.arrow.file".to_owned(),
        relative_path: format!("artifacts/{query}.arrow"),
        schema: json!({"fields": [
            {"name": "id", "data_type": "Int64", "nullable": false},
            {"name": "name", "data_type": "Utf8", "nullable": true},
        ]}),
        columns: vec![
            TableColumn {
                name: "id".to_owned(),
                data_type: "Int64".to_owned(),
            },
            TableColumn {
                name: "name".to_owned(),
                data_type: "Utf8".to_owned(),
            },
        ],
        byte_size: bytes,
        batch_rows: vec![8192, 8192, 100],
        truncated: false,
        retention: "until_deleted".to_owned(),
        provenance: json!({"source_id": "src", "source_kind": "sqlite"}),
        execution: json!({"engine": "sqlite", "elapsed_ms": 12}),
    }
}

/// A query of `block` brought to `state` through the store's writes.
fn query_in(store: &Store, block: &BlockId, state: ExecutionState) -> Query {
    let query = start(store, block);
    let error = || QueryError {
        code: "query_failed".to_owned(),
        message: "no such table".to_owned(),
    };
    match state {
        ExecutionState::Queued => query,
        ExecutionState::Running => {
            store
                .transition_query(&query.id, ExecutionState::Running, None)
                .unwrap()
                .record
        }
        ExecutionState::Completed => {
            store
                .transition_query(&query.id, ExecutionState::Running, None)
                .unwrap();
            store
                .complete_query(&query.id, new_artifact(&query.id, 100), None)
                .unwrap()
                .record
                .query
        }
        ExecutionState::Failed => {
            store
                .transition_query(&query.id, ExecutionState::Failed, Some(error()))
                .unwrap()
                .record
        }
        ExecutionState::Cancelled | ExecutionState::Interrupted => {
            store
                .transition_query(&query.id, state, None)
                .unwrap()
                .record
        }
    }
}

/// Every row of every table of the store of `dir`, as text, table by table
/// in name order and row by row in rowid order.
fn dump(dir: &Path) -> Vec<String> {
    let connection = raw(dir);
    let tables: Vec<String> = connection
        .prepare(
            "SELECT name FROM sqlite_schema \
             WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let mut rows = Vec::new();
    for table in tables {
        let mut statement = connection
            .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
            .unwrap();
        let columns = statement.column_count();
        let mut read = statement.query([]).unwrap();
        while let Some(row) = read.next().unwrap() {
            let values: Vec<String> = (0..columns)
                .map(|index| format!("{:?}", row.get::<_, rusqlite::types::Value>(index).unwrap()))
                .collect();
            rows.push(format!("{table}: {}", values.join(" | ")));
        }
    }
    rows
}

#[test]
fn a_keyed_sql_block_needs_an_open_session_and_a_source_of_its_workspace() {
    let dir = scratch("sql-block-keyed");
    let setup = query_setup(&dir);
    let store = &setup.store;
    assert_eq!(setup.block.workspace_id, setup.workspace.id);
    assert_eq!(setup.block.session_id, setup.session.id);
    assert_eq!(setup.block.lifecycle, BlockLifecycle::Draft);
    assert_eq!(setup.block.version, 1);
    assert_eq!(
        setup.block.config,
        BlockConfig::Sql(sql_on(&setup.source.id, "SELECT id, name FROM users"))
    );
    let event = store.events(&setup.workspace.id).unwrap().pop().unwrap();
    assert_eq!(event.kind, EventKind::BlockCreated);
    assert_eq!(event.subject_id, setup.block.id.as_str());

    let other = store.create_workspace("other").unwrap().record;
    let foreign = store
        .register_source(&other.id, &new_source("foreign", SourceKind::Csv))
        .unwrap()
        .record;
    let closed = store.create_session(&setup.workspace.id).unwrap().record;
    store.close_session(&closed.id).unwrap();
    let before = dump(&dir);
    let refuse = |session: &SessionId, sql: SqlBlock| {
        store
            .create_block_keyed(session, sql, "key-refused", "refused", render_block)
            .unwrap_err()
    };
    let unknown_source = SourceId::mint().unwrap();
    for (error, expected) in [
        (
            refuse(&setup.session.id, sql_on(&foreign.id, "SELECT 1")),
            "foreign source",
        ),
        (
            refuse(&setup.session.id, sql_on(&unknown_source, "SELECT 1")),
            "unknown source",
        ),
        (
            refuse(
                &setup.session.id,
                SqlBlock {
                    source_id: None,
                    ..sql_on(&setup.source.id, "SELECT 1")
                },
            ),
            "no source",
        ),
        (
            refuse(&closed.id, sql_on(&setup.source.id, "SELECT 1")),
            "closed session",
        ),
        (
            refuse(
                &SessionId::mint().unwrap(),
                sql_on(&setup.source.id, "SELECT 1"),
            ),
            "unknown session",
        ),
    ] {
        let matched = match expected {
            "foreign source" => {
                matches!(&error, StoreError::UnknownSource { id } if *id == foreign.id)
            }
            "unknown source" => {
                matches!(&error, StoreError::UnknownSource { id } if *id == unknown_source)
            }
            "no source" => matches!(error, StoreError::SqlBlockWithoutSource),
            "closed session" => {
                matches!(&error, StoreError::SessionClosed { id } if *id == closed.id)
            }
            _ => matches!(error, StoreError::UnknownSession { .. }),
        };
        assert!(matched, "{expected}: {error:?}");
    }
    // Nothing was written, not even a key.
    assert_eq!(dump(&dir), before);
}

#[test]
fn a_query_needs_an_sql_block_whose_source_is_still_registered() {
    let dir = scratch("query-refused");
    let setup = query_setup(&dir);
    let store = &setup.store;
    let table = store
        .create_block(&setup.workspace.id, &setup.session.id, table_config(3))
        .unwrap()
        .record;
    let unknown = BlockId::mint().unwrap();
    let before = dump(&dir);
    let refuse = |block: &BlockId| {
        store
            .start_query_keyed(block, None, "key-refused", "refused", render_query)
            .unwrap_err()
    };
    match refuse(&table.id) {
        StoreError::BlockNotSql { id, block_type } => {
            assert_eq!((id, block_type), (table.id.clone(), BlockType::Table));
        }
        other => panic!("expected BlockNotSql, got {other:?}"),
    }
    assert!(matches!(
        refuse(&unknown),
        StoreError::UnknownBlock { id } if id == unknown
    ));
    assert_eq!(dump(&dir), before);

    store.remove_source(&setup.source.id).unwrap();
    let before = dump(&dir);
    assert!(matches!(
        refuse(&setup.block.id),
        StoreError::UnknownSource { id } if id == setup.source.id
    ));
    assert_eq!(dump(&dir), before);

    let query = QueryId::mint().unwrap();
    assert!(matches!(
        store.query(&query),
        Err(StoreError::UnknownQuery { id }) if id == query
    ));
    assert!(matches!(
        store.transition_query(&query, ExecutionState::Running, None),
        Err(StoreError::UnknownQuery { .. })
    ));
    let artifact = ArtifactId::mint().unwrap();
    assert!(matches!(
        store.artifact(&artifact),
        Err(StoreError::UnknownArtifact { id }) if id == artifact
    ));
    assert!(matches!(
        store.workspace_artifact_bytes(&WorkspaceId::mint().unwrap()),
        Err(StoreError::UnknownWorkspace { .. })
    ));
}

#[test]
fn a_queued_query_copies_its_block_and_moves_the_block_with_one_event() {
    let dir = scratch("query-queued");
    let setup = query_setup(&dir);
    let store = &setup.store;
    let last_seq = setup.workspace.last_seq;
    let (committed, response) = applied(
        store
            .start_query_keyed(
                &setup.block.id,
                Some(Engine::Sqlite),
                "key-start",
                "start",
                render_query,
            )
            .unwrap(),
    );
    let query = committed.record.clone();
    assert!(query.id.as_str().starts_with("qry_"));
    assert_eq!(query.workspace_id, setup.workspace.id);
    assert_eq!(query.session_id, setup.session.id);
    assert_eq!(query.block_id, setup.block.id);
    assert_eq!(query.source_id.as_ref(), Some(&setup.source.id));
    assert_eq!(query.statement, "SELECT id, name FROM users");
    assert_eq!(query.route, Some(Engine::Sqlite));
    assert_eq!(query.max_rows, Some(50));
    assert_eq!(query.statement_timeout_ms, Some(2000));
    assert_eq!(query.state, ExecutionState::Queued);
    assert_eq!(query.error, None);
    assert_eq!((query.started_at, query.finished_at), (None, None));
    assert_eq!(store.query(&query.id).unwrap(), query);

    let event = committed.event.clone().unwrap();
    assert_eq!(committed.events, std::slice::from_ref(&event));
    assert_eq!(event.seq, last_seq + 1);
    assert_eq!(event.kind, EventKind::QueryQueued);
    assert_eq!(event.subject_id, query.id.as_str());
    assert_eq!(
        event.payload,
        json!({
            "block_id": setup.block.id.as_str(),
            "session_id": setup.session.id.as_str(),
            "state": "queued",
            "block_lifecycle": "queued",
            "block_version": 2,
        })
    );
    let block = store.block(&setup.block.id).unwrap();
    assert_eq!(
        (block.lifecycle, block.version),
        (BlockLifecycle::Queued, 2)
    );
    assert_eq!(
        stored_keys(&dir).last().unwrap(),
        &(
            "key-start".to_owned(),
            setup.workspace.id.to_string(),
            event.seq
        )
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&response).unwrap()["state"],
        "queued"
    );
}

#[test]
fn every_allowed_query_transition_is_accepted_with_one_event() {
    use ExecutionState::{Cancelled, Completed, Failed, Interrupted, Queued, Running};
    let dir = scratch("query-transitions");
    let setup = query_setup(&dir);
    let store = &setup.store;
    let allowed = [
        (Queued, Running),
        (Queued, Failed),
        (Queued, Cancelled),
        (Queued, Interrupted),
        (Running, Completed),
        (Running, Failed),
        (Running, Cancelled),
        (Running, Interrupted),
    ];
    for (from, to) in allowed {
        let query = query_in(store, &setup.block.id, from);
        assert_eq!(query.state, from);
        let events_before = store.events(&setup.workspace.id).unwrap();
        let last_seq = events_before.last().unwrap().seq;
        let block_before = store.block(&setup.block.id).unwrap();
        let error = (to == Failed).then(|| QueryError {
            code: "statement_timeout".to_owned(),
            message: "the statement ran past 2000 ms".to_owned(),
        });

        let (record, events) = if to == Completed {
            let committed = store
                .complete_query(&query.id, new_artifact(&query.id, 64), None)
                .unwrap();
            assert_eq!(committed.events.len(), 3, "{from} -> {to}");
            (committed.record.query, committed.events)
        } else {
            let committed = store
                .transition_query(&query.id, to, error.clone())
                .unwrap();
            assert_eq!(committed.event.as_ref(), committed.events.last());
            (committed.record, committed.events)
        };
        assert_eq!(record.state, to, "{from} -> {to}");
        assert_eq!(record.error, error);
        assert_eq!(store.query(&query.id).unwrap(), record);
        assert_eq!(
            record.started_at.is_some(),
            from == Running || to == Running
        );
        assert_eq!(record.finished_at.is_some(), to.is_terminal());

        let event = &events[0];
        assert_eq!(event.seq, last_seq + 1, "{from} -> {to}");
        assert_eq!(event.kind, EventKind::of_query_state(to));
        assert_eq!(event.subject_id, query.id.as_str());
        assert_eq!(event.payload["from"], from.as_str());
        assert_eq!(event.payload["state"], to.as_str());
        assert_eq!(event.payload["block_id"], setup.block.id.as_str());
        assert_eq!(
            event
                .payload
                .get("error_code")
                .and_then(|code| code.as_str()),
            error.as_ref().map(|error| error.code.as_str())
        );
        // The SQL block follows its query, its most recent one, with its new
        // lifecycle and version in the event; it records no event of its
        // own.
        let block = store.block(&setup.block.id).unwrap();
        assert_eq!(block.lifecycle, to.block_lifecycle());
        assert_eq!(block.version, block_before.version + 1);
        assert_eq!(event.payload["block_lifecycle"], block.lifecycle.as_str());
        assert_eq!(event.payload["block_version"], block.version);
        assert_eq!(
            store.events(&setup.workspace.id).unwrap(),
            [events_before, events].concat()
        );
    }
}

#[test]
fn illegal_query_transitions_are_rejected_and_change_nothing() {
    let dir = scratch("query-illegal");
    let setup = query_setup(&dir);
    let store = &setup.store;
    let queries: Vec<Query> = ExecutionState::ALL
        .into_iter()
        .map(|state| query_in(store, &setup.block.id, state))
        .collect();
    let before = dump(&dir);
    let events = store.events(&setup.workspace.id).unwrap();
    let ledger_before = ledger(&dir);

    let check = |error: StoreError, query: &Query, to: ExecutionState| match error {
        StoreError::IllegalTransition {
            ref id,
            from,
            to: refused,
        } => {
            assert_eq!((id, from, refused), (&query.id, query.state, to));
            assert!(
                error
                    .to_string()
                    .contains(&format!("cannot move from {} to {to}", query.state)),
                "{error}"
            );
        }
        other => panic!(
            "{} -> {to}: expected IllegalTransition, got {other:?}",
            query.state
        ),
    };
    let mut refused = 0;
    for query in &queries {
        for to in ExecutionState::ALL {
            // A completion needs its artifact: the plain transition never
            // completes a query, and the completion only completes a running
            // one.
            if to == ExecutionState::Completed {
                check(
                    store.transition_query(&query.id, to, None).unwrap_err(),
                    query,
                    to,
                );
                refused += 1;
                if query.state != ExecutionState::Running {
                    let artifact = new_artifact(&query.id, 1);
                    check(
                        store.complete_query(&query.id, artifact, None).unwrap_err(),
                        query,
                        to,
                    );
                    refused += 1;
                }
            } else if !query.state.can_move_to(to) {
                let error = QueryError {
                    code: "query_failed".to_owned(),
                    message: "late".to_owned(),
                };
                check(
                    store
                        .transition_query(&query.id, to, Some(error))
                        .unwrap_err(),
                    query,
                    to,
                );
                refused += 1;
            }
        }
    }
    // Six moves to `completed` and five completions, then every illegal
    // pair besides: one from queued (staying), two from running (staying
    // and going back to queued), and five from each of the four terminal
    // states.
    assert_eq!(refused, 6 + 5 + 1 + 2 + 4 * 5);

    // The named examples: completed to running, cancelled to completed.
    let completed = &queries[2];
    let cancelled = &queries[4];
    assert_eq!(completed.state, ExecutionState::Completed);
    assert_eq!(cancelled.state, ExecutionState::Cancelled);
    check(
        store
            .transition_query(&completed.id, ExecutionState::Running, None)
            .unwrap_err(),
        completed,
        ExecutionState::Running,
    );
    check(
        store
            .complete_query(&cancelled.id, new_artifact(&cancelled.id, 1), None)
            .unwrap_err(),
        cancelled,
        ExecutionState::Completed,
    );

    // The stored state and the event log are unchanged, as is the ledger.
    assert!(
        dump(&dir) == before,
        "a refused transition changed the store"
    );
    assert_eq!(store.events(&setup.workspace.id).unwrap(), events);
    assert_eq!(ledger(&dir), ledger_before);
    for query in &queries {
        assert_eq!(&store.query(&query.id).unwrap(), query);
    }
}

#[test]
fn a_completion_records_its_three_events_atomically_with_consecutive_numbers() {
    let dir = scratch("query-completion");
    let setup = query_setup(&dir);
    let store = &setup.store;
    let query = query_in(store, &setup.block.id, ExecutionState::Running);
    let before = dump(&dir);
    let ledger_before = ledger(&dir);
    let last_seq = store.workspace(&setup.workspace.id).unwrap().last_seq;

    // The check sees, inside the transaction, the three events the
    // completion inserted, and then fails it.
    let counts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = std::sync::Arc::clone(&counts);
    store
        .set_before_commit(Some(Box::new(move |transaction: &Connection| {
            let count = |sql: &str| {
                transaction
                    .query_row(sql, [], |row| row.get::<_, i64>(0))
                    .map_err(|error| error.to_string())
            };
            seen.lock().unwrap().push((
                count("SELECT count(*) FROM events")?,
                count("SELECT count(*) FROM artifacts")?,
            ));
            Err("injected failure".to_owned())
        })))
        .unwrap();
    match store
        .complete_query(&query.id, new_artifact(&query.id, 4096), None)
        .unwrap_err()
    {
        StoreError::RolledBack { reason, .. } => assert_eq!(reason, "injected failure"),
        other => panic!("expected RolledBack, got {other:?}"),
    }
    let committed_events = i64::try_from(last_seq).unwrap();
    assert_eq!(*counts.lock().unwrap(), [(committed_events + 3, 1)]);
    assert!(dump(&dir) == before, "a failed completion left a change");
    assert_eq!(ledger(&dir), ledger_before);
    assert_eq!(store.query(&query.id).unwrap(), query);
    assert!(store.artifacts().unwrap().is_empty());

    store.set_before_commit(None).unwrap();
    let artifact_in = new_artifact(&query.id, 4096);
    let committed = store
        .complete_query(&query.id, artifact_in.clone(), Some(4096))
        .unwrap();
    let completion = &committed.record;
    assert_eq!(
        seqs(&committed.events),
        [last_seq + 1, last_seq + 2, last_seq + 3]
    );
    assert_eq!(
        committed
            .events
            .iter()
            .map(|event| event.kind)
            .collect::<Vec<_>>(),
        [
            EventKind::QueryCompleted,
            EventKind::ArtifactCreated,
            EventKind::BlockCreated
        ]
    );
    assert_eq!(committed.event.as_ref(), committed.events.last());
    assert_eq!(
        committed
            .events
            .iter()
            .map(|event| event.subject_id.as_str())
            .collect::<Vec<_>>(),
        [
            completion.query.id.as_str(),
            completion.artifact.id.as_str(),
            completion.table_block.id.as_str()
        ]
    );
    assert_eq!(
        committed.events[0].payload,
        json!({
            "block_id": setup.block.id.as_str(),
            "from": "running",
            "state": "completed",
            "block_lifecycle": "completed",
            "block_version": 4,
            "artifact_id": completion.artifact.id.as_str(),
            "table_block_id": completion.table_block.id.as_str(),
            "row_count": 16484,
        })
    );
    assert_eq!(
        committed.events[1].payload,
        json!({
            "query_id": query.id.as_str(),
            "block_id": completion.table_block.id.as_str(),
            "row_count": 16484,
            "byte_size": 4096,
            "truncated": false,
        })
    );
    assert_eq!(
        committed.events[2].payload,
        json!({
            "session_id": setup.session.id.as_str(),
            "block_type": "table",
            "lifecycle": "completed",
            "version": 1,
        })
    );
    // No payload holds the statement or a row.
    for event in &committed.events {
        assert!(!event.payload.to_string().contains("users"), "{event:?}");
    }
    assert_eq!(
        store.events(&setup.workspace.id).unwrap()[usize::try_from(last_seq).unwrap()..],
        committed.events
    );

    assert_eq!(completion.query.state, ExecutionState::Completed);
    assert!(completion.query.finished_at.is_some());
    assert_eq!(store.query(&query.id).unwrap(), completion.query);

    let artifact = &completion.artifact;
    assert!(artifact.id.as_str().starts_with("art_"));
    assert_eq!(artifact.workspace_id, setup.workspace.id);
    assert_eq!(artifact.query_id, query.id);
    assert_eq!(artifact.block_id, completion.table_block.id);
    assert_eq!(artifact.content_type, artifact_in.content_type);
    assert_eq!(artifact.relative_path, artifact_in.relative_path);
    assert_eq!(artifact.schema, artifact_in.schema);
    assert_eq!(artifact.row_count, 16484);
    assert_eq!(artifact.byte_size, 4096);
    assert_eq!(artifact.batch_rows, [8192, 8192, 100]);
    assert!(!artifact.truncated);
    assert_eq!(artifact.retention, "until_deleted");
    assert_eq!(artifact.provenance, artifact_in.provenance);
    assert_eq!(artifact.execution, artifact_in.execution);
    assert_eq!(&store.artifact(&artifact.id).unwrap(), artifact);
    assert_eq!(store.artifacts().unwrap(), std::slice::from_ref(artifact));
    assert_eq!(
        store.workspace_artifact_bytes(&setup.workspace.id).unwrap(),
        4096
    );

    let table = &completion.table_block;
    assert_eq!(table.session_id, setup.session.id);
    assert_eq!(
        (table.lifecycle, table.version),
        (BlockLifecycle::Completed, 1)
    );
    assert_eq!(
        table.config,
        BlockConfig::Table(TableBlock {
            artifact_id: artifact.id.clone(),
            schema: artifact_in.columns.clone(),
            row_count: Some(16484),
            artifact_available: true,
        })
    );
    assert_eq!(&store.block(&table.id).unwrap(), table);
    let sql = store.block(&setup.block.id).unwrap();
    assert_eq!((sql.lifecycle, sql.version), (BlockLifecycle::Completed, 4));

    // The snapshot holds the query and the artifact as of its sequence
    // number, and the events replay to it.
    let snapshot = store.snapshot(&setup.workspace.id).unwrap();
    assert_eq!(snapshot.seq(), last_seq + 3);
    assert_eq!(snapshot.queries, std::slice::from_ref(&completion.query));
    assert_eq!(snapshot.artifacts, std::slice::from_ref(artifact));
    assert_eq!(
        project_snapshot(&snapshot),
        project_events(&store.events(&setup.workspace.id).unwrap())
    );
}

#[test]
fn the_artifact_quota_refuses_a_completion_and_a_deletion_frees_it() {
    let dir = scratch("artifact-quota");
    let setup = query_setup(&dir);
    let store = &setup.store;
    let first = query_in(store, &setup.block.id, ExecutionState::Running);
    let kept = store
        .complete_query(&first.id, new_artifact(&first.id, 600), Some(1000))
        .unwrap()
        .record;
    // Another workspace's artifacts do not count against this one.
    let other_dir_setup = {
        let other = store.create_workspace("other").unwrap().record;
        let session = store.create_session(&other.id).unwrap().record;
        let source = store
            .register_source(&other.id, &new_source("other", SourceKind::Sqlite))
            .unwrap()
            .record;
        let block = applied(
            store
                .create_block_keyed(
                    &session.id,
                    sql_on(&source.id, "SELECT 1"),
                    "key-other-block",
                    "other block",
                    render_block,
                )
                .unwrap(),
        )
        .0
        .record;
        let query = query_in(store, &block.id, ExecutionState::Running);
        store
            .complete_query(&query.id, new_artifact(&query.id, 900), Some(1000))
            .unwrap();
        other
    };
    assert_eq!(
        store.workspace_artifact_bytes(&other_dir_setup.id).unwrap(),
        900
    );

    let second = query_in(store, &setup.block.id, ExecutionState::Running);
    let before = dump(&dir);
    let events = store.events(&setup.workspace.id).unwrap();
    let error = store
        .complete_query(&second.id, new_artifact(&second.id, 500), Some(1000))
        .unwrap_err();
    match &error {
        StoreError::QuotaExceeded {
            workspace,
            quota,
            used,
            needed,
        } => assert_eq!(
            (workspace, *quota, *used, *needed),
            (&setup.workspace.id, 1000, 600, 500)
        ),
        other => panic!("expected QuotaExceeded, got {other:?}"),
    }
    assert!(error.to_string().contains("quota"), "{error}");
    assert!(error.to_string().contains("1000 bytes"), "{error}");
    assert!(dump(&dir) == before, "a refused completion left a change");
    assert_eq!(store.events(&setup.workspace.id).unwrap(), events);
    assert_eq!(
        store.query(&second.id).unwrap().state,
        ExecutionState::Running
    );
    assert_eq!(
        store.snapshot(&setup.workspace.id).unwrap().artifacts,
        std::slice::from_ref(&kept.artifact)
    );

    // Deleting the first artifact frees its bytes and its Table block says
    // so, at a new version, with one event.
    let last_seq = events.last().unwrap().seq;
    let (deleted, response) = applied(
        store
            .delete_artifact_keyed(&kept.artifact.id, "key-delete", "delete", render_artifact)
            .unwrap(),
    );
    assert_eq!(deleted.record, kept.artifact);
    assert_eq!(
        deleted.record.relative_path,
        format!("artifacts/{}.arrow", first.id)
    );
    let event = deleted.event.clone().unwrap();
    assert_eq!(deleted.events, std::slice::from_ref(&event));
    assert_eq!(event.seq, last_seq + 1);
    assert_eq!(event.kind, EventKind::ArtifactDeleted);
    assert_eq!(event.subject_id, kept.artifact.id.as_str());
    assert_eq!(
        event.payload,
        json!({
            "query_id": first.id.as_str(),
            "block_id": kept.table_block.id.as_str(),
            "block_version": 2,
            "byte_size": 600,
        })
    );
    assert!(matches!(
        store.artifact(&kept.artifact.id),
        Err(StoreError::UnknownArtifact { .. })
    ));
    assert_eq!(
        store.workspace_artifact_bytes(&setup.workspace.id).unwrap(),
        0
    );
    let table = store.block(&kept.table_block.id).unwrap();
    assert_eq!(table.version, 2);
    match table.config {
        BlockConfig::Table(config) => {
            assert!(!config.artifact_available);
            assert_eq!(config.artifact_id, kept.artifact.id);
        }
        other => panic!("expected a Table configuration, got {other:?}"),
    }
    // The ID stays in the ledger, and the query stays completed.
    assert!(ledger(&dir).contains(kept.artifact.id.as_str()));
    assert_eq!(
        store.query(&first.id).unwrap().state,
        ExecutionState::Completed
    );

    // A retry returns the same response and changes nothing; a new key
    // finds no artifact.
    let events = store.events(&setup.workspace.id).unwrap();
    assert_eq!(
        replayed(
            store
                .delete_artifact_keyed(&kept.artifact.id, "key-delete", "delete", render_artifact,)
                .unwrap()
        ),
        response
    );
    assert!(matches!(
        store.delete_artifact_keyed(&kept.artifact.id, "key-again", "delete", render_artifact),
        Err(StoreError::UnknownArtifact { .. })
    ));
    assert_eq!(store.events(&setup.workspace.id).unwrap(), events);

    // Within the freed quota the refused result now fits.
    let completed = store
        .complete_query(&second.id, new_artifact(&second.id, 500), Some(1000))
        .unwrap();
    assert_eq!(completed.events.len(), 3);
    assert_eq!(
        store.workspace_artifact_bytes(&setup.workspace.id).unwrap(),
        500
    );
    let snapshot = store.snapshot(&setup.workspace.id).unwrap();
    assert_eq!(
        project_snapshot(&snapshot),
        project_events(&store.events(&setup.workspace.id).unwrap())
    );
}

#[test]
fn interrupting_unfinished_queries_touches_only_queued_and_running_ones() {
    let dir = scratch("query-interrupt");
    let setup = query_setup(&dir);
    let store = &setup.store;
    let queries: Vec<Query> = ExecutionState::ALL
        .into_iter()
        .map(|state| query_in(store, &setup.block.id, state))
        .collect();
    let last_seq = store.workspace(&setup.workspace.id).unwrap().last_seq;
    let block_version = store.block(&setup.block.id).unwrap().version;

    let interrupted = store.interrupt_unfinished().unwrap();
    let moved: Vec<(&QueryId, ExecutionState)> = interrupted
        .iter()
        .map(|committed| (&committed.record.id, committed.record.state))
        .collect();
    assert_eq!(
        moved,
        [
            (&queries[0].id, ExecutionState::Interrupted),
            (&queries[1].id, ExecutionState::Interrupted),
        ]
    );
    for (index, committed) in interrupted.iter().enumerate() {
        let event = committed.event.as_ref().unwrap();
        assert_eq!(committed.events.len(), 1);
        assert_eq!(event.kind, EventKind::QueryInterrupted);
        assert_eq!(event.seq, last_seq + 1 + u64::try_from(index).unwrap());
        assert_eq!(event.payload["from"], queries[index].state.as_str());
        // Both are older than the block's most recent query, which had
        // ended, so the block keeps that query's state and its version.
        assert_eq!(event.payload["block_lifecycle"], "interrupted");
        assert_eq!(event.payload["block_version"], block_version);
        assert!(committed.record.finished_at.is_some());
    }
    for query in &queries[2..] {
        assert_eq!(&store.query(&query.id).unwrap(), query);
    }
    assert_eq!(
        seqs(&store.events(&setup.workspace.id).unwrap()),
        one_to(usize::try_from(last_seq).unwrap() + 2)
    );
    let block = store.block(&setup.block.id).unwrap();
    assert_eq!(
        (block.lifecycle, block.version),
        (BlockLifecycle::Interrupted, block_version)
    );

    // Nothing is left to interrupt.
    assert!(store.interrupt_unfinished().unwrap().is_empty());
    assert_eq!(
        store.workspace(&setup.workspace.id).unwrap().last_seq,
        last_seq + 2
    );
}

#[test]
fn keyed_block_query_and_cancel_writes_replay_their_first_response() {
    let dir = scratch("query-keyed");
    let setup = query_setup(&dir);
    let store = &setup.store;
    let events = store.events(&setup.workspace.id).unwrap();

    // The block of the setup, sent again with its key.
    let block_again = store
        .create_block_keyed(
            &setup.session.id,
            sql_on(&setup.source.id, "SELECT id, name FROM users"),
            "key-block",
            "block",
            render_block,
        )
        .unwrap();
    assert_eq!(
        replayed(block_again),
        render_block(&Committed {
            record: setup.block.clone(),
            event: Some(events.last().unwrap().clone()),
            events: vec![events.last().unwrap().clone()],
        })
        .unwrap()
    );
    assert!(matches!(
        store.create_block_keyed(
            &setup.session.id,
            sql_on(&setup.source.id, "SELECT 2"),
            "key-block",
            "another block",
            render_block,
        ),
        Err(StoreError::IdempotencyKeyReused { .. })
    ));
    assert_eq!(
        store.blocks(&setup.workspace.id).unwrap(),
        std::slice::from_ref(&setup.block)
    );

    let start = |store: &Store| {
        store.start_query_keyed(
            &setup.block.id,
            Some(Engine::Sqlite),
            "key-run",
            "run",
            render_query,
        )
    };
    let (queued, response) = applied(start(store).unwrap());
    assert_eq!(replayed(start(store).unwrap()), response);
    // A reopened store replays it too.
    let reopened = Store::open(&dir).unwrap();
    assert_eq!(
        replayed(
            reopened
                .start_query_keyed(&setup.block.id, None, "key-run", "run", render_query)
                .unwrap()
        ),
        response
    );
    drop(reopened);
    assert_eq!(
        store.snapshot(&setup.workspace.id).unwrap().queries,
        std::slice::from_ref(&queued.record)
    );

    // Cancelling a queued query moves it, once.
    let cancel =
        |key: &str| store.cancel_query_keyed(&queued.record.id, key, "cancel", render_query);
    let (cancelled, cancel_response) = applied(cancel("key-cancel").unwrap());
    assert_eq!(cancelled.record.state, ExecutionState::Cancelled);
    let event = cancelled.event.clone().unwrap();
    assert_eq!(event.kind, EventKind::QueryCancelled);
    assert_eq!(event.payload["from"], "queued");
    assert_eq!(replayed(cancel("key-cancel").unwrap()), cancel_response);

    // Cancelling it again with a new key stores the key with the unchanged
    // record, at the latest sequence number, and records no event.
    let events = store.events(&setup.workspace.id).unwrap();
    let (unchanged, _) = applied(cancel("key-cancel-again").unwrap());
    assert_eq!(unchanged.event, None);
    assert!(unchanged.events.is_empty());
    assert_eq!(unchanged.record, cancelled.record);
    assert_eq!(store.events(&setup.workspace.id).unwrap(), events);
    assert_eq!(
        stored_keys(&dir).last().unwrap(),
        &(
            "key-cancel-again".to_owned(),
            setup.workspace.id.to_string(),
            event.seq
        )
    );
    assert!(matches!(
        cancel("key-run"),
        Err(StoreError::IdempotencyKeyReused { .. })
    ));
    let unknown = QueryId::mint().unwrap();
    assert!(matches!(
        store.cancel_query_keyed(&unknown, "key-unknown", "cancel", render_query),
        Err(StoreError::UnknownQuery { .. })
    ));

    // Cancelling a running query moves it too; the completion that comes
    // after it is refused.
    let running = query_in(store, &setup.block.id, ExecutionState::Running);
    let (cancelled, _) = applied(
        store
            .cancel_query_keyed(&running.id, "key-cancel-running", "cancel", render_query)
            .unwrap(),
    );
    assert_eq!(cancelled.record.state, ExecutionState::Cancelled);
    assert_eq!(cancelled.event.unwrap().payload["from"], "running");
    assert!(matches!(
        store.complete_query(&running.id, new_artifact(&running.id, 1), None),
        Err(StoreError::IllegalTransition {
            from: ExecutionState::Cancelled,
            to: ExecutionState::Completed,
            ..
        })
    ));
    assert!(store.artifacts().unwrap().is_empty());
}

/// Another keyed SQL block on the source of `setup`, in its session.
fn another_block(setup: &QuerySetup, key: &str) -> Block {
    applied(
        setup
            .store
            .create_block_keyed(
                &setup.session.id,
                sql_on(&setup.source.id, "SELECT id FROM users"),
                key,
                key,
                render_block,
            )
            .unwrap(),
    )
    .0
    .record
}

/// Ends the running query `query` in the terminal state `to` and returns
/// the query's event.
fn end_running(store: &Store, query: &Query, to: ExecutionState) -> Event {
    let committed = if to == ExecutionState::Completed {
        let committed = store
            .complete_query(&query.id, new_artifact(&query.id, 10), None)
            .unwrap();
        Committed {
            event: committed.event,
            events: committed.events,
            record: committed.record.query,
        }
    } else {
        let error = (to == ExecutionState::Failed).then(|| QueryError {
            code: "query_failed".to_owned(),
            message: "no such table".to_owned(),
        });
        store.transition_query(&query.id, to, error).unwrap()
    };
    assert_eq!(committed.record.state, to);
    let event = committed.events[0].clone();
    assert_eq!(event.kind, EventKind::of_query_state(to));
    assert_eq!(event.subject_id, query.id.as_str());
    event
}

/// Asserts that the SQL block `block` of the workspace of `setup` stands
/// at `lifecycle` and `version` in the store and in a snapshot, and that
/// the workspace's events replay to the snapshot.
#[track_caller]
fn assert_block_stands(
    setup: &QuerySetup,
    block: &BlockId,
    lifecycle: BlockLifecycle,
    version: u64,
) {
    let stored = setup.store.block(block).unwrap();
    assert_eq!((stored.lifecycle, stored.version), (lifecycle, version));
    let snapshot = setup.store.snapshot(&setup.workspace.id).unwrap();
    let shown = snapshot
        .blocks
        .iter()
        .find(|shown| shown.id == *block)
        .unwrap();
    assert_eq!((shown.lifecycle, shown.version), (lifecycle, version));
    assert_eq!(
        project_snapshot(&snapshot),
        project_events(&setup.store.events(&setup.workspace.id).unwrap())
    );
}

#[test]
fn an_older_query_that_ends_after_a_newer_one_was_queued_never_moves_the_block() {
    use ExecutionState::{Cancelled, Completed, Failed, Interrupted, Queued, Running};
    let dir = scratch("query-older-ends");
    let setup = query_setup(&dir);
    let store = &setup.store;
    let mut case = 0;
    for older_end in [Completed, Failed, Cancelled, Interrupted] {
        for newer_state in [Queued, Running, Completed, Failed, Cancelled, Interrupted] {
            case += 1;
            let block = another_block(&setup, &format!("block-{case}"));
            // The older query runs, and the newer one is queued behind it,
            // runs beside it or already ended.
            let older = query_in(store, &block.id, Running);
            let newer = query_in(store, &block.id, newer_state);
            let lifecycle = newer_state.block_lifecycle();
            let version = store.block(&block.id).unwrap().version;
            assert_block_stands(&setup, &block.id, lifecycle, version);

            let event = end_running(store, &older, older_end);
            let what = format!("older {older_end}, newer {newer_state}");
            assert_eq!(event.payload["from"], "running", "{what}");
            assert_eq!(event.payload["state"], older_end.as_str(), "{what}");
            assert_eq!(
                event.payload["block_lifecycle"],
                lifecycle.as_str(),
                "{what}"
            );
            assert_eq!(event.payload["block_version"], version, "{what}");
            assert_eq!(store.query(&older.id).unwrap().state, older_end, "{what}");
            assert_eq!(store.query(&newer.id).unwrap().state, newer_state, "{what}");
            assert_block_stands(&setup, &block.id, lifecycle, version);

            // The newer query still moves the block when it moves on.
            if newer_state == Queued || newer_state == Running {
                let mut version = version;
                if newer_state == Queued {
                    let running = store.transition_query(&newer.id, Running, None).unwrap();
                    version += 1;
                    let payload = &running.event.unwrap().payload;
                    assert_eq!(payload["block_lifecycle"], "running", "{what}");
                    assert_eq!(payload["block_version"], version, "{what}");
                    assert_block_stands(&setup, &block.id, BlockLifecycle::Running, version);
                }
                let event = end_running(store, &newer, Completed);
                assert_eq!(event.payload["block_lifecycle"], "completed", "{what}");
                assert_eq!(event.payload["block_version"], version + 1, "{what}");
                assert_block_stands(&setup, &block.id, BlockLifecycle::Completed, version + 1);
            }
        }
    }
}

#[test]
fn recovery_interrupts_two_unfinished_queries_of_one_block_and_leaves_it_to_the_newer() {
    let dir = scratch("query-interrupt-two");
    let setup = query_setup(&dir);
    let store = &setup.store;

    // Two unfinished queries of one block: the older running, the newer
    // queued behind it.
    let both = another_block(&setup, "both-unfinished");
    let running = query_in(store, &both.id, ExecutionState::Running);
    let queued = query_in(store, &both.id, ExecutionState::Queued);
    let both_version = store.block(&both.id).unwrap().version;
    // A finished newer query and an unfinished older one.
    let one = another_block(&setup, "one-unfinished");
    let unfinished = query_in(store, &one.id, ExecutionState::Running);
    let completed = query_in(store, &one.id, ExecutionState::Completed);
    let one_version = store.block(&one.id).unwrap().version;
    assert_block_stands(&setup, &both.id, BlockLifecycle::Queued, both_version);
    assert_block_stands(&setup, &one.id, BlockLifecycle::Completed, one_version);

    let interrupted = store.interrupt_unfinished().unwrap();
    let moved: Vec<(&QueryId, &str, &str, u64)> = interrupted
        .iter()
        .map(|committed| {
            let event = committed.event.as_ref().unwrap();
            assert_eq!(event.kind, EventKind::QueryInterrupted);
            assert_eq!(committed.record.state, ExecutionState::Interrupted);
            (
                &committed.record.id,
                event.payload["from"].as_str().unwrap(),
                event.payload["block_lifecycle"].as_str().unwrap(),
                event.payload["block_version"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        moved,
        [
            // The older query leaves the block queued for the newer one,
            (&running.id, "running", "queued", both_version),
            // which then ends it interrupted.
            (&queued.id, "queued", "interrupted", both_version + 1),
            // The block of a newer completed query stays completed.
            (&unfinished.id, "running", "completed", one_version),
        ]
    );
    assert_block_stands(
        &setup,
        &both.id,
        BlockLifecycle::Interrupted,
        both_version + 1,
    );
    assert_block_stands(&setup, &one.id, BlockLifecycle::Completed, one_version);
    assert_eq!(store.query(&completed.id).unwrap(), completed);
    assert!(store.interrupt_unfinished().unwrap().is_empty());
}

/// The response the tests store for a keyed agent query.
fn render_agent_query(committed: &Committed<AgentQuery>) -> Result<String, String> {
    Ok(json!({
        "block_id": committed.record.block.id.as_str(),
        "query_id": committed.record.query.id.as_str(),
        "seq": committed.event.as_ref().map(|event| event.seq),
    })
    .to_string())
}

#[test]
fn an_agent_query_is_written_with_its_block_in_one_keyed_transaction_and_attributed_throughout() {
    let dir = scratch("agent-query");
    let setup = query_setup(&dir);
    let store = &setup.store;
    let attribution = json!({
        "kind": "agent",
        "principal": {"type": "local_owner"},
        "workspace_id": setup.workspace.id.as_str(),
        "session_id": setup.session.id.as_str(),
        "client": null,
    });
    let sql = || sql_on(&setup.source.id, "SELECT id FROM users");
    let last_seq = store.workspace(&setup.workspace.id).unwrap().last_seq;

    // A failure at the commit leaves neither the block nor the query.
    let before = dump(&dir);
    let ledger_before = ledger(&dir);
    store
        .set_before_commit(Some(Box::new(|_: &Connection| {
            Err("injected failure".to_owned())
        })))
        .unwrap();
    assert!(matches!(
        store.queue_agent_query_keyed(
            &setup.session.id,
            NewAgentQuery {
                sql: sql(),
                route: Some(Engine::Sqlite),
                attribution: attribution.clone(),
                origin_block_id: None,
            },
            "key-agent",
            "agent",
            render_agent_query,
        ),
        Err(StoreError::RolledBack { .. })
    ));
    assert!(dump(&dir) == before, "a failed agent query left a change");
    assert_eq!(ledger(&dir), ledger_before);
    store.set_before_commit(None).unwrap();

    let (committed, response) = applied(
        store
            .queue_agent_query_keyed(
                &setup.session.id,
                NewAgentQuery {
                    sql: sql(),
                    route: Some(Engine::Sqlite),
                    attribution: attribution.clone(),
                    origin_block_id: None,
                },
                "key-agent",
                "agent",
                render_agent_query,
            )
            .unwrap(),
    );
    let AgentQuery { block, query } = &committed.record;
    assert_eq!(seqs(&committed.events), [last_seq + 1, last_seq + 2]);
    assert_eq!(committed.event.as_ref(), committed.events.last());
    assert_eq!(
        committed
            .events
            .iter()
            .map(|event| (event.kind, event.subject_id.as_str()))
            .collect::<Vec<_>>(),
        [
            (EventKind::BlockCreated, block.id.as_str()),
            (EventKind::QueryQueued, query.id.as_str()),
        ]
    );
    assert_eq!(
        committed.events[0].payload,
        json!({
            "session_id": setup.session.id.as_str(),
            "block_type": "sql",
            "lifecycle": "draft",
            "version": 1,
            "attribution": attribution,
        })
    );
    assert_eq!(
        committed.events[1].payload,
        json!({
            "block_id": block.id.as_str(),
            "session_id": setup.session.id.as_str(),
            "state": "queued",
            "block_lifecycle": "queued",
            "block_version": 2,
            "attribution": attribution,
        })
    );
    assert_eq!(
        (block.lifecycle, block.version),
        (BlockLifecycle::Queued, 2)
    );
    assert_eq!(store.block(&block.id).unwrap(), *block);
    assert_eq!(query.block_id, block.id);
    assert_eq!(query.state, ExecutionState::Queued);
    assert_eq!(query.attribution.as_ref(), Some(&attribution));
    assert_eq!(store.query(&query.id).unwrap(), *query);

    // A replay answers the stored response and changes nothing; the key
    // with another request is refused.
    let after = dump(&dir);
    assert_eq!(
        replayed(
            store
                .queue_agent_query_keyed(
                    &setup.session.id,
                    NewAgentQuery {
                        sql: sql(),
                        route: Some(Engine::Sqlite),
                        attribution: attribution.clone(),
                        origin_block_id: None,
                    },
                    "key-agent",
                    "agent",
                    render_agent_query,
                )
                .unwrap()
        ),
        response
    );
    assert!(matches!(
        store.queue_agent_query_keyed(
            &setup.session.id,
            NewAgentQuery {
                sql: sql(),
                route: Some(Engine::Sqlite),
                attribution: attribution.clone(),
                origin_block_id: None,
            },
            "key-agent",
            "another agent",
            render_agent_query,
        ),
        Err(StoreError::IdempotencyKeyReused { .. })
    ));
    assert!(
        dump(&dir) == after,
        "a replay or a reused key left a change"
    );

    // Every later event of the query carries the attribution, and the
    // artifact keeps a copy of it.
    let running = store
        .transition_query(&query.id, ExecutionState::Running, None)
        .unwrap();
    assert_eq!(running.event.unwrap().payload["attribution"], attribution);
    let completed = store
        .complete_query(&query.id, new_artifact(&query.id, 100), None)
        .unwrap();
    for event in &completed.events {
        assert_eq!(event.payload["attribution"], attribution, "{event:?}");
    }
    assert_eq!(
        completed.record.artifact.attribution.as_ref(),
        Some(&attribution)
    );
    assert_eq!(
        store
            .artifact(&completed.record.artifact.id)
            .unwrap()
            .attribution
            .as_ref(),
        Some(&attribution)
    );
    let failed = applied(
        store
            .queue_agent_query_keyed(
                &setup.session.id,
                NewAgentQuery {
                    sql: sql(),
                    route: Some(Engine::Sqlite),
                    attribution: attribution.clone(),
                    origin_block_id: None,
                },
                "key-agent-failed",
                "agent failed",
                render_agent_query,
            )
            .unwrap(),
    )
    .0
    .record
    .query;
    let refused = store
        .transition_query(
            &failed.id,
            ExecutionState::Failed,
            Some(QueryError {
                code: "read_only".to_owned(),
                message: "the statement writes".to_owned(),
            }),
        )
        .unwrap();
    let payload = refused.event.unwrap().payload;
    assert_eq!(payload["attribution"], attribution);
    assert_eq!(payload["error_code"], "read_only");

    // A query of a client's execute request has no attribution, and none of
    // its events has the field.
    let plain = query_in(store, &setup.block.id, ExecutionState::Completed);
    assert_eq!(plain.attribution, None);
    let plain_artifact = plain.artifact_id.unwrap();
    assert_eq!(store.artifact(&plain_artifact).unwrap().attribution, None);
    let attributed: Vec<String> = store
        .events(&setup.workspace.id)
        .unwrap()
        .into_iter()
        .filter(|event| event.payload.get("attribution").is_some())
        .map(|event| event.subject_id)
        .collect();
    let agent_subjects: HashSet<String> = [
        block.id.as_str(),
        query.id.as_str(),
        completed.record.artifact.id.as_str(),
        completed.record.table_block.id.as_str(),
        failed.block_id.as_str(),
        failed.id.as_str(),
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert!(
        attributed
            .iter()
            .all(|subject| agent_subjects.contains(subject)),
        "{attributed:?}"
    );
    assert_eq!(attributed.len(), 9);
}

#[test]
fn an_agent_query_needs_an_open_session_and_a_source_of_its_workspace() {
    let dir = scratch("agent-query-refused");
    let setup = query_setup(&dir);
    let store = &setup.store;
    let attribution = json!({"kind": "agent", "principal": {"type": "local_owner"}});
    let other = store.create_workspace("other").unwrap().record;
    let foreign = store
        .register_source(&other.id, &new_source("foreign", SourceKind::Sqlite))
        .unwrap()
        .record;
    let before = dump(&dir);
    assert!(matches!(
        store.queue_agent_query_keyed(
            &setup.session.id,
            NewAgentQuery {
                sql: sql_on(&foreign.id, "SELECT 1"),
                route: Some(Engine::Sqlite),
                attribution: attribution.clone(),
                origin_block_id: None,
            },
            "key-foreign",
            "foreign",
            render_agent_query,
        ),
        Err(StoreError::UnknownSource { id }) if id == foreign.id
    ));
    store.close_session(&setup.session.id).unwrap();
    let closed = dump(&dir);
    assert!(matches!(
        store.queue_agent_query_keyed(
            &setup.session.id,
            NewAgentQuery {
                sql: sql_on(&setup.source.id, "SELECT 1"),
                route: Some(Engine::Sqlite),
                attribution: attribution.clone(),
                origin_block_id: None,
            },
            "key-closed",
            "closed",
            render_agent_query,
        ),
        Err(StoreError::SessionClosed { .. })
    ));
    assert!(dump(&dir) == closed, "a refused agent query left a change");
    assert!(before != closed);
}

/// The response the tests store for a keyed approval request.
fn render_approval(committed: &Committed<Approval>) -> Result<String, String> {
    Ok(json!({
        "id": committed.record.id.as_str(),
        "seq": committed.event.as_ref().map(|event| event.seq),
    })
    .to_string())
}

/// A semantic correction requested by the local owner, waiting `timeout_ms`.
fn correction(timeout_ms: u64) -> NewApproval {
    NewApproval {
        requester: json!({
            "kind": "agent",
            "principal": {"type": "local_owner"},
            "client": null,
        }),
        block_id: None,
        action: json!({
            "kind": "semantic_correction",
            "source_id": "src_01jfz8m7r1n5c2h3k4p5q6r7sb",
            "relationship_key": "payments.user_id->users.id",
            "verdict": "accepted",
            "reason": null,
        }),
        timeout_ms,
    }
}

/// Requests `new` in `session` under `key`, which must make the write.
fn request(
    store: &Store,
    session: &SessionId,
    new: &NewApproval,
    key: &str,
) -> Committed<Approval> {
    applied(
        store
            .request_approval_keyed(session, new, key, key, render_approval)
            .unwrap(),
    )
    .0
}

/// The approval a settle moved, with its one event.
fn settled(outcome: SettleOutcome) -> Committed<Approval> {
    match outcome {
        SettleOutcome::Settled(committed) => committed,
        other => panic!("expected Settled, got {other:?}"),
    }
}

#[test]
fn an_approval_is_requested_pending_with_its_one_event_and_a_retry_records_neither_again() {
    let dir = scratch("approval-request");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let session = store.create_session(&workspace.id).unwrap().record;

    let (requested, response) = applied(
        store
            .request_approval_keyed(
                &session.id,
                &correction(300_000),
                "key-1",
                "f",
                render_approval,
            )
            .unwrap(),
    );
    let approval = &requested.record;
    assert!(approval.id.as_str().starts_with("apr_"), "{}", approval.id);
    assert_eq!(approval.workspace_id, workspace.id);
    assert_eq!(approval.session_id, session.id);
    assert_eq!(approval.state, ApprovalState::Pending);
    assert_eq!(approval.action_kind, "semantic_correction");
    assert_eq!(approval.action, correction(300_000).action);
    assert_eq!(approval.requester, correction(300_000).requester);
    assert_eq!(approval.block_id, None);
    assert_eq!(approval.decided_by, None);
    assert_eq!(approval.decided_at, None);
    assert_eq!(approval.expires_at, approval.requested_at + 300_000);

    // One event, the next of the workspace's sequence, with the approval as
    // it was requested.
    assert_eq!(requested.events.len(), 1);
    let event = requested.event.clone().unwrap();
    assert_eq!(event.kind, EventKind::ApprovalRequested);
    assert_eq!(event.seq, 3);
    assert_eq!(event.subject_id, approval.id.as_str());
    assert_eq!(event.payload, json!({ "approval": approval.to_value() }));
    assert_eq!(event.payload["approval"]["state"], "pending");
    assert_eq!(event.recorded_at, approval.requested_at);
    assert_eq!(store.events(&workspace.id).unwrap().last(), Some(&event));

    // A retry of the key returns the stored response and records nothing.
    assert_eq!(
        replayed(
            store
                .request_approval_keyed(
                    &session.id,
                    &correction(300_000),
                    "key-1",
                    "f",
                    render_approval
                )
                .unwrap()
        ),
        response
    );
    assert!(matches!(
        store.request_approval_keyed(
            &session.id,
            &correction(1_000),
            "key-1",
            "g",
            render_approval
        ),
        Err(StoreError::IdempotencyKeyReused { .. })
    ));
    assert_eq!(seqs(&store.events(&workspace.id).unwrap()), one_to(3));
    assert_eq!(
        store.approvals(&workspace.id, false).unwrap(),
        std::slice::from_ref(approval)
    );
    assert_eq!(store.approval(&approval.id).unwrap(), *approval);
}

#[test]
fn an_approval_settles_once_and_a_repeat_or_another_decision_changes_nothing() {
    let dir = scratch("approval-settle");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let session = store.create_session(&workspace.id).unwrap().record;
    let approved = request(&store, &session.id, &correction(300_000), "key-approved").record;
    let denied = request(&store, &session.id, &correction(300_000), "key-denied").record;
    let device = ApprovalDecider::Device {
        device_id: DeviceId::mint().unwrap(),
    };
    let at = approved.requested_at + 5;

    let first = settled(
        store
            .settle_approval(&approved.id, Settlement::Approved, &device, at)
            .unwrap(),
    );
    assert_eq!(first.record.state, ApprovalState::Approved);
    assert_eq!(first.record.decided_by.as_ref(), Some(&device));
    assert_eq!(first.record.decided_at, Some(at));
    assert_eq!(
        first.record,
        Approval {
            state: ApprovalState::Approved,
            decided_by: Some(device.clone()),
            decided_at: Some(at),
            ..approved.clone()
        }
    );
    let event = first.event.clone().unwrap();
    assert_eq!(first.events.len(), 1);
    assert_eq!(event.kind, EventKind::ApprovalApproved);
    assert_eq!(event.seq, 5);
    assert_eq!(event.subject_id, approved.id.as_str());
    assert_eq!(event.recorded_at, at);
    assert_eq!(
        event.payload,
        json!({ "approval": first.record.to_value() })
    );
    assert_eq!(event.payload["approval"]["decided_by"]["kind"], "device");

    let denial = settled(
        store
            .settle_approval(
                &denied.id,
                Settlement::Denied,
                &ApprovalDecider::LocalOwner,
                at,
            )
            .unwrap(),
    );
    assert_eq!(
        denial.event.as_ref().unwrap().kind,
        EventKind::ApprovalDenied
    );
    assert_eq!(denial.event.as_ref().unwrap().seq, 6);
    let events = store.events(&workspace.id).unwrap();
    assert_eq!(seqs(&events), one_to(6));

    // The same decision again, by anyone, answers the settled approval as it
    // stands and records no event.
    for decider in [&device, &ApprovalDecider::LocalOwner] {
        assert_eq!(
            store
                .settle_approval(&approved.id, Settlement::Approved, decider, at + 10)
                .unwrap(),
            SettleOutcome::AlreadySame(first.record.clone())
        );
    }
    assert_eq!(
        store
            .settle_approval(
                &denied.id,
                Settlement::Denied,
                &ApprovalDecider::Timeout,
                at + 10
            )
            .unwrap(),
        SettleOutcome::AlreadySame(denial.record.clone())
    );
    // Another decision is a conflict, with the approval as it stands.
    assert_eq!(
        store
            .settle_approval(
                &approved.id,
                Settlement::Denied,
                &ApprovalDecider::Timeout,
                at + 10
            )
            .unwrap(),
        SettleOutcome::Conflict(first.record.clone())
    );
    assert_eq!(
        store
            .settle_approval(&denied.id, Settlement::Approved, &device, at + 10)
            .unwrap(),
        SettleOutcome::Conflict(denial.record.clone())
    );
    // An unknown approval is neither.
    assert_eq!(
        store
            .settle_approval(
                &ApprovalId::mint().unwrap(),
                Settlement::Denied,
                &ApprovalDecider::LocalOwner,
                at
            )
            .unwrap(),
        SettleOutcome::Unknown
    );
    assert!(matches!(
        store.approval(&ApprovalId::mint().unwrap()),
        Err(StoreError::UnknownApproval { .. })
    ));

    assert_eq!(store.events(&workspace.id).unwrap(), events);
    assert_eq!(
        store.approvals(&workspace.id, false).unwrap(),
        [first.record, denial.record]
    );
    assert!(store.approvals(&workspace.id, true).unwrap().is_empty());
    assert!(store.pending_approvals().unwrap().is_empty());
}

#[test]
fn the_timeout_never_approves() {
    let dir = scratch("approval-timeout");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let session = store.create_session(&workspace.id).unwrap().record;
    let pending = request(&store, &session.id, &correction(100), "key").record;
    let before = dump(&dir);
    assert!(matches!(
        store.settle_approval(
            &pending.id,
            Settlement::Approved,
            &ApprovalDecider::Timeout,
            pending.expires_at
        ),
        Err(StoreError::TimeoutNeverApproves { id }) if id == pending.id
    ));
    assert!(dump(&dir) == before, "a refused settle left a change");

    let denied = settled(
        store
            .settle_approval(
                &pending.id,
                Settlement::Denied,
                &ApprovalDecider::Timeout,
                pending.expires_at,
            )
            .unwrap(),
    );
    assert_eq!(denied.record.decided_by, Some(ApprovalDecider::Timeout));
    assert_eq!(denied.record.decided_at, Some(pending.expires_at));
    assert_eq!(
        denied.event.unwrap().payload["approval"]["decided_by"],
        json!({"kind": "timeout"})
    );
}

#[test]
fn an_approval_write_failed_before_its_commit_leaves_neither_the_change_nor_its_event() {
    let dir = scratch("approval-atomic");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let session = store.create_session(&workspace.id).unwrap().record;
    let pending = request(&store, &session.id, &correction(300_000), "key-kept").record;
    let before = dump(&dir);

    // The check sees, inside the transaction, the approval rows and the
    // events the write just made, and then fails the write.
    let counts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = std::sync::Arc::clone(&counts);
    store
        .set_before_commit(Some(Box::new(move |transaction: &Connection| {
            let count = |sql: &str| {
                transaction
                    .query_row(sql, [], |row| row.get::<_, i64>(0))
                    .map_err(|error| error.to_string())
            };
            seen.lock().unwrap().push((
                count("SELECT count(*) FROM approvals WHERE state = 'pending'")?,
                count("SELECT count(*) FROM events WHERE kind LIKE 'approval.%'")?,
            ));
            Err("injected failure".to_owned())
        })))
        .unwrap();
    let failures = [
        store
            .request_approval_keyed(
                &session.id,
                &correction(300_000),
                "key-new",
                "f",
                render_approval,
            )
            .unwrap_err(),
        store
            .settle_approval(
                &pending.id,
                Settlement::Approved,
                &ApprovalDecider::LocalOwner,
                pending.requested_at + 1,
            )
            .unwrap_err(),
    ];
    for error in &failures {
        match error {
            StoreError::RolledBack { reason, .. } => assert_eq!(reason, "injected failure"),
            other => panic!("expected RolledBack, got {other:?}"),
        }
    }
    // The request saw two pending approvals and two requested events; the
    // settle saw none pending and one more event.
    assert_eq!(*counts.lock().unwrap(), [(2, 2), (0, 2)]);
    assert!(
        dump(&dir) == before,
        "a failed approval write left a change"
    );
    assert_eq!(store.approval(&pending.id).unwrap(), pending);

    // Without the check, the same writes are made.
    store.set_before_commit(None).unwrap();
    request(&store, &session.id, &correction(300_000), "key-new");
    settled(
        store
            .settle_approval(
                &pending.id,
                Settlement::Approved,
                &ApprovalDecider::LocalOwner,
                pending.requested_at + 1,
            )
            .unwrap(),
    );
    assert_eq!(seqs(&store.events(&workspace.id).unwrap()), one_to(5));
}

#[test]
fn an_approval_needs_an_open_session_and_a_block_of_its_workspace() {
    let dir = scratch("approval-refused");
    let setup = query_setup(&dir);
    let store = &setup.store;
    let other = store.create_workspace("other").unwrap().record;
    let other_session = store.create_session(&other.id).unwrap().record;
    let foreign = applied(
        store
            .create_block_keyed(
                &other_session.id,
                sql_on(
                    &store
                        .register_source(&other.id, &new_source("foreign", SourceKind::Sqlite))
                        .unwrap()
                        .record
                        .id,
                    "SELECT 1",
                ),
                "key-foreign-block",
                "foreign-block",
                render_block,
            )
            .unwrap(),
    )
    .0
    .record;
    let before = dump(&dir);
    let on_block = |block_id: &BlockId| NewApproval {
        block_id: Some(block_id.clone()),
        ..correction(300_000)
    };
    assert!(matches!(
        store.request_approval_keyed(
            &setup.session.id,
            &on_block(&foreign.id),
            "key-foreign",
            "foreign",
            render_approval,
        ),
        Err(StoreError::UnknownBlock { id }) if id == foreign.id
    ));
    assert!(matches!(
        store.request_approval_keyed(
            &SessionId::mint().unwrap(),
            &correction(300_000),
            "key-unknown",
            "unknown",
            render_approval,
        ),
        Err(StoreError::UnknownSession { .. })
    ));
    assert!(dump(&dir) == before, "a refused approval left a change");

    // A block of the session's workspace is kept with the approval.
    let on_own = request(
        store,
        &setup.session.id,
        &on_block(&setup.block.id),
        "key-own",
    );
    assert_eq!(on_own.record.block_id.as_ref(), Some(&setup.block.id));
    assert_eq!(
        on_own.event.unwrap().payload["approval"]["block_id"],
        setup.block.id.as_str()
    );

    store.close_session(&setup.session.id).unwrap();
    let closed = dump(&dir);
    assert!(matches!(
        store.request_approval_keyed(
            &setup.session.id,
            &correction(300_000),
            "key-closed",
            "closed",
            render_approval,
        ),
        Err(StoreError::SessionClosed { .. })
    ));
    assert!(dump(&dir) == closed, "a refused approval left a change");
}

#[test]
fn approvals_and_their_decisions_are_read_back_after_a_reopen() {
    let dir = scratch("approval-reopen");
    let (workspace, settled_approval, pending, events) = {
        let store = Store::open(&dir).unwrap();
        let workspace = store.create_workspace("w").unwrap().record;
        let session = store.create_session(&workspace.id).unwrap().record;
        let first = request(&store, &session.id, &correction(300_000), "key-first").record;
        let pending = request(&store, &session.id, &correction(100_000), "key-pending").record;
        let settled_approval = settled(
            store
                .settle_approval(
                    &first.id,
                    Settlement::Denied,
                    &ApprovalDecider::LocalOwner,
                    first.requested_at + 3,
                )
                .unwrap(),
        )
        .record;
        let events = store.events(&workspace.id).unwrap();
        (workspace.id, settled_approval, pending, events)
    };

    let store = Store::open(&dir).unwrap();
    assert_eq!(
        store.approval(&settled_approval.id).unwrap(),
        settled_approval
    );
    assert_eq!(store.approval(&pending.id).unwrap(), pending);
    assert_eq!(
        store.approvals(&workspace, false).unwrap(),
        [settled_approval.clone(), pending.clone()]
    );
    assert_eq!(
        store.approvals(&workspace, true).unwrap(),
        std::slice::from_ref(&pending)
    );
    assert_eq!(
        store.pending_approvals().unwrap(),
        std::slice::from_ref(&pending)
    );
    // The requested and decided events keep their sequence numbers.
    assert_eq!(store.events(&workspace).unwrap(), events);
    let kinds: Vec<(u64, EventKind)> = events.iter().map(|event| (event.seq, event.kind)).collect();
    assert_eq!(
        kinds,
        [
            (1, EventKind::WorkspaceCreated),
            (2, EventKind::SessionCreated),
            (3, EventKind::ApprovalRequested),
            (4, EventKind::ApprovalRequested),
            (5, EventKind::ApprovalDenied),
        ]
    );
    // The pending one can still be decided once.
    let approved = settled(
        store
            .settle_approval(
                &pending.id,
                Settlement::Approved,
                &ApprovalDecider::LocalOwner,
                pending.requested_at + 9,
            )
            .unwrap(),
    );
    assert_eq!(approved.event.unwrap().seq, 6);
    assert!(store.pending_approvals().unwrap().is_empty());
    assert!(matches!(
        store.approvals(&WorkspaceId::mint().unwrap(), false),
        Err(StoreError::UnknownWorkspace { .. })
    ));
}

#[test]
fn pending_approvals_of_every_workspace_are_listed_by_expiry() {
    let dir = scratch("approval-pending");
    let store = Store::open(&dir).unwrap();
    let first = store.create_workspace("first").unwrap().record;
    let second = store.create_workspace("second").unwrap().record;
    let first_session = store.create_session(&first.id).unwrap().record;
    let second_session = store.create_session(&second.id).unwrap().record;
    let late = request(
        &store,
        &first_session.id,
        &correction(3_600_000),
        "key-late",
    )
    .record;
    let soon = request(&store, &second_session.id, &correction(1_000), "key-soon").record;
    let middle = request(&store, &first_session.id, &correction(60_000), "key-middle").record;
    assert_eq!(
        store.pending_approvals().unwrap(),
        [soon.clone(), middle.clone(), late.clone()]
    );
    assert_eq!(
        store.approvals(&first.id, true).unwrap(),
        [late.clone(), middle.clone()]
    );
    assert_eq!(store.approvals(&second.id, true).unwrap(), [soon]);
}

/// A terminal to record: a shell at 24 by 80 with a 4 KiB scrollback cap.
fn new_terminal(command: &str) -> NewTerminal {
    NewTerminal {
        command: command.to_owned(),
        args: vec!["-c".to_owned(), "top".to_owned()],
        working_directory: "/home/ada".to_owned(),
        env_names: vec!["PATH".to_owned(), "LANG".to_owned()],
        size: TerminalSize { rows: 24, cols: 80 },
        scrollback_max_bytes: 4096,
    }
}

/// The response the tests store for a keyed terminal write.
fn render_terminal(committed: &Committed<Terminal>) -> Result<String, String> {
    Ok(json!({
        "id": committed.record.id.as_str(),
        "state": committed.record.state.as_str(),
        "seq": committed.event.as_ref().map(|event| event.seq),
    })
    .to_string())
}

/// Records `terminal` in `session` under `key` and answers what it
/// committed.
fn create_terminal(
    store: &Store,
    session: &SessionId,
    terminal: &NewTerminal,
    key: &str,
) -> Committed<Terminal> {
    applied(
        store
            .create_terminal_keyed(session, terminal, key, "fingerprint", render_terminal)
            .unwrap(),
    )
    .0
}

#[test]
fn a_terminal_is_created_once_per_key_in_an_open_session_with_its_block_created_event() {
    let dir = scratch("terminal-create");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let session = store.create_session(&workspace.id).unwrap().record;
    let terminal = new_terminal("/bin/sh");

    let (created, response) = applied(
        store
            .create_terminal_keyed(&session.id, &terminal, "key-1", "fp-1", render_terminal)
            .unwrap(),
    );
    let record = created.record.clone();
    assert!(record.id.as_str().starts_with("blk_"));
    assert!(ledger(&dir).contains(record.id.as_str()));
    assert_eq!(
        (
            &record.workspace_id,
            &record.session_id,
            record.command.as_str(),
            record.args.as_slice(),
            record.working_directory.as_str(),
            record.env_names.as_slice(),
            record.size,
            record.scrollback_max_bytes,
        ),
        (
            &workspace.id,
            &session.id,
            "/bin/sh",
            terminal.args.as_slice(),
            "/home/ada",
            terminal.env_names.as_slice(),
            TerminalSize { rows: 24, cols: 80 },
            4096,
        )
    );
    assert_eq!(record.state, TerminalState::Running);
    assert_eq!(
        (
            record.exit_status,
            record.exit_reason,
            record.final_output_offset,
            record.ended_at,
        ),
        (None, None, None, None)
    );
    assert_eq!(record.version, 1);
    assert_eq!(record.created_at, record.updated_at);
    assert_eq!(created.events.len(), 1);
    let event = created.event.clone().unwrap();
    assert_eq!(event.kind, EventKind::BlockCreated);
    assert_eq!(event.subject_id, record.id.as_str());
    assert_eq!(event.seq, 3);
    assert_eq!(
        event.payload,
        json!({
            "session_id": session.id.as_str(),
            "block_type": "terminal",
            "lifecycle": "running",
            "version": 1,
        })
    );
    assert_eq!(store.terminal(&record.id).unwrap(), record);
    assert_eq!(
        store.terminals(&workspace.id).unwrap(),
        std::slice::from_ref(&record)
    );
    // Its block is not one of the SQL and Table blocks.
    assert!(store.blocks(&workspace.id).unwrap().is_empty());
    assert!(matches!(
        store.block(&record.id),
        Err(StoreError::UnknownBlock { .. })
    ));

    // The same key and request records nothing again and answers the same
    // response; another request under the key is refused.
    let events = store.events(&workspace.id).unwrap();
    assert_eq!(
        replayed(
            store
                .create_terminal_keyed(&session.id, &terminal, "key-1", "fp-1", render_terminal)
                .unwrap()
        ),
        response
    );
    assert!(matches!(
        store.create_terminal_keyed(&session.id, &terminal, "key-1", "fp-2", render_terminal),
        Err(StoreError::IdempotencyKeyReused { .. })
    ));
    assert_eq!(store.events(&workspace.id).unwrap(), events);
    assert_eq!(
        store.terminals(&workspace.id).unwrap(),
        std::slice::from_ref(&record)
    );

    // A terminal the store does not record is refused, records nothing and
    // stores no key.
    let keys = stored_keys(&dir);
    let mut invalid = Vec::new();
    for change in [
        |terminal: &mut NewTerminal| terminal.command.clear(),
        |terminal: &mut NewTerminal| terminal.working_directory = "relative".to_owned(),
        |terminal: &mut NewTerminal| terminal.size.rows = 0,
        |terminal: &mut NewTerminal| terminal.size.cols = 0,
        |terminal: &mut NewTerminal| terminal.env_names.push(String::new()),
        |terminal: &mut NewTerminal| terminal.env_names.push("A=B".to_owned()),
        |terminal: &mut NewTerminal| terminal.env_names.push("A\0".to_owned()),
        |terminal: &mut NewTerminal| terminal.scrollback_max_bytes = u64::MAX,
    ] {
        let mut terminal = new_terminal("/bin/sh");
        change(&mut terminal);
        invalid.push(terminal);
    }
    for (index, terminal) in invalid.iter().enumerate() {
        let refused = store.create_terminal_keyed(
            &session.id,
            terminal,
            &format!("invalid-{index}"),
            "fp",
            render_terminal,
        );
        assert!(
            matches!(refused, Err(StoreError::InvalidTerminal { .. })),
            "{terminal:?}: {refused:?}"
        );
    }
    // A terminal block is not created as a block.
    let config = BlockConfig::Terminal(record.config());
    assert!(matches!(
        store.create_block(&workspace.id, &session.id, config),
        Err(StoreError::InvalidTerminal { .. })
    ));
    // An unknown or closed session is refused.
    assert!(matches!(
        store.create_terminal_keyed(
            &SessionId::mint().unwrap(),
            &terminal,
            "unknown-session",
            "fp",
            render_terminal
        ),
        Err(StoreError::UnknownSession { .. })
    ));
    store.close_session(&session.id).unwrap();
    let events = store.events(&workspace.id).unwrap();
    assert!(matches!(
        store.create_terminal_keyed(&session.id, &terminal, "closed", "fp", render_terminal),
        Err(StoreError::SessionClosed { .. })
    ));
    assert_eq!(store.events(&workspace.id).unwrap(), events);
    assert_eq!(stored_keys(&dir), keys);
    assert_eq!(store.terminals(&workspace.id).unwrap(), [record]);

    // An ID that names no terminal is refused by every read and write.
    let unknown = BlockId::mint().unwrap();
    assert!(matches!(
        store.terminal(&unknown),
        Err(StoreError::UnknownTerminal { .. })
    ));
    assert!(matches!(
        store.resize_terminal(&unknown, TerminalSize { rows: 1, cols: 1 }),
        Err(StoreError::UnknownTerminal { .. })
    ));
    assert!(matches!(
        store.exit_terminal(&unknown, TerminalExitStatus::Code(0), 0),
        Err(StoreError::UnknownTerminal { .. })
    ));
    assert!(matches!(
        store.interrupt_terminal(&unknown, TerminalInterruption::DaemonRestart, 0),
        Err(StoreError::UnknownTerminal { .. })
    ));
    assert!(matches!(
        store.terminals(&WorkspaceId::mint().unwrap()),
        Err(StoreError::UnknownWorkspace { .. })
    ));

    // The key survives a reopen.
    drop(store);
    let store = Store::open(&dir).unwrap();
    assert_eq!(
        replayed(
            store
                .create_terminal_keyed(&session.id, &terminal, "key-1", "fp-1", render_terminal)
                .unwrap()
        ),
        response
    );
}

#[test]
fn every_terminal_transition_records_exactly_one_event_and_an_ended_terminal_refuses_every_other() {
    let dir = scratch("terminal-transitions");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let session = store.create_session(&workspace.id).unwrap().record;
    let created = create_terminal(&store, &session.id, &new_terminal("/bin/sh"), "a").record;

    // A resize records one event and leaves the block's lifecycle and
    // version; the size it has records none.
    let resized = store
        .resize_terminal(
            &created.id,
            TerminalSize {
                rows: 50,
                cols: 132,
            },
        )
        .unwrap();
    assert_eq!(resized.events.len(), 1);
    let event = resized.event.clone().unwrap();
    assert_eq!(
        (event.kind, event.subject_id.as_str(), event.seq),
        (EventKind::TerminalResized, created.id.as_str(), 4)
    );
    assert_eq!(event.payload, json!({"rows": 50, "cols": 132}));
    assert_eq!(
        resized.record.size,
        TerminalSize {
            rows: 50,
            cols: 132
        }
    );
    assert_eq!(
        (resized.record.state, resized.record.version),
        (TerminalState::Running, 1)
    );
    assert_eq!(store.terminal(&created.id).unwrap(), resized.record);
    let same = store
        .resize_terminal(
            &created.id,
            TerminalSize {
                rows: 50,
                cols: 132,
            },
        )
        .unwrap();
    assert_eq!((same.event, same.events.len()), (None, 0));
    assert_eq!(same.record, resized.record);
    // A size with no row or column is refused.
    assert!(matches!(
        store.resize_terminal(&created.id, TerminalSize { rows: 0, cols: 80 }),
        Err(StoreError::InvalidTerminal { .. })
    ));
    // A signal number below 1 is refused.
    assert!(matches!(
        store.exit_terminal(&created.id, TerminalExitStatus::Signal(0), 1),
        Err(StoreError::InvalidTerminal { .. })
    ));
    assert_eq!(store.terminal(&created.id).unwrap(), resized.record);

    // The process ends by a signal: one event, the block `exited` at
    // version 2.
    let exited = store
        .exit_terminal(&created.id, TerminalExitStatus::Signal(15), 20_480)
        .unwrap();
    assert_eq!(exited.events.len(), 1);
    let record = exited.record.clone();
    assert_eq!(record.state, TerminalState::Exited);
    assert_eq!(record.exit_status, Some(TerminalExitStatus::Signal(15)));
    assert_eq!(record.exit_reason, Some(TerminalExitReason::ProcessExited));
    assert_eq!(record.final_output_offset, Some(20_480));
    assert_eq!(record.version, 2);
    assert_eq!(record.ended_at, Some(record.updated_at));
    assert_eq!(record.block().lifecycle, BlockLifecycle::Exited);
    let event = exited.event.clone().unwrap();
    assert_eq!(
        (event.kind, event.subject_id.as_str(), event.seq),
        (EventKind::TerminalExited, created.id.as_str(), 5)
    );
    assert_eq!(
        event.payload,
        json!({
            "state": "exited",
            "exit_status": {"kind": "signal", "signal": 15},
            "exit_reason": "process_exited",
            "output_offset": 20_480,
            "block_lifecycle": "exited",
            "block_version": 2,
        })
    );
    assert_eq!(store.terminal(&created.id).unwrap(), record);

    // Every change of an ended terminal is refused and changes nothing.
    let events = store.events(&workspace.id).unwrap();
    let refusals = [
        store.resize_terminal(&created.id, TerminalSize { rows: 10, cols: 10 }),
        store.exit_terminal(&created.id, TerminalExitStatus::Code(0), 30_000),
        store.interrupt_terminal(&created.id, TerminalInterruption::DaemonRestart, 30_000),
        store.interrupt_terminal(
            &created.id,
            TerminalInterruption::DaemonShutdown {
                exit_status: Some(TerminalExitStatus::Signal(9)),
            },
            30_000,
        ),
    ];
    for refused in refusals {
        match refused {
            Err(StoreError::TerminalNotRunning { id, state }) => {
                assert_eq!((id, state), (created.id.clone(), TerminalState::Exited));
            }
            other => panic!("expected TerminalNotRunning, got {other:?}"),
        }
    }
    assert_eq!(store.events(&workspace.id).unwrap(), events);
    assert_eq!(store.terminal(&created.id).unwrap(), record);

    // A process that exits with a code records it the same way.
    let coded = create_terminal(&store, &session.id, &new_terminal("make"), "b").record;
    let exited = store
        .exit_terminal(&coded.id, TerminalExitStatus::Code(2), 0)
        .unwrap();
    assert_eq!(
        exited.event.unwrap().payload["exit_status"],
        json!({"kind": "code", "code": 2})
    );
    assert_eq!(exited.record.exit_status, Some(TerminalExitStatus::Code(2)));

    // One event per transition, with the next sequence number each.
    let events = store.events(&workspace.id).unwrap();
    assert_eq!(seqs(&events), one_to(7));
    let kinds: Vec<EventKind> = events.iter().map(|event| event.kind).collect();
    assert_eq!(
        kinds,
        [
            EventKind::WorkspaceCreated,
            EventKind::SessionCreated,
            EventKind::BlockCreated,
            EventKind::TerminalResized,
            EventKind::TerminalExited,
            EventKind::BlockCreated,
            EventKind::TerminalExited,
        ]
    );
}

#[test]
fn a_running_terminal_is_interrupted_exactly_once() {
    let dir = scratch("terminal-interrupt");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let session = store.create_session(&workspace.id).unwrap().record;
    let other = store.create_workspace("other").unwrap().record;
    let other_session = store.create_session(&other.id).unwrap().record;
    let stopped = create_terminal(&store, &session.id, &new_terminal("a"), "a").record;
    let left = create_terminal(&store, &session.id, &new_terminal("b"), "b").record;
    let ended = create_terminal(&store, &session.id, &new_terminal("c"), "c").record;
    let elsewhere = create_terminal(&store, &other_session.id, &new_terminal("d"), "d").record;
    store
        .exit_terminal(&ended.id, TerminalExitStatus::Code(0), 3)
        .unwrap();

    // A graceful stop records the status it reaped.
    let shutdown = store
        .interrupt_terminal(
            &stopped.id,
            TerminalInterruption::DaemonShutdown {
                exit_status: Some(TerminalExitStatus::Signal(9)),
            },
            512,
        )
        .unwrap();
    assert_eq!(shutdown.events.len(), 1);
    assert_eq!(shutdown.record.state, TerminalState::Interrupted);
    assert_eq!(
        shutdown.record.exit_reason,
        Some(TerminalExitReason::DaemonShutdown)
    );
    assert_eq!(
        shutdown.record.block().lifecycle,
        BlockLifecycle::Interrupted
    );
    let event = shutdown.event.unwrap();
    assert_eq!(event.kind, EventKind::TerminalInterrupted);
    assert_eq!(
        event.payload,
        json!({
            "state": "interrupted",
            "exit_status": {"kind": "signal", "signal": 9},
            "exit_reason": "daemon_shutdown",
            "output_offset": 512,
            "block_lifecycle": "interrupted",
            "block_version": 2,
        })
    );
    match store.interrupt_terminal(&stopped.id, TerminalInterruption::DaemonRestart, 600) {
        Err(StoreError::TerminalNotRunning { state, .. }) => {
            assert_eq!(state, TerminalState::Interrupted);
        }
        other => panic!("expected TerminalNotRunning, got {other:?}"),
    }

    // A restart interrupts every terminal still running, in every
    // workspace, with no status and the offset it is given, one event each.
    drop(store);
    let store = Store::open(&dir).unwrap();
    let before = store.events(&workspace.id).unwrap();
    let mut asked = Vec::new();
    let interrupted = store
        .interrupt_running_terminals(|terminal| {
            asked.push(terminal.id.clone());
            if terminal.id == left.id { 9_216 } else { 0 }
        })
        .unwrap();
    assert_eq!(asked, [left.id.clone(), elsewhere.id.clone()]);
    let ids: Vec<&BlockId> = interrupted
        .iter()
        .map(|committed| &committed.record.id)
        .collect();
    assert_eq!(ids, [&left.id, &elsewhere.id]);
    for committed in &interrupted {
        assert_eq!(committed.events.len(), 1);
        assert_eq!(committed.record.state, TerminalState::Interrupted);
        assert_eq!(committed.record.exit_status, None);
        assert_eq!(
            committed.record.exit_reason,
            Some(TerminalExitReason::DaemonRestart)
        );
    }
    assert_eq!(
        interrupted[0].event.as_ref().unwrap().payload,
        json!({
            "state": "interrupted",
            "exit_status": null,
            "exit_reason": "daemon_restart",
            "output_offset": 9_216,
            "block_lifecycle": "interrupted",
            "block_version": 2,
        })
    );
    let after = store.events(&workspace.id).unwrap();
    assert_eq!(after.len(), before.len() + 1);
    assert_eq!(after.last().unwrap().kind, EventKind::TerminalInterrupted);
    assert_eq!(after.last().unwrap().subject_id, left.id.as_str());
    let elsewhere_events = store.events(&other.id).unwrap();
    assert_eq!(
        elsewhere_events.last().unwrap().kind,
        EventKind::TerminalInterrupted
    );

    // A second call finds nothing to interrupt and changes nothing.
    let all_events = (
        store.events(&workspace.id).unwrap(),
        store.events(&other.id).unwrap(),
    );
    let terminals = store.terminals(&workspace.id).unwrap();
    let again = store
        .interrupt_running_terminals(|terminal| panic!("{} is not running", terminal.id))
        .unwrap();
    assert!(again.is_empty());
    assert_eq!(
        (
            store.events(&workspace.id).unwrap(),
            store.events(&other.id).unwrap()
        ),
        all_events
    );
    assert_eq!(store.terminals(&workspace.id).unwrap(), terminals);
    let states: Vec<(TerminalState, Option<TerminalExitReason>)> = terminals
        .iter()
        .map(|terminal| (terminal.state, terminal.exit_reason))
        .collect();
    assert_eq!(
        states,
        [
            (
                TerminalState::Interrupted,
                Some(TerminalExitReason::DaemonShutdown)
            ),
            (
                TerminalState::Interrupted,
                Some(TerminalExitReason::DaemonRestart)
            ),
            (
                TerminalState::Exited,
                Some(TerminalExitReason::ProcessExited)
            ),
        ]
    );
}

#[test]
fn a_snapshot_lists_terminal_blocks_with_the_other_blocks_in_creation_order() {
    let dir = scratch("terminal-snapshot");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let session = store.create_session(&workspace.id).unwrap().record;
    let earlier = store
        .create_block(&workspace.id, &session.id, sql_config("SELECT 1"))
        .unwrap()
        .record;
    let terminal = create_terminal(&store, &session.id, &new_terminal("htop"), "t").record;
    let tied = store
        .create_block(&workspace.id, &session.id, table_config(1))
        .unwrap()
        .record;
    let later = store
        .create_block(&workspace.id, &session.id, table_config(2))
        .unwrap()
        .record;
    // Place the blocks around the terminal's creation time by hand: one
    // before it, one in the same millisecond, created after it, and one
    // after it.
    let at = terminal.created_at;
    let connection = raw(&dir);
    for (block, created_at) in [(&earlier, at - 1), (&tied, at), (&later, at + 1)] {
        connection
            .execute(
                "UPDATE blocks SET created_at = ?2 WHERE id = ?1",
                rusqlite::params![block.id.as_str(), created_at],
            )
            .unwrap();
    }
    drop(connection);
    let earlier = store.block(&earlier.id).unwrap();
    let tied = store.block(&tied.id).unwrap();
    let later = store.block(&later.id).unwrap();

    let snapshot = store.snapshot(&workspace.id).unwrap();
    assert_eq!(snapshot.seq(), 6);
    assert_eq!(
        snapshot.blocks,
        [
            earlier.clone(),
            terminal.block(),
            tied.clone(),
            later.clone()
        ]
    );
    let block = &snapshot.blocks[1];
    assert_eq!(block.id, terminal.id);
    assert_eq!(block.block_type(), BlockType::Terminal);
    assert_eq!(
        (block.lifecycle, block.version),
        (BlockLifecycle::Running, 1)
    );
    assert_eq!(
        block.config.to_value(),
        json!({
            "command": "htop",
            "args": ["-c", "top"],
            "working_directory": "/home/ada",
            "env_names": ["PATH", "LANG"],
            "scrollback_max_bytes": 4096,
        })
    );
    assert_eq!(
        block.config,
        BlockConfig::Terminal(TerminalBlock {
            command: "htop".to_owned(),
            args: vec!["-c".to_owned(), "top".to_owned()],
            working_directory: "/home/ada".to_owned(),
            env_names: vec!["PATH".to_owned(), "LANG".to_owned()],
            scrollback_max_bytes: 4096,
        })
    );
    // The SQL and Table blocks alone are the workspace's blocks.
    assert_eq!(
        store.blocks(&workspace.id).unwrap(),
        [earlier.clone(), tied.clone(), later.clone()]
    );

    // The snapshot follows the terminal's end.
    let exited = store
        .exit_terminal(&terminal.id, TerminalExitStatus::Code(0), 64)
        .unwrap();
    let snapshot = store.snapshot(&workspace.id).unwrap();
    assert_eq!(snapshot.seq(), exited.event.unwrap().seq);
    assert_eq!(snapshot.blocks[1], exited.record.block());
    assert_eq!(
        (snapshot.blocks[1].lifecycle, snapshot.blocks[1].version),
        (BlockLifecycle::Exited, 2)
    );
}

/// The response the tests store for a keyed Agent block write: its ID, its
/// state and the sequence number of the first event the write recorded.
fn render_agent(committed: &Committed<Agent>) -> Result<String, String> {
    Ok(json!({
        "id": committed.record.id.as_str(),
        "state": committed.record.state.as_str(),
        "seq": committed.events.first().map(|event| event.seq),
    })
    .to_string())
}

/// The response the tests store for a keyed permission request.
fn render_permission(committed: &Committed<AgentPermission>) -> Result<String, String> {
    Ok(json!({
        "id": committed.record.agent.id.as_str(),
        "approval_id": committed.record.approval.as_ref().map(|approval| approval.id.as_str()),
        "seq": committed.events.first().map(|event| event.seq),
    })
    .to_string())
}

/// `text`, not cut.
fn whole(text: &str) -> BoundedText {
    BoundedText::new(text, usize::MAX)
}

/// The principal of a newly minted device.
fn device() -> Principal {
    Principal::Device {
        device_id: DeviceId::mint().unwrap().as_str().to_owned(),
    }
}

/// An Agent block the local owner creates with `message`.
fn new_agent(message: &str) -> NewAgent {
    NewAgent {
        creator: Principal::LocalOwner,
        message: message.to_owned(),
    }
}

/// Records an Agent block with `message` in `session` under `key` and
/// answers what it committed.
fn create_agent(store: &Store, session: &SessionId, message: &str, key: &str) -> Committed<Agent> {
    applied(
        store
            .create_agent_keyed(session, &new_agent(message), key, key, render_agent)
            .unwrap(),
    )
    .0
}

/// A turn that `sender` starts as `start` asks with `message`.
fn turn(start: AgentTurnStart, sender: &Principal, message: &str) -> NewAgentTurn {
    NewAgentTurn {
        start,
        sender: sender.clone(),
        message: message.to_owned(),
    }
}

/// Starts `next` on the Agent block `id` under `key` and answers what it
/// committed.
fn start_turn(store: &Store, id: &BlockId, next: &NewAgentTurn, key: &str) -> Committed<Agent> {
    applied(
        store
            .start_agent_turn_keyed(id, next, key, key, render_agent)
            .unwrap(),
    )
    .0
}

/// A successful turn's result with `text`.
fn success(text: &str) -> AgentTurnResult {
    AgentTurnResult {
        outcome: AgentTurnOutcome::Success,
        text: whole(text),
        duration_ms: Some(1200),
    }
}

/// Every item of the transcript of the Agent block `id`, read page by page.
fn transcript(store: &Store, id: &BlockId) -> Vec<AgentTranscriptItem> {
    let mut items: Vec<AgentTranscriptItem> = Vec::new();
    loop {
        let after = items.last().map_or(0, |item| item.index);
        let page = store.agent_transcript(id, after, 7).unwrap();
        if page.items.is_empty() {
            assert_eq!(after, page.agent.transcript_len);
            return items;
        }
        items.extend(page.items);
    }
}

/// The entries of `items`, in order.
fn entries(items: &[AgentTranscriptItem]) -> Vec<AgentTranscriptEntry> {
    items.iter().map(|item| item.entry.clone()).collect()
}

/// The entries of Claude Code's output the tests append: one of each kind
/// [`Store::append_agent_items`] takes.
fn output_entries() -> Vec<AgentTranscriptEntry> {
    vec![
        AgentTranscriptEntry::AssistantMessage {
            text: whole("I will query the orders table."),
        },
        AgentTranscriptEntry::ToolCall {
            tool_use_id: "toolu_01".to_owned(),
            tool: "mcp__noetaxis__execute_query".to_owned(),
            input: whole("{\"statement\":\"SELECT 1\"}"),
        },
        AgentTranscriptEntry::ToolResult {
            tool_use_id: "toolu_01".to_owned(),
            is_error: false,
            content: BoundedText::new(
                &"r".repeat(MAX_AGENT_TOOL_RESULT_BYTES + 5),
                MAX_AGENT_TOOL_RESULT_BYTES,
            ),
        },
        AgentTranscriptEntry::Progress {
            text: whole("session started"),
        },
        AgentTranscriptEntry::InvalidLine {
            reason: InvalidLineReason::TooLong,
            excerpt: BoundedText {
                text: String::new(),
                truncated: true,
            },
        },
    ]
}

/// The kind and truncated flag of every transcript item of the Agent block
/// `id`, as the table keeps them, by index.
fn stored_items(dir: &Path, id: &BlockId) -> Vec<(i64, String, bool)> {
    raw(dir)
        .prepare(
            "SELECT item_index, kind, truncated FROM agent_transcript_items \
             WHERE block_id = ?1 ORDER BY item_index",
        )
        .unwrap()
        .query_map([id.as_str()], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn an_agent_block_is_created_once_per_key_in_an_open_session_with_its_block_and_first_message() {
    let dir = scratch("agent-create");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let session = store.create_session(&workspace.id).unwrap().record;
    let new = new_agent("Which regions had sales in November?");

    // A failure at the commit leaves neither the block nor its message.
    let before = dump(&dir);
    store
        .set_before_commit(Some(Box::new(|_: &Connection| {
            Err("injected failure".to_owned())
        })))
        .unwrap();
    assert!(matches!(
        store.create_agent_keyed(&session.id, &new, "key-1", "fp-1", render_agent),
        Err(StoreError::RolledBack { .. })
    ));
    store.set_before_commit(None).unwrap();
    assert!(dump(&dir) == before, "a failed creation left a change");

    let (created, response) = applied(
        store
            .create_agent_keyed(&session.id, &new, "key-1", "fp-1", render_agent)
            .unwrap(),
    );
    let record = created.record.clone();
    assert!(record.id.as_str().starts_with("blk_"));
    assert!(ledger(&dir).contains(record.id.as_str()));
    assert_eq!(
        (
            &record.workspace_id,
            &record.session_id,
            &record.creator,
            record.state,
            record.state_reason,
            record.claude_code_session_id.as_deref(),
            record.last_turn.as_ref(),
            record.transcript_len,
            record.version,
        ),
        (
            &workspace.id,
            &session.id,
            &Principal::LocalOwner,
            AgentState::Running,
            None,
            None,
            None,
            1,
            1,
        )
    );
    // The block and its first message, in one transaction.
    assert_eq!(seqs(&created.events), [3, 4]);
    assert_eq!(created.event.as_ref(), created.events.last());
    assert_eq!(
        (
            created.events[0].kind,
            created.events[0].subject_id.as_str()
        ),
        (EventKind::BlockCreated, record.id.as_str())
    );
    assert_eq!(
        created.events[0].payload,
        json!({
            "session_id": session.id.as_str(),
            "block_type": "agent",
            "lifecycle": "running",
            "version": 1,
        })
    );
    assert_eq!(
        (
            created.events[1].kind,
            created.events[1].subject_id.as_str()
        ),
        (EventKind::AgentItemAppended, record.id.as_str())
    );
    let first = AgentTranscriptItem {
        index: 1,
        recorded_at: record.created_at,
        entry: AgentTranscriptEntry::UserMessage {
            sender: Principal::LocalOwner,
            text: whole("Which regions had sales in November?"),
        },
    };
    assert_eq!(
        created.events[1].payload,
        json!({ "item": serde_json::to_value(&first).unwrap() })
    );
    assert_eq!(transcript(&store, &record.id), [first]);
    assert_eq!(store.agent(&record.id).unwrap(), record);
    assert_eq!(
        store.agents(&workspace.id).unwrap(),
        std::slice::from_ref(&record)
    );
    let wire = serde_json::to_value(record.to_wire()).unwrap();
    assert_eq!(
        (
            &wire["state"],
            &wire["state_reason"],
            &wire["transcript_len"]
        ),
        (&json!("running"), &json!(null), &json!(1))
    );

    // Its block is the snapshot's, of type `agent` with an empty
    // configuration, and not one of the SQL and Table blocks.
    let snapshot = store.snapshot(&workspace.id).unwrap();
    assert_eq!(snapshot.seq(), 4);
    assert_eq!(snapshot.blocks, [record.block()]);
    let block = &snapshot.blocks[0];
    assert_eq!(block.block_type(), BlockType::Agent);
    assert_eq!(block.config, BlockConfig::Agent);
    assert_eq!(block.config.to_value(), json!({}));
    assert_eq!(
        (block.lifecycle, block.version),
        (BlockLifecycle::Running, 1)
    );
    assert!(store.blocks(&workspace.id).unwrap().is_empty());
    assert!(matches!(
        store.block(&record.id),
        Err(StoreError::UnknownBlock { .. })
    ));

    // The same key and request records nothing again and answers the same
    // response; another request under the key is refused.
    let events = store.events(&workspace.id).unwrap();
    assert_eq!(
        replayed(
            store
                .create_agent_keyed(&session.id, &new, "key-1", "fp-1", render_agent)
                .unwrap()
        ),
        response
    );
    assert!(matches!(
        store.create_agent_keyed(&session.id, &new, "key-1", "fp-2", render_agent),
        Err(StoreError::IdempotencyKeyReused { .. })
    ));
    assert_eq!(store.events(&workspace.id).unwrap(), events);

    // A block the store does not record is refused, records nothing and
    // stores no key.
    let keys = stored_keys(&dir);
    let before = dump(&dir);
    let refused = [
        new_agent(""),
        new_agent(" \n\t"),
        new_agent(&"m".repeat(MAX_AGENT_MESSAGE_BYTES + 1)),
        NewAgent {
            creator: Principal::Unknown,
            message: "hi".to_owned(),
        },
        NewAgent {
            creator: Principal::Device {
                device_id: "ws_01jfz8m7r1n5c2h3k4p5q6r7s8".to_owned(),
            },
            message: "hi".to_owned(),
        },
    ];
    for (index, invalid) in refused.iter().enumerate() {
        let result = store.create_agent_keyed(
            &session.id,
            invalid,
            &format!("invalid-{index}"),
            "fp",
            render_agent,
        );
        assert!(
            matches!(result, Err(StoreError::InvalidAgent { .. })),
            "{invalid:?}: {result:?}"
        );
    }
    // An Agent block is not created as a block.
    assert!(matches!(
        store.create_block(&workspace.id, &session.id, BlockConfig::Agent),
        Err(StoreError::InvalidAgent { .. })
    ));
    // An unknown or closed session is refused.
    assert!(matches!(
        store.create_agent_keyed(
            &SessionId::mint().unwrap(),
            &new_agent("hi"),
            "unknown-session",
            "fp",
            render_agent
        ),
        Err(StoreError::UnknownSession { .. })
    ));
    assert!(dump(&dir) == before, "a refused creation left a change");
    assert_eq!(stored_keys(&dir), keys);

    // A message at the cap and a device as creator are recorded.
    let longest = "m".repeat(MAX_AGENT_MESSAGE_BYTES);
    let sender = device();
    let by_device = applied(
        store
            .create_agent_keyed(
                &session.id,
                &NewAgent {
                    creator: sender.clone(),
                    message: longest.clone(),
                },
                "key-device",
                "fp",
                render_agent,
            )
            .unwrap(),
    )
    .0
    .record;
    assert_eq!(by_device.creator, sender);
    assert_eq!(
        entries(&transcript(&store, &by_device.id)),
        [AgentTranscriptEntry::UserMessage {
            sender,
            text: whole(&longest),
        }]
    );

    store.close_session(&session.id).unwrap();
    let events = store.events(&workspace.id).unwrap();
    assert!(matches!(
        store.create_agent_keyed(&session.id, &new_agent("hi"), "closed", "fp", render_agent),
        Err(StoreError::SessionClosed { .. })
    ));
    assert_eq!(store.events(&workspace.id).unwrap(), events);

    // An ID that names no Agent block is refused by every read and write.
    let unknown = BlockId::mint().unwrap();
    {
        let refusals = [
            store.agent(&unknown).map(drop),
            store.agent_transcript(&unknown, 0, 10).map(drop),
            store
                .append_agent_items(&unknown, &output_entries())
                .map(drop),
            store.record_agent_session(&unknown, "session").map(drop),
            store
                .finish_agent_turn(&unknown, &success("done"))
                .map(drop),
            store.fail_agent_turn(&unknown).map(drop),
            store
                .interrupt_agent(&unknown, AgentInterruption::DaemonShutdown)
                .map(drop),
            store
                .start_agent_turn_keyed(
                    &unknown,
                    &turn(AgentTurnStart::Message, &Principal::LocalOwner, "hi"),
                    "unknown-turn",
                    "fp",
                    render_agent,
                )
                .map(drop),
        ];
        for refused in refusals {
            assert!(
                matches!(refused, Err(StoreError::UnknownAgent { ref id }) if *id == unknown),
                "{refused:?}"
            );
        }
    }
    assert!(matches!(
        store.agents(&WorkspaceId::mint().unwrap()),
        Err(StoreError::UnknownWorkspace { .. })
    ));

    // The key survives a reopen.
    drop(store);
    let store = Store::open(&dir).unwrap();
    assert_eq!(
        replayed(
            store
                .create_agent_keyed(&session.id, &new, "key-1", "fp-1", render_agent)
                .unwrap()
        ),
        response
    );
    assert_eq!(store.agent(&record.id).unwrap(), record);
}

#[test]
fn every_agent_turn_records_one_event_per_change_and_ends_exactly_once() {
    let dir = scratch("agent-turns");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let session = store.create_session(&workspace.id).unwrap().record;
    let agent = create_agent(&store, &session.id, "How many regions?", "create").record;

    // No item records nothing.
    let none = store.append_agent_items(&agent.id, &[]).unwrap();
    assert_eq!((none.event, none.events.len()), (None, 0));

    // Each item of Claude Code's output is appended with its own event, at
    // the next index, leaving the state and the version.
    let output = output_entries();
    let appended = store.append_agent_items(&agent.id, &output).unwrap();
    assert_eq!(seqs(&appended.events), [5, 6, 7, 8, 9]);
    for (event, item) in appended.events.iter().zip(&appended.record.items) {
        assert_eq!(
            (event.kind, event.subject_id.as_str()),
            (EventKind::AgentItemAppended, agent.id.as_str())
        );
        assert_eq!(
            event.payload,
            json!({ "item": serde_json::to_value(item).unwrap() })
        );
    }
    let indexes: Vec<u64> = appended
        .record
        .items
        .iter()
        .map(|item| item.index)
        .collect();
    assert_eq!(indexes, [2, 3, 4, 5, 6]);
    assert_eq!(entries(&appended.record.items), output);
    let running = appended.record.agent.clone();
    assert_eq!(
        (running.state, running.version, running.transcript_len),
        (AgentState::Running, 1, 6)
    );
    assert_eq!(store.agent(&agent.id).unwrap(), running);
    // The table keeps each item's kind and whether a text of it was cut.
    assert_eq!(
        stored_items(&dir, &agent.id),
        [
            (1, "user_message".to_owned(), false),
            (2, "assistant_message".to_owned(), false),
            (3, "tool_call".to_owned(), false),
            (4, "tool_result".to_owned(), true),
            (5, "progress".to_owned(), false),
            (6, "invalid_line".to_owned(), true),
        ]
    );

    // Entries other writes record, of an unknown kind, or with a text past
    // its cap or a name out of bounds are refused and change nothing.
    let before = dump(&dir);
    let over = |cap: usize| BoundedText {
        text: "x".repeat(cap + 1),
        truncated: true,
    };
    let refused = [
        AgentTranscriptEntry::UserMessage {
            sender: Principal::LocalOwner,
            text: whole("hi"),
        },
        AgentTranscriptEntry::TurnResult(success("done")),
        AgentTranscriptEntry::PermissionRequest {
            tool_use_id: "toolu_02".to_owned(),
            tool: "Bash".to_owned(),
            input: whole("{}"),
            approval_id: None,
        },
        AgentTranscriptEntry::PermissionOutcome {
            tool_use_id: "toolu_02".to_owned(),
            outcome: AgentPermissionOutcome::Allow,
            approval_id: None,
            decided_by: None,
        },
        AgentTranscriptEntry::Unknown,
        AgentTranscriptEntry::AssistantMessage {
            text: over(MAX_AGENT_MESSAGE_BYTES),
        },
        AgentTranscriptEntry::ToolCall {
            tool_use_id: "toolu_02".to_owned(),
            tool: "Bash".to_owned(),
            input: over(MAX_AGENT_TOOL_INPUT_BYTES),
        },
        AgentTranscriptEntry::ToolCall {
            tool_use_id: String::new(),
            tool: "Bash".to_owned(),
            input: whole("{}"),
        },
        AgentTranscriptEntry::ToolCall {
            tool_use_id: "toolu_02".to_owned(),
            tool: "t".repeat(MAX_AGENT_NAME_BYTES + 1),
            input: whole("{}"),
        },
        AgentTranscriptEntry::ToolResult {
            tool_use_id: "toolu_02".to_owned(),
            is_error: true,
            content: over(MAX_AGENT_TOOL_RESULT_BYTES),
        },
        AgentTranscriptEntry::Progress {
            text: over(MAX_AGENT_EXCERPT_BYTES),
        },
        AgentTranscriptEntry::InvalidLine {
            reason: InvalidLineReason::NotJson,
            excerpt: over(MAX_AGENT_EXCERPT_BYTES),
        },
        AgentTranscriptEntry::InvalidLine {
            reason: InvalidLineReason::Unknown("binary".to_owned()),
            excerpt: whole("x"),
        },
    ];
    for entry in refused {
        let valid = output_entries()[0].clone();
        let result = store.append_agent_items(&agent.id, &[valid, entry.clone()]);
        assert!(
            matches!(result, Err(StoreError::InvalidAgent { .. })),
            "{entry:?}: {result:?}"
        );
    }
    assert!(dump(&dir) == before, "a refused item left a change");

    // Texts at their caps are kept whole or flagged as cut.
    let at_caps = store
        .append_agent_items(
            &agent.id,
            &[
                AgentTranscriptEntry::AssistantMessage {
                    text: BoundedText::new(
                        &"a".repeat(MAX_AGENT_MESSAGE_BYTES * 2),
                        MAX_AGENT_MESSAGE_BYTES,
                    ),
                },
                AgentTranscriptEntry::ToolCall {
                    tool_use_id: "i".repeat(MAX_AGENT_NAME_BYTES),
                    tool: "Bash".to_owned(),
                    input: BoundedText::new(
                        &"i".repeat(MAX_AGENT_TOOL_INPUT_BYTES),
                        MAX_AGENT_TOOL_INPUT_BYTES,
                    ),
                },
            ],
        )
        .unwrap();
    let kept = transcript(&store, &agent.id);
    assert_eq!(kept.len(), 8);
    assert_eq!(entries(&kept[6..]), entries(&at_caps.record.items));
    let AgentTranscriptEntry::AssistantMessage { text } = &kept[6].entry else {
        panic!("expected an assistant message, got {:?}", kept[6]);
    };
    assert_eq!(
        (text.text.len(), text.truncated),
        (MAX_AGENT_MESSAGE_BYTES, true)
    );
    assert_eq!(
        stored_items(&dir, &agent.id)[6..],
        [
            (7, "assistant_message".to_owned(), true),
            (8, "tool_call".to_owned(), false),
        ]
    );

    // The session ID Claude Code reported is recorded once.
    let recorded = store.record_agent_session(&agent.id, "6e1f0a2b").unwrap();
    let event = recorded.event.clone().unwrap();
    assert_eq!(
        (event.kind, event.seq, event.payload),
        (
            EventKind::AgentSessionRecorded,
            12,
            json!({"claude_code_session_id": "6e1f0a2b"})
        )
    );
    assert_eq!(
        (
            recorded.record.claude_code_session_id.as_deref(),
            recorded.record.version
        ),
        (Some("6e1f0a2b"), 1)
    );
    let same = store.record_agent_session(&agent.id, "6e1f0a2b").unwrap();
    assert_eq!((same.event, same.record), (None, recorded.record.clone()));
    for invalid in [String::new(), "s".repeat(MAX_AGENT_NAME_BYTES + 1)] {
        assert!(matches!(
            store.record_agent_session(&agent.id, &invalid),
            Err(StoreError::InvalidAgent { .. })
        ));
    }

    // A message or a resume of a running block is refused as busy.
    for start in [AgentTurnStart::Message, AgentTurnStart::Resume] {
        assert!(matches!(
            store.start_agent_turn_keyed(
                &agent.id,
                &turn(start, &Principal::LocalOwner, "more"),
                "busy",
                "fp",
                render_agent,
            ),
            Err(StoreError::AgentBusy { ref id }) if *id == agent.id
        ));
    }

    // The turn ends with its result: the item, then the end, in one
    // transaction.
    let result = success("There are 3 regions.");
    let finished = store.finish_agent_turn(&agent.id, &result).unwrap();
    assert_eq!(seqs(&finished.events), [13, 14]);
    assert_eq!(
        finished.events[0].payload["item"]["entry"],
        serde_json::to_value(AgentTranscriptEntry::TurnResult(result.clone())).unwrap()
    );
    assert_eq!(finished.events[0].payload["item"]["index"], 9);
    let ended = &finished.events[1];
    assert_eq!(ended.kind, EventKind::AgentTurnEnded);
    assert_eq!(
        ended.payload,
        json!({
            "from": "running",
            "state": "idle",
            "state_reason": "turn_completed",
            "result": serde_json::to_value(&result).unwrap(),
            "block_lifecycle": "idle",
            "block_version": 2,
        })
    );
    let idle = finished.record.clone();
    assert_eq!(
        (
            idle.state,
            idle.state_reason,
            idle.last_turn.as_ref(),
            idle.version,
            idle.transcript_len
        ),
        (
            AgentState::Idle,
            Some(AgentStateReason::TurnCompleted),
            Some(&result),
            2,
            9
        )
    );
    assert_eq!(idle.block().lifecycle, BlockLifecycle::Idle);

    // A block that runs no turn refuses every write of a running turn and
    // changes nothing.
    let events = store.events(&workspace.id).unwrap();
    let refusals = [
        store
            .append_agent_items(&agent.id, &output_entries())
            .map(drop),
        store.record_agent_session(&agent.id, "other").map(drop),
        store.finish_agent_turn(&agent.id, &result).map(drop),
        store.fail_agent_turn(&agent.id).map(drop),
        store
            .interrupt_agent(&agent.id, AgentInterruption::DaemonShutdown)
            .map(drop),
    ];
    for refused in refusals {
        assert!(
            matches!(
                refused,
                Err(StoreError::AgentNotRunning { ref id, state: AgentState::Idle }) if *id == agent.id
            ),
            "{refused:?}"
        );
    }
    // An idle block takes a message, not a resume.
    assert!(matches!(
        store.start_agent_turn_keyed(
            &agent.id,
            &turn(AgentTurnStart::Resume, &Principal::LocalOwner, "go on"),
            "resume-idle",
            "fp",
            render_agent,
        ),
        Err(StoreError::AgentNotResumable {
            state: AgentState::Idle,
            has_session: true,
            ..
        })
    ));
    assert_eq!(store.events(&workspace.id).unwrap(), events);
    assert_eq!(store.agent(&agent.id).unwrap(), idle);

    // A device's message starts the next turn: the move, then the message.
    let sender = device();
    let next = turn(AgentTurnStart::Message, &sender, "And by month?");
    let (started, response) = applied(
        store
            .start_agent_turn_keyed(&agent.id, &next, "message-1", "fp", render_agent)
            .unwrap(),
    );
    assert_eq!(seqs(&started.events), [15, 16]);
    assert_eq!(started.events[0].kind, EventKind::AgentTurnStarted);
    assert_eq!(
        started.events[0].payload,
        json!({
            "from": "idle",
            "state": "running",
            "block_lifecycle": "running",
            "block_version": 3,
        })
    );
    assert_eq!(
        started.events[1].payload["item"]["entry"],
        json!({
            "kind": "user_message",
            "sender": serde_json::to_value(&sender).unwrap(),
            "text": {"text": "And by month?", "truncated": false},
        })
    );
    assert_eq!(
        (
            started.record.state,
            started.record.state_reason,
            started.record.last_turn.as_ref(),
            started.record.version,
            started.record.transcript_len,
        ),
        (AgentState::Running, None, Some(&result), 3, 10)
    );
    assert_eq!(
        replayed(
            store
                .start_agent_turn_keyed(&agent.id, &next, "message-1", "fp", render_agent)
                .unwrap()
        ),
        response
    );

    // A turn whose process ended without a result fails, keeping the last
    // turn that had one; a resume of its session starts the next.
    let failed = store.fail_agent_turn(&agent.id).unwrap();
    assert_eq!(failed.events.len(), 1);
    assert_eq!(
        failed.event.as_ref().unwrap().payload,
        json!({
            "from": "running",
            "state": "failed",
            "state_reason": "process_failed",
            "result": null,
            "block_lifecycle": "failed",
            "block_version": 4,
        })
    );
    assert_eq!(
        (
            failed.record.state,
            failed.record.state_reason,
            failed.record.last_turn.as_ref()
        ),
        (
            AgentState::Failed,
            Some(AgentStateReason::ProcessFailed),
            Some(&result)
        )
    );
    let resumed = start_turn(
        &store,
        &agent.id,
        &turn(AgentTurnStart::Resume, &Principal::LocalOwner, "Continue."),
        "resume-1",
    );
    assert_eq!(
        (resumed.record.state, resumed.record.version),
        (AgentState::Running, 5)
    );
    assert_eq!(resumed.events[0].payload["from"], "failed");

    // An error Claude Code reported still ends the turn `idle`; an outcome
    // the store does not know is refused.
    let unknown = AgentTurnResult {
        outcome: AgentTurnOutcome::Unknown("cancelled".to_owned()),
        text: whole("x"),
        duration_ms: None,
    };
    assert!(matches!(
        store.finish_agent_turn(&agent.id, &unknown),
        Err(StoreError::InvalidAgent { .. })
    ));
    let error = AgentTurnResult {
        outcome: AgentTurnOutcome::Error,
        text: whole("Reached the maximum number of turns."),
        duration_ms: None,
    };
    let errored = store.finish_agent_turn(&agent.id, &error).unwrap().record;
    assert_eq!(
        (errored.state, errored.state_reason, errored.last_turn),
        (
            AgentState::Idle,
            Some(AgentStateReason::TurnCompleted),
            Some(error)
        )
    );

    // A block whose first turn failed before Claude Code reported a session
    // cannot be resumed, and takes a message.
    let fresh = create_agent(&store, &session.id, "Hello", "fresh").record;
    store.fail_agent_turn(&fresh.id).unwrap();
    assert!(matches!(
        store.start_agent_turn_keyed(
            &fresh.id,
            &turn(AgentTurnStart::Resume, &Principal::LocalOwner, "again"),
            "resume-fresh",
            "fp",
            render_agent,
        ),
        Err(StoreError::AgentNotResumable {
            state: AgentState::Failed,
            has_session: false,
            ..
        })
    ));
    start_turn(
        &store,
        &fresh.id,
        &turn(AgentTurnStart::Message, &Principal::LocalOwner, "again"),
        "message-fresh",
    );

    // One event per change, with the next sequence number each, and the
    // transcript holds every item in order.
    let events = store.events(&workspace.id).unwrap();
    assert_eq!(seqs(&events), one_to(events.len()));
    let turns: Vec<EventKind> = events
        .iter()
        .filter(|event| event.subject_id == agent.id.as_str())
        .map(|event| event.kind)
        .filter(|kind| *kind != EventKind::AgentItemAppended)
        .collect();
    assert_eq!(
        turns,
        [
            EventKind::BlockCreated,
            EventKind::AgentSessionRecorded,
            EventKind::AgentTurnEnded,
            EventKind::AgentTurnStarted,
            EventKind::AgentTurnEnded,
            EventKind::AgentTurnStarted,
            EventKind::AgentTurnEnded,
        ]
    );
    let items = transcript(&store, &agent.id);
    let appended: Vec<serde_json::Value> = events
        .iter()
        .filter(|event| {
            event.subject_id == agent.id.as_str() && event.kind == EventKind::AgentItemAppended
        })
        .map(|event| event.payload["item"].clone())
        .collect();
    assert_eq!(
        appended,
        items
            .iter()
            .map(|item| serde_json::to_value(item).unwrap())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        items.iter().map(|item| item.index).collect::<Vec<_>>(),
        (1..=12).collect::<Vec<u64>>()
    );
}

#[test]
fn a_running_agent_block_is_interrupted_exactly_once_and_keeps_its_transcript() {
    let dir = scratch("agent-interrupt");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let session = store.create_session(&workspace.id).unwrap().record;
    let other = store.create_workspace("other").unwrap().record;
    let other_session = store.create_session(&other.id).unwrap().record;
    let stopped = create_agent(&store, &session.id, "a", "a").record;
    let left = create_agent(&store, &session.id, "b", "b").record;
    let ended = create_agent(&store, &session.id, "c", "c").record;
    let elsewhere = create_agent(&store, &other_session.id, "d", "d").record;
    store
        .append_agent_items(&left.id, &output_entries())
        .unwrap();
    store
        .record_agent_session(&left.id, "left-session")
        .unwrap();
    store
        .finish_agent_turn(&ended.id, &success("done"))
        .unwrap();

    // A graceful stop records its reason with one event.
    let shutdown = store
        .interrupt_agent(&stopped.id, AgentInterruption::DaemonShutdown)
        .unwrap();
    assert_eq!(shutdown.events.len(), 1);
    let event = shutdown.event.unwrap();
    assert_eq!(event.kind, EventKind::AgentInterrupted);
    assert_eq!(
        event.payload,
        json!({
            "from": "running",
            "state": "interrupted",
            "state_reason": "daemon_shutdown",
            "block_lifecycle": "interrupted",
            "block_version": 2,
        })
    );
    assert_eq!(
        (shutdown.record.state, shutdown.record.state_reason),
        (
            AgentState::Interrupted,
            Some(AgentStateReason::DaemonShutdown)
        )
    );
    assert_eq!(
        shutdown.record.block().lifecycle,
        BlockLifecycle::Interrupted
    );
    assert!(matches!(
        store.interrupt_agent(&stopped.id, AgentInterruption::DaemonRestart),
        Err(StoreError::AgentNotRunning {
            state: AgentState::Interrupted,
            ..
        })
    ));

    // A restart interrupts every block still running, in every workspace,
    // with one event each, and keeps each transcript as it was.
    let left_before = transcript(&store, &left.id);
    assert_eq!(left_before.len(), 6);
    drop(store);
    let store = Store::open(&dir).unwrap();
    let before = store.events(&workspace.id).unwrap();
    let interrupted = store.interrupt_running_agents().unwrap();
    let ids: Vec<&BlockId> = interrupted
        .iter()
        .map(|committed| &committed.record.id)
        .collect();
    assert_eq!(ids, [&left.id, &elsewhere.id]);
    for committed in &interrupted {
        assert_eq!(committed.events.len(), 1);
        assert_eq!(
            (committed.record.state, committed.record.state_reason),
            (
                AgentState::Interrupted,
                Some(AgentStateReason::DaemonRestart)
            )
        );
        assert_eq!(
            committed.event.as_ref().unwrap().payload,
            json!({
                "from": "running",
                "state": "interrupted",
                "state_reason": "daemon_restart",
                "block_lifecycle": "interrupted",
                "block_version": 2,
            })
        );
    }
    let after = store.events(&workspace.id).unwrap();
    assert_eq!(after.len(), before.len() + 1);
    let last = after.last().unwrap();
    assert_eq!(
        (last.kind, last.subject_id.as_str()),
        (EventKind::AgentInterrupted, left.id.as_str())
    );
    assert_eq!(
        store.events(&other.id).unwrap().last().unwrap().kind,
        EventKind::AgentInterrupted
    );
    assert_eq!(transcript(&store, &left.id), left_before);
    let kept = store.agent(&left.id).unwrap();
    assert_eq!(
        (kept.claude_code_session_id.as_deref(), kept.transcript_len),
        (Some("left-session"), 6)
    );

    // A second call finds nothing to interrupt and changes nothing.
    let all = dump(&dir);
    assert!(store.interrupt_running_agents().unwrap().is_empty());
    assert!(dump(&dir) == all, "a second recovery left a change");
    let states: Vec<(AgentState, Option<AgentStateReason>)> = store
        .agents(&workspace.id)
        .unwrap()
        .iter()
        .map(|agent| (agent.state, agent.state_reason))
        .collect();
    assert_eq!(
        states,
        [
            (
                AgentState::Interrupted,
                Some(AgentStateReason::DaemonShutdown)
            ),
            (
                AgentState::Interrupted,
                Some(AgentStateReason::DaemonRestart)
            ),
            (AgentState::Idle, Some(AgentStateReason::TurnCompleted)),
        ]
    );

    // Only an explicit resume or message starts a turn again.
    let resumed = start_turn(
        &store,
        &left.id,
        &turn(AgentTurnStart::Resume, &Principal::LocalOwner, "Continue."),
        "resume-left",
    );
    assert_eq!(resumed.record.state, AgentState::Running);
    assert_eq!(resumed.events[0].payload["from"], "interrupted");
    let message = start_turn(
        &store,
        &stopped.id,
        &turn(AgentTurnStart::Message, &Principal::LocalOwner, "again"),
        "message-stopped",
    );
    assert_eq!(message.record.state, AgentState::Running);
}

#[test]
fn an_agent_transcript_is_read_by_bounded_pages_after_an_index() {
    let dir = scratch("agent-transcript-pages");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let session = store.create_session(&workspace.id).unwrap().record;
    let agent = create_agent(&store, &session.id, "count", "create").record;
    let notes: Vec<AgentTranscriptEntry> = (0..520)
        .map(|note| AgentTranscriptEntry::Progress {
            text: whole(&format!("note {note}")),
        })
        .collect();
    store.append_agent_items(&agent.id, &notes).unwrap();
    let total = 521_u64;
    let indexes = |after: u64, limit: u64| {
        let page = store.agent_transcript(&agent.id, after, limit).unwrap();
        assert_eq!(page.after, after);
        assert_eq!(page.agent.transcript_len, total);
        page.items.iter().map(|item| item.index).collect::<Vec<_>>()
    };
    assert_eq!(indexes(0, 3), [1, 2, 3]);
    assert_eq!(indexes(100, 2), [101, 102]);
    // A limit above the most items of a page is lowered to it.
    assert_eq!(
        indexes(0, 10_000),
        (1..=MAX_TRANSCRIPT_PAGE_ITEMS).collect::<Vec<_>>()
    );
    assert_eq!(indexes(500, 500), (501..=total).collect::<Vec<_>>());
    for (after, limit) in [(total, 10), (10_000, 10), (0, 0)] {
        assert!(indexes(after, limit).is_empty(), "{after} {limit}");
    }
    // The pages hold the items as they were appended.
    let items = transcript(&store, &agent.id);
    assert_eq!(items.len(), 521);
    assert_eq!(entries(&items[1..]), notes);
}

#[test]
fn a_tool_permission_is_recorded_with_its_approval_or_with_the_policy_outcome() {
    let dir = scratch("agent-permission");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let session = store.create_session(&workspace.id).unwrap().record;
    let agent = create_agent(&store, &session.id, "list the files", "create").record;
    let requester = json!({
        "kind": "agent",
        "principal": {"type": "local_owner"},
        "workspace_id": workspace.id.as_str(),
        "session_id": session.id.as_str(),
        "client": null,
    });
    let permission =
        |tool_use_id: &str, tool: &str, decision: AgentPermissionDecision| NewAgentPermission {
            tool_use_id: tool_use_id.to_owned(),
            tool: tool.to_owned(),
            input: whole("{\"command\":\"ls\"}"),
            decision,
        };
    let ask = |new: &NewAgentPermission, key: &str| {
        applied(
            store
                .request_agent_permission_keyed(&agent.id, new, key, key, render_permission)
                .unwrap(),
        )
    };

    // A tool the policy decides by itself records the request and its
    // outcome, without an approval.
    let (allowed, _) = ask(
        &permission("toolu_1", "Read", AgentPermissionDecision::Allow),
        "allow",
    );
    let (denied, _) = ask(
        &permission("toolu_2", "Write", AgentPermissionDecision::Deny),
        "deny",
    );
    for (committed, tool_use_id, tool, outcome) in [
        (&allowed, "toolu_1", "Read", AgentPermissionOutcome::Allow),
        (&denied, "toolu_2", "Write", AgentPermissionOutcome::Deny),
    ] {
        assert_eq!(committed.record.approval, None);
        assert_eq!(
            committed
                .events
                .iter()
                .map(|event| event.kind)
                .collect::<Vec<_>>(),
            [EventKind::AgentItemAppended, EventKind::AgentItemAppended]
        );
        assert_eq!(
            entries(&committed.record.items),
            [
                AgentTranscriptEntry::PermissionRequest {
                    tool_use_id: tool_use_id.to_owned(),
                    tool: tool.to_owned(),
                    input: whole("{\"command\":\"ls\"}"),
                    approval_id: None,
                },
                AgentTranscriptEntry::PermissionOutcome {
                    tool_use_id: tool_use_id.to_owned(),
                    outcome,
                    approval_id: None,
                    decided_by: None,
                },
            ]
        );
    }
    assert!(store.approvals(&workspace.id, false).unwrap().is_empty());

    // A tool that needs an approval requests one that belongs to the block,
    // and records the request that names it, in one transaction.
    let needs = |tool_use_id: &str| {
        permission(
            tool_use_id,
            "Bash",
            AgentPermissionDecision::NeedsApproval {
                requester: requester.clone(),
                timeout_ms: 300_000,
            },
        )
    };
    let before = dump(&dir);
    store
        .set_before_commit(Some(Box::new(|_: &Connection| {
            Err("injected failure".to_owned())
        })))
        .unwrap();
    assert!(matches!(
        store.request_agent_permission_keyed(
            &agent.id,
            &needs("toolu_3"),
            "bash",
            "bash",
            render_permission
        ),
        Err(StoreError::RolledBack { .. })
    ));
    store.set_before_commit(None).unwrap();
    assert!(
        dump(&dir) == before,
        "a failed permission request left a change"
    );
    let (asked, response) = ask(&needs("toolu_3"), "bash");
    let approval = asked.record.approval.clone().unwrap();
    assert_eq!(
        asked
            .events
            .iter()
            .map(|event| (event.kind, event.subject_id.clone()))
            .collect::<Vec<_>>(),
        [
            (EventKind::ApprovalRequested, approval.id.to_string()),
            (EventKind::AgentItemAppended, agent.id.to_string()),
        ]
    );
    assert_eq!(
        (
            &approval.workspace_id,
            &approval.session_id,
            approval.block_id.as_ref(),
            approval.state,
            approval.action_kind.as_str(),
        ),
        (
            &workspace.id,
            &session.id,
            Some(&agent.id),
            ApprovalState::Pending,
            "claude_code_tool",
        )
    );
    assert_eq!(
        approval.action,
        json!({
            "kind": "claude_code_tool",
            "tool": "Bash",
            "input": {"text": "{\"command\":\"ls\"}", "truncated": false},
            "block_id": agent.id.as_str(),
        })
    );
    let wire: noetaxis_protocol::Approval = serde_json::from_value(approval.to_value()).unwrap();
    assert_eq!(
        wire.action,
        noetaxis_protocol::ApprovalAction::ClaudeCodeTool {
            tool: "Bash".to_owned(),
            input: whole("{\"command\":\"ls\"}"),
            block_id: agent.id.as_str().to_owned(),
        }
    );
    assert_eq!(wire.block_id.as_deref(), Some(agent.id.as_str()));
    assert_eq!(
        entries(&asked.record.items),
        [AgentTranscriptEntry::PermissionRequest {
            tool_use_id: "toolu_3".to_owned(),
            tool: "Bash".to_owned(),
            input: whole("{\"command\":\"ls\"}"),
            approval_id: Some(approval.id.as_str().to_owned()),
        }]
    );
    assert_eq!(
        store.approvals(&workspace.id, true).unwrap(),
        std::slice::from_ref(&approval)
    );

    // A retry of the key records no second approval; the key with another
    // request is refused.
    let after = dump(&dir);
    assert_eq!(
        replayed(
            store
                .request_agent_permission_keyed(
                    &agent.id,
                    &needs("toolu_3"),
                    "bash",
                    "bash",
                    render_permission
                )
                .unwrap()
        ),
        response
    );
    assert!(matches!(
        store.request_agent_permission_keyed(
            &agent.id,
            &needs("toolu_3"),
            "bash",
            "another",
            render_permission
        ),
        Err(StoreError::IdempotencyKeyReused { .. })
    ));
    assert!(dump(&dir) == after, "a replay left a change");

    // A request the store does not record is refused and changes nothing.
    let refused = [
        permission("", "Bash", AgentPermissionDecision::Allow),
        permission("toolu_9", "", AgentPermissionDecision::Allow),
        NewAgentPermission {
            input: BoundedText {
                text: "i".repeat(MAX_AGENT_TOOL_INPUT_BYTES + 1),
                truncated: true,
            },
            ..permission("toolu_9", "Bash", AgentPermissionDecision::Allow)
        },
        permission(
            "toolu_9",
            "Bash",
            AgentPermissionDecision::NeedsApproval {
                requester: requester.clone(),
                timeout_ms: 0,
            },
        ),
    ];
    for (index, new) in refused.iter().enumerate() {
        let result = store.request_agent_permission_keyed(
            &agent.id,
            new,
            &format!("refused-{index}"),
            "fp",
            render_permission,
        );
        assert!(
            matches!(result, Err(StoreError::InvalidAgent { .. })),
            "{new:?}: {result:?}"
        );
    }
    assert!(dump(&dir) == after, "a refused request left a change");

    // The outcome waits for the decision, and is recorded once, with its
    // decider.
    let unchanged = store.record_agent_permission_outcome(&approval.id).unwrap();
    assert_eq!((unchanged.event, unchanged.record.items.len()), (None, 0));
    let decider = DeviceId::mint().unwrap();
    settled(
        store
            .settle_approval(
                &approval.id,
                Settlement::Approved,
                &ApprovalDecider::Device {
                    device_id: decider.clone(),
                },
                approval.requested_at + 1,
            )
            .unwrap(),
    );
    let outcome = store.record_agent_permission_outcome(&approval.id).unwrap();
    assert_eq!(outcome.events.len(), 1);
    assert_eq!(
        entries(&outcome.record.items),
        [AgentTranscriptEntry::PermissionOutcome {
            tool_use_id: "toolu_3".to_owned(),
            outcome: AgentPermissionOutcome::Allow,
            approval_id: Some(approval.id.as_str().to_owned()),
            decided_by: Some(noetaxis_protocol::ApprovalDecider::Device {
                device_id: decider.as_str().to_owned(),
            }),
        }]
    );
    let again = store.record_agent_permission_outcome(&approval.id).unwrap();
    assert_eq!((again.event, again.record.items.len()), (None, 0));

    // A request that waits while the turn ends is still answered: its
    // timeout's denial is recorded after the turn.
    let (waiting, _) = ask(&needs("toolu_4"), "bash-2");
    let waiting = waiting.record.approval.unwrap();
    store
        .finish_agent_turn(&agent.id, &success("done"))
        .unwrap();
    assert!(matches!(
        store.request_agent_permission_keyed(
            &agent.id,
            &needs("toolu_5"),
            "bash-3",
            "bash-3",
            render_permission
        ),
        Err(StoreError::AgentNotRunning { .. })
    ));
    settled(
        store
            .settle_approval(
                &waiting.id,
                Settlement::Denied,
                &ApprovalDecider::Timeout,
                waiting.expires_at,
            )
            .unwrap(),
    );
    let denial = store.record_agent_permission_outcome(&waiting.id).unwrap();
    assert_eq!(
        entries(&denial.record.items),
        [AgentTranscriptEntry::PermissionOutcome {
            tool_use_id: "toolu_4".to_owned(),
            outcome: AgentPermissionOutcome::Deny,
            approval_id: Some(waiting.id.as_str().to_owned()),
            decided_by: Some(noetaxis_protocol::ApprovalDecider::Timeout),
        }]
    );
    assert_eq!(denial.record.agent.state, AgentState::Idle);

    // An approval of another kind, or no approval, has no outcome to record.
    let semantic = request(&store, &session.id, &correction(300_000), "correction");
    assert!(matches!(
        store.record_agent_permission_outcome(&semantic.record.id),
        Err(StoreError::InvalidAgent { .. })
    ));
    assert!(matches!(
        store.record_agent_permission_outcome(&ApprovalId::mint().unwrap()),
        Err(StoreError::UnknownApproval { .. })
    ));

    // An approval may name an Agent block of its workspace, not one of
    // another workspace.
    let on_agent = request(
        &store,
        &session.id,
        &NewApproval {
            block_id: Some(agent.id.clone()),
            ..correction(300_000)
        },
        "on-agent",
    );
    assert_eq!(on_agent.record.block_id.as_ref(), Some(&agent.id));
    let other = store.create_workspace("other").unwrap().record;
    let other_session = store.create_session(&other.id).unwrap().record;
    let foreign = create_agent(&store, &other_session.id, "elsewhere", "foreign").record;
    assert!(matches!(
        store.request_approval_keyed(
            &session.id,
            &NewApproval {
                block_id: Some(foreign.id.clone()),
                ..correction(300_000)
            },
            "on-foreign",
            "fp",
            render_approval,
        ),
        Err(StoreError::UnknownBlock { id }) if id == foreign.id
    ));

    // The transcript holds every request and outcome in order.
    let kinds: Vec<String> = stored_items(&dir, &agent.id)
        .into_iter()
        .map(|(_, kind, _)| kind)
        .collect();
    assert_eq!(
        kinds,
        [
            "user_message",
            "permission_request",
            "permission_outcome",
            "permission_request",
            "permission_outcome",
            "permission_request",
            "permission_outcome",
            "permission_request",
            "turn_result",
            "permission_outcome",
        ]
    );
}

#[test]
fn an_agent_query_names_the_agent_block_it_came_from_in_its_query_and_artifact() {
    let dir = scratch("agent-query-origin");
    let setup = query_setup(&dir);
    let store = &setup.store;
    let attribution = json!({"kind": "agent", "principal": {"type": "local_owner"}});
    let agent = create_agent(store, &setup.session.id, "query", "agent").record;
    let queue = |origin: Option<&BlockId>, key: &str| {
        store.queue_agent_query_keyed(
            &setup.session.id,
            NewAgentQuery {
                sql: sql_on(&setup.source.id, "SELECT id FROM users"),
                route: Some(Engine::Sqlite),
                attribution: attribution.clone(),
                origin_block_id: origin.cloned(),
            },
            key,
            key,
            render_agent_query,
        )
    };

    // An origin that is not an Agent block of the query's session is
    // refused and records nothing.
    let other_session = store.create_session(&setup.workspace.id).unwrap().record;
    let elsewhere = create_agent(store, &other_session.id, "elsewhere", "elsewhere").record;
    let before = dump(&dir);
    for (origin, key) in [
        (BlockId::mint().unwrap(), "unknown"),
        (setup.block.id.clone(), "sql-block"),
        (elsewhere.id.clone(), "other-session"),
    ] {
        assert!(
            matches!(
                queue(Some(&origin), key),
                Err(StoreError::UnknownAgent { ref id }) if *id == origin
            ),
            "{key}"
        );
    }
    assert!(dump(&dir) == before, "a refused origin left a change");

    // The query keeps its origin, and its artifact and the artifact's event
    // name it.
    let query = applied(queue(Some(&agent.id), "origin").unwrap())
        .0
        .record
        .query;
    assert_eq!(query.origin_block_id.as_ref(), Some(&agent.id));
    assert_eq!(store.query(&query.id).unwrap(), query);
    store
        .transition_query(&query.id, ExecutionState::Running, None)
        .unwrap();
    let completed = store
        .complete_query(&query.id, new_artifact(&query.id, 100), None)
        .unwrap();
    let artifact = &completed.record.artifact;
    assert_eq!(artifact.origin_block_id.as_ref(), Some(&agent.id));
    assert_eq!(store.artifact(&artifact.id).unwrap(), *artifact);
    assert_eq!(
        completed.events[1].payload["origin_block_id"],
        agent.id.as_str()
    );
    let backup = dir.join("backup.sqlite3");
    store.backup(&backup).unwrap();
    assert_eq!(
        Store::recorded_artifacts(&backup).unwrap(),
        std::slice::from_ref(artifact)
    );

    // An agent query made outside any Agent block names none, and its
    // artifact's event has no origin.
    let plain = applied(queue(None, "plain").unwrap()).0.record.query;
    assert_eq!(plain.origin_block_id, None);
    store
        .transition_query(&plain.id, ExecutionState::Running, None)
        .unwrap();
    let completed = store
        .complete_query(&plain.id, new_artifact(&plain.id, 100), None)
        .unwrap();
    assert_eq!(completed.record.artifact.origin_block_id, None);
    assert!(completed.events[1].payload.get("origin_block_id").is_none());
    let unattributed = query_in(store, &setup.block.id, ExecutionState::Completed);
    assert_eq!(unattributed.origin_block_id, None);
}
