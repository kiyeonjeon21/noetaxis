//! The WAL validation tests of the workspace store, cited by name in the
//! store ADR:
//!
//! - `a_long_reader_keeps_its_snapshot_while_a_burst_of_event_commits_proceeds`:
//!   a reader holding a read transaction sees one consistent snapshot while a
//!   burst of event commits runs, and no commit waits for it;
//! - `the_wal_stays_within_its_bound_after_a_long_burst_with_an_intermittent_reader`:
//!   after a long burst of commits with a reader taking snapshots
//!   meanwhile, the WAL file is at most [`WAL_SIZE_BOUND_BYTES`];
//! - `abandoned_and_failed_transactions_leave_the_last_committed_state`: a
//!   write failed before its commit, a write abandoned by a panicking thread
//!   and a transaction abandoned by a closed connection all leave exactly the
//!   last committed state;
//! - `a_backup_taken_under_concurrent_writes_restores_in_a_fresh_state_directory`:
//!   a backup taken while another thread commits opens as a store in a fresh
//!   state directory with the committed workspaces, sessions and events.
//!
//! Readers and abandoned transactions use their own `rusqlite` connections.
//! Every path a test creates lives in its own directory under
//! `CARGO_TARGET_TMPDIR`.

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use noetaxis_daemon::id::WorkspaceId;
use noetaxis_daemon::store::{
    BUSY_TIMEOUT, DATABASE_FILE, Event, Session, Store, StoreError, WAL_SIZE_BOUND_BYTES,
    WAL_TRUNCATE_THRESHOLD_BYTES, Workspace,
};
use rusqlite::{Connection, DropBehavior, OpenFlags, TransactionBehavior};

/// A fresh directory for one test, under the target tmp dir; it does not
/// exist yet.
fn scratch(test: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("noetaxis-daemon-store-wal")
        .join(test);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(dir.parent().unwrap()).unwrap();
    dir
}

fn wal_size(dir: &Path) -> u64 {
    fs::metadata(dir.join(format!("{DATABASE_FILE}-wal"))).map_or(0, |metadata| metadata.len())
}

fn read_only(dir: &Path) -> Connection {
    Connection::open_with_flags(dir.join(DATABASE_FILE), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

/// The event count and the `last_seq` of `workspace` as `connection` sees
/// them.
fn snapshot(connection: &Connection, workspace: &WorkspaceId) -> (i64, i64) {
    let events = connection
        .query_row(
            "SELECT count(*) FROM events WHERE workspace_id = ?1",
            [workspace.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    let last_seq = connection
        .query_row(
            "SELECT last_seq FROM workspaces WHERE id = ?1",
            [workspace.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    (events, last_seq)
}

/// One event commit: a rename to a name no earlier write used.
fn commit_event(store: &Store, workspace: &WorkspaceId, write: usize) {
    let committed = store
        .rename_workspace(workspace, &format!("name {write}"))
        .unwrap();
    assert!(committed.event.is_some());
}

/// Everything the store holds, per workspace.
type State = Vec<(Workspace, Vec<Session>, Vec<Event>)>;

fn state(store: &Store) -> State {
    store
        .workspaces()
        .unwrap()
        .into_iter()
        .map(|workspace| {
            let sessions = store.sessions(&workspace.id).unwrap();
            let events = store.events(&workspace.id).unwrap();
            (workspace, sessions, events)
        })
        .collect()
}

#[test]
fn a_long_reader_keeps_its_snapshot_while_a_burst_of_event_commits_proceeds() {
    let dir = scratch("long-reader");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record.id;
    commit_event(&store, &workspace, 0);

    // A deferred read transaction takes its snapshot at its first read.
    let mut reader = read_only(&dir);
    let transaction = reader
        .transaction_with_behavior(TransactionBehavior::Deferred)
        .unwrap();
    let before = snapshot(&transaction, &workspace);
    assert_eq!(before, (2, 2));

    // Enough commits that the WAL passes the truncate threshold while the
    // reader holds it, so the truncating checkpoint meets the reader too.
    let burst = 600;
    let mut slowest = Duration::ZERO;
    for write in 1..=burst {
        let started = Instant::now();
        commit_event(&store, &workspace, write);
        slowest = slowest.max(started.elapsed());
    }
    assert!(
        wal_size(&dir) > WAL_TRUNCATE_THRESHOLD_BYTES,
        "the burst left a WAL of {} bytes, not past the threshold",
        wal_size(&dir)
    );
    // No commit waited for the reader: waiting would have taken the busy
    // timeout, and every commit is far shorter.
    assert!(
        slowest < BUSY_TIMEOUT,
        "a commit took {slowest:?}, as long as the busy timeout"
    );
    // Every commit is visible to the store meanwhile.
    let burst_events = i64::try_from(burst).unwrap();
    assert_eq!(
        store.events(&workspace).unwrap().len(),
        usize::try_from(2 + burst_events).unwrap()
    );

    // The reader still sees its snapshot, unchanged by the burst.
    assert_eq!(snapshot(&transaction, &workspace), before);
    transaction.finish().unwrap();
    // A new read sees the whole burst.
    assert_eq!(
        snapshot(&reader, &workspace),
        (2 + burst_events, 2 + burst_events)
    );
}

#[test]
fn the_wal_stays_within_its_bound_after_a_long_burst_with_an_intermittent_reader() {
    let dir = scratch("wal-bound");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record.id;

    let stop = AtomicBool::new(false);
    let reads = AtomicUsize::new(0);
    let burst = 3_000;
    let mut largest = 0;
    thread::scope(|scope| {
        scope.spawn(|| {
            let mut reader = read_only(&dir);
            let mut last = (0, 0);
            while !stop.load(Ordering::Relaxed) {
                // Each snapshot is consistent and never goes back.
                let transaction = reader.transaction().unwrap();
                let first = snapshot(&transaction, &workspace);
                thread::yield_now();
                assert_eq!(snapshot(&transaction, &workspace), first);
                transaction.finish().unwrap();
                assert!(first >= last, "{first:?} after {last:?}");
                last = first;
                reads.fetch_add(1, Ordering::Relaxed);
            }
        });
        for write in 0..burst {
            commit_event(&store, &workspace, write);
            largest = largest.max(wal_size(&dir));
        }
        stop.store(true, Ordering::Relaxed);
    });
    assert!(reads.load(Ordering::Relaxed) > 0, "the reader never read");

    // The burst goes on after the reader is gone; the bound is stated for
    // writes made while no reader holds an old snapshot.
    for write in burst..burst + 10 {
        commit_event(&store, &workspace, write);
    }
    let size = wal_size(&dir);
    assert!(
        size <= WAL_SIZE_BOUND_BYTES,
        "the WAL is {size} bytes after the burst, over the bound of \
         {WAL_SIZE_BOUND_BYTES} (largest during the burst: {largest})"
    );
    assert_eq!(
        store.events(&workspace).unwrap().len(),
        1 + burst + 10,
        "every commit of the burst is there"
    );
}

#[test]
fn abandoned_and_failed_transactions_leave_the_last_committed_state() {
    let dir = scratch("interrupted");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record;
    let session = store.create_session(&workspace.id).unwrap().record;
    store.create_session(&workspace.id).unwrap();
    let committed = state(&store);

    // A write that fails before its commit, after its event.
    store
        .set_before_commit(Some(Box::new(|_: &Connection| Err("failed".to_owned()))))
        .unwrap();
    assert!(matches!(
        store.close_session(&session.id),
        Err(StoreError::RolledBack { .. })
    ));
    store.set_before_commit(None).unwrap();
    assert_eq!(state(&store), committed);

    // A write abandoned halfway: the writing thread panics inside the
    // transaction, after its event, so it never commits.
    store
        .set_before_commit(Some(Box::new(|_: &Connection| {
            panic!("the writer stops inside its transaction")
        })))
        .unwrap();
    let abandoned =
        thread::scope(|scope| scope.spawn(|| store.create_session(&workspace.id)).join());
    assert!(abandoned.is_err(), "the writing thread did not stop");
    // That store's connections are now unusable, and say so.
    assert!(matches!(
        store.create_workspace("after"),
        Err(StoreError::Poisoned { .. })
    ));
    drop(store);
    let store = Store::open(&dir).unwrap();
    assert_eq!(state(&store), committed);

    // A transaction abandoned by its connection: written, never committed,
    // and the connection closed.
    let mut connection = Connection::open(dir.join(DATABASE_FILE)).unwrap();
    let mut transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    transaction
        .execute(
            "UPDATE workspaces SET name = 'abandoned', last_seq = last_seq + 1 WHERE id = ?1",
            [workspace.id.as_str()],
        )
        .unwrap();
    transaction
        .execute(
            "UPDATE sessions SET state = 'closed', closed_at = 1 WHERE id = ?1",
            [session.id.as_str()],
        )
        .unwrap();
    // Neither committed nor rolled back: the connection closes with the
    // transaction still open.
    transaction.set_drop_behavior(DropBehavior::Ignore);
    drop(transaction);
    drop(connection);
    assert_eq!(state(&store), committed);
    drop(store);
    let store = Store::open(&dir).unwrap();
    assert_eq!(state(&store), committed);

    // The store goes on from there: the next event takes the next number.
    let last_seq = store.workspace(&workspace.id).unwrap().last_seq;
    let closed = store.close_session(&session.id).unwrap();
    assert_eq!(closed.event.unwrap().seq, last_seq + 1);
}

#[test]
fn a_backup_taken_under_concurrent_writes_restores_in_a_fresh_state_directory() {
    let root = scratch("backup");
    let dir = root.join("state");
    let destination = root.join("store-backup.sqlite3");
    let store = Store::open(&dir).unwrap();
    let workspaces = [
        store.create_workspace("a").unwrap().record.id,
        store.create_workspace("b").unwrap().record.id,
    ];

    let stop = AtomicBool::new(false);
    let (written, writes) = mpsc::channel();
    let (before, after) = thread::scope(|scope| {
        let writer = scope.spawn(|| {
            let mut write = 0;
            while !stop.load(Ordering::Relaxed) {
                let workspace = &workspaces[write % 2];
                if write % 4 == 0 {
                    commit_event(&store, workspace, write);
                } else {
                    store.create_session(workspace).unwrap();
                }
                write += 1;
                written.send(write).unwrap();
            }
        });
        // Back up once the writer is well under way, while it keeps writing.
        while writes.recv().unwrap() < 200 {}
        let before = state(&store);
        store.backup(&destination).unwrap();
        let after = state(&store);
        // The writer was still going after the backup.
        let at_backup = writes.try_iter().last().unwrap_or(0);
        while writes.recv().unwrap() < at_backup + 50 {}
        stop.store(true, Ordering::Relaxed);
        writer.join().unwrap();
        (before, after)
    });
    let last = state(&store);
    assert_eq!(
        fs::metadata(&destination).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // Restore: the copy is the store database of a fresh state directory.
    let fresh = root.join("restored");
    fs::create_dir_all(&fresh).unwrap();
    fs::copy(&destination, fresh.join(DATABASE_FILE)).unwrap();
    let restored_store = Store::open(&fresh).unwrap();
    let restored = state(&restored_store);
    assert_eq!(restored.len(), workspaces.len());
    for (index, (workspace, sessions, events)) in restored.iter().enumerate() {
        let (before_workspace, before_sessions, before_events) = &before[index];
        let (_, after_sessions, after_events) = &after[index];
        let (_, _, last_events) = &last[index];
        assert_eq!(workspace.id, before_workspace.id);
        // Every event committed before the backup began is there, with its
        // ID and sequence number, then at most those committed while it ran:
        // the copy is a prefix of the store's sequence.
        assert!(events.len() >= before_events.len());
        assert!(events.len() <= after_events.len());
        assert_eq!(events[..before_events.len()], before_events[..]);
        assert_eq!(events[..], last_events[..events.len()]);
        assert_eq!(
            workspace.last_seq,
            u64::try_from(events.len()).unwrap(),
            "{}",
            workspace.id
        );
        // Likewise every session.
        let sessions: HashSet<_> = sessions.iter().map(|session| &session.id).collect();
        for session in before_sessions {
            assert!(sessions.contains(&session.id), "{}", session.id);
        }
        let after_sessions: HashSet<_> = after_sessions.iter().map(|session| &session.id).collect();
        assert!(sessions.is_subset(&after_sessions));
    }
    assert!(
        last.iter()
            .map(|(_, _, events)| events.len())
            .sum::<usize>()
            > after
                .iter()
                .map(|(_, _, events)| events.len())
                .sum::<usize>(),
        "the writer kept committing after the backup"
    );

    // The restored store is a working store.
    let next = restored_store.create_session(&workspaces[0]).unwrap();
    assert_eq!(next.event.unwrap().seq, restored[0].0.last_seq + 1);
}

#[test]
fn a_backup_refuses_a_destination_with_content() {
    let root = scratch("backup-exists");
    let store = Store::open(&root.join("state")).unwrap();
    store.create_workspace("w").unwrap();
    let destination = root.join("taken");
    fs::write(&destination, b"keep me").unwrap();
    fs::set_permissions(&destination, fs::Permissions::from_mode(0o644)).unwrap();

    let error = store.backup(&destination).unwrap_err();
    assert!(
        matches!(error, StoreError::BackupExists { .. }),
        "{error:?}"
    );
    assert_eq!(fs::read(&destination).unwrap(), b"keep me");
    assert_eq!(
        fs::metadata(&destination).unwrap().permissions().mode() & 0o777,
        0o644
    );

    // An existing empty file is used and narrowed to 0600.
    let empty = root.join("empty");
    fs::write(&empty, b"").unwrap();
    fs::set_permissions(&empty, fs::Permissions::from_mode(0o644)).unwrap();
    store.backup(&empty).unwrap();
    assert_eq!(
        fs::metadata(&empty).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(fs::metadata(&empty).unwrap().len() > 0);
}
