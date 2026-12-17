//! The portable export and its restore, with real processes: `noetaxisd
//! export` taken while a real `noetaxisd run` keeps committing workspaces,
//! sessions and queries and deleting artifacts, restored with `noetaxisd
//! restore` into a new state directory on which a new daemon reports the
//! same workspaces, sessions and events with the same IDs and sequence
//! numbers up to the export point, records the query that was running at
//! the export point as interrupted, and serves every exported artifact by
//! pages with the same rows.
//! An export refuses a destination that is not absent or an empty
//! directory, a restore a state directory that is not absent or empty; an
//! export whose recorded artifact file is gone gives up after its attempts
//! and leaves nothing, and so does a restore of an export that lacks an
//! artifact file.
//! The PostgreSQL export, scanned for the source password, is in
//! `tests/queries_postgres.rs`.
//!
//! Each test runs its own daemons on its own state directories under
//! `CARGO_TARGET_TMPDIR`, so test binaries and copies of them run side by
//! side.
//! The writer loop and the export are ordered by the rounds the writer
//! reports over a channel, and every other wait is for a state a daemon
//! reports or an exit, never for a fixed time.

mod daemon_support;

#[path = "daemon_support/queries.rs"]
mod query_support;

mod scratch_support;

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;

use arrow_ipc::reader::FileReader;
use noetaxis_core::RecordBatch;
use noetaxis_daemon::export::EXPORT_ATTEMPTS;
use noetaxis_daemon::store::Store;
use noetaxis_protocol::local::{self, bearer};
use noetaxis_protocol::{
    CancelQueryResponse, CreateSessionResponse, CreateWorkspaceResponse, DeleteArtifactResponse,
    ErrorCode, Event, EventType, ExecutionState, ListWorkspacesResponse, Snapshot,
};
use serde_json::json;

use daemon_support::{Client, DEADLINE, Daemon, websocket_handshake};
use query_support::{Desk, assert_same_rows, key, replay};
use scratch_support::Scratch;

/// Counts a billion rows inside SQLite and returns nothing until it is done:
/// minutes of engine work, finite.
const SQLITE_LONG: &str = "WITH RECURSIVE n(x) AS \
     (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 1000000000) SELECT count(*) AS n FROM n";

/// The SQLite query over the sample database.
const CUSTOMERS: &str =
    "SELECT \"Customer ID\" AS id, email FROM Customers ORDER BY \"Customer ID\"";

/// The DuckDB query over the CSV fixtures.
const PAYMENTS: &str =
    "SELECT user_id, sum(amount) AS total FROM payments GROUP BY user_id ORDER BY user_id";

/// A fresh directory for one test; nothing exists inside it.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-export", test);
    fs::create_dir(&dir).unwrap();
    dir
}

/// `noetaxisd --state-dir <STATE_DIR>` with `args`, without the state
/// directory variable.
fn noetaxisd(state_dir: &Path, args: &[&OsStr]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_noetaxisd"))
        .arg("--state-dir")
        .arg(state_dir)
        .args(args)
        .env_remove("NOETAXIS_STATE_DIR")
        .output()
        .unwrap()
}

/// Exports the state directory `state_dir` to `dest`.
fn export(state_dir: &Path, dest: &Path) -> Output {
    noetaxisd(state_dir, &[OsStr::new("export"), dest.as_os_str()])
}

/// Restores the export `export` into the state directory `state_dir`.
fn restore(export: &Path, state_dir: &Path) -> Output {
    noetaxisd(state_dir, &[OsStr::new("restore"), export.as_os_str()])
}

/// Checks that `output` succeeded, printing only `ok <PATH>`.
#[track_caller]
fn assert_ok(output: &Output, path: &Path) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(stderr.is_empty(), "{stderr}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("ok {}\n", path.display())
    );
}

/// Checks that `output` failed with one error line that holds `message`
/// and printed nothing on stdout.
#[track_caller]
fn assert_refused(output: &Output, message: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(output.stdout.is_empty(), "{stderr}");
    assert!(stderr.starts_with("error: "), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(stderr.contains(message), "{message}: {stderr}");
}

/// The names of the entries of `dir`, sorted.
fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// The permission bits of `path`.
fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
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

/// Registers a copy of the SQLite fixture in `dir` as the source `name`.
fn sqlite_source(desk: &mut Desk, dir: &Path, name: &str) -> String {
    let copy = dir.join("sample.db");
    fs::copy(sample_db(), &copy).unwrap();
    desk.register(&json!({ "name": name, "kind": "sqlite", "location": copy.to_str().unwrap() }))
}

/// Registers the CSV fixtures as the source `name`.
fn csv_source(desk: &mut Desk, name: &str) -> String {
    let location = csv_dir();
    desk.register(&json!({ "name": name, "kind": "csv", "location": location.to_str().unwrap() }))
}

/// Runs `statement` on `source_id` and answers the ID of its artifact.
fn completed(desk: &mut Desk, source_id: &str, statement: &str) -> String {
    let query = desk.run(source_id, statement, &json!({}));
    assert_eq!(query.state, ExecutionState::Completed, "{query:?}");
    query.artifact_id.unwrap()
}

/// Every row of the Arrow IPC file at `path`, read straight from it.
fn file_rows(path: &Path) -> Vec<RecordBatch> {
    FileReader::try_new(File::open(path).unwrap(), None)
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn snapshot(client: &mut Client, workspace_id: &str) -> Snapshot {
    client.get(&local::snapshot_path(workspace_id)).json()
}

fn workspace_ids(client: &mut Client) -> BTreeSet<String> {
    let listed: ListWorkspacesResponse = client.get(local::WORKSPACES_PATH).json();
    listed.workspaces.into_iter().map(|w| w.id).collect()
}

/// One round of the writer: a new workspace with a session, then a query
/// in the workspace of `desk` whose artifact it deletes once it completed.
fn write_round(desk: &mut Desk, source_id: &str, round: u64) {
    let created: CreateWorkspaceResponse = desk
        .client
        .post(
            local::WORKSPACES_PATH,
            Some(&key("workspace")),
            &json!({ "name": format!("side {round}") }).to_string(),
        )
        .json();
    let _: CreateSessionResponse = desk
        .client
        .post(
            &local::sessions_path(&created.workspace.id),
            Some(&key("session")),
            "{}",
        )
        .json();
    let artifact_id = completed(desk, source_id, PAYMENTS);
    let _: DeleteArtifactResponse = desk.delete_with(&artifact_id, &key("delete")).json();
}

#[test]
fn an_export_under_concurrent_writes_restores_into_a_daemon_with_the_same_state() {
    let dir = scratch("concurrent");
    let state_dir = dir.join("state");
    let dest = dir.join("export");
    let restored = dir.join("restored");
    let first = Daemon::start(&state_dir);
    let first_readiness = first.readiness().to_owned();
    let mut desk = Desk::open(&first, "exported");
    let sqlite = sqlite_source(&mut desk, &dir, "sample");
    let csv = csv_source(&mut desk, "fixtures");
    let kept = [
        completed(&mut desk, &sqlite, CUSTOMERS),
        completed(&mut desk, &csv, PAYMENTS),
    ];
    // A query still running when the export is taken.
    let long = desk.sql_block(&sqlite, SQLITE_LONG, &json!({}));
    let running = desk.execute(&long.id);
    desk.wait_for(&running.id, ExecutionState::Running);

    let (address, token) = (first.address(), first.token().to_owned());
    let (workspace_id, session_id) = (desk.workspace_id.clone(), desk.session_id.clone());
    let stop = AtomicBool::new(false);
    let (rounds, progress) = mpsc::channel();
    let (before, exported, after) = thread::scope(|scope| {
        let writer = scope.spawn(|| {
            let mut writer = Desk {
                client: Client::connect(address, Some(&bearer(&token))),
                workspace_id: workspace_id.clone(),
                session_id: session_id.clone(),
            };
            let mut round = 0;
            while !stop.load(Ordering::SeqCst) {
                write_round(&mut writer, &csv, round);
                round += 1;
                if rounds.send(round).is_err() {
                    break;
                }
            }
        });
        let before = progress.recv_timeout(DEADLINE);
        let exported = before.is_ok().then(|| export(&state_dir, &dest));
        // Writes go on after the export point too.
        let after = exported.as_ref().map(|_| {
            let done = before.as_ref().copied().unwrap_or_default();
            loop {
                match progress.recv_timeout(DEADLINE) {
                    Ok(round) if round > done + 1 => break Ok(round),
                    Ok(_) => {}
                    Err(error) => break Err(error),
                }
            }
        });
        stop.store(true, Ordering::SeqCst);
        drop(progress);
        writer.join().unwrap();
        (before, exported, after)
    });
    before.unwrap();
    after.unwrap().unwrap();
    let exported = exported.unwrap();
    assert_ok(&exported, &dest);
    let cancelled: CancelQueryResponse = desk.cancel_with(&running.id, &key("cancel")).json();
    assert_eq!(cancelled.query.state, ExecutionState::Cancelled);

    // The export holds the store and the recorded artifact files, owner-only,
    // and nothing else.
    assert_eq!(entries(&dest), ["artifacts", "store.sqlite3"]);
    assert_eq!(mode(&dest), 0o700);
    assert_eq!(mode(&dest.join("artifacts")), 0o700);
    assert_eq!(mode(&dest.join("store.sqlite3")), 0o600);
    let recorded = Store::recorded_artifacts(&dest.join("store.sqlite3")).unwrap();
    let mut files: Vec<String> = recorded
        .iter()
        .map(|artifact| artifact.relative_path.replace("artifacts/", ""))
        .collect();
    files.sort();
    assert_eq!(entries(&dest.join("artifacts")), files);
    for file in &files {
        assert_eq!(mode(&dest.join("artifacts").join(file)), 0o600);
    }
    let recorded_ids: BTreeSet<String> = recorded
        .iter()
        .map(|artifact| artifact.id.as_str().to_owned())
        .collect();
    for id in &kept {
        assert!(recorded_ids.contains(id), "{id} is not exported");
    }

    // The export point of each workspace, read from a copy of the exported
    // store.
    let probe = dir.join("probe");
    fs::create_dir(&probe).unwrap();
    fs::copy(dest.join("store.sqlite3"), probe.join("store.sqlite3")).unwrap();
    let points: HashMap<String, u64> = Store::open(&probe)
        .unwrap()
        .workspaces()
        .unwrap()
        .into_iter()
        .map(|workspace| (workspace.id.as_str().to_owned(), workspace.last_seq))
        .collect();

    assert_ok(&restore(&dest, &restored), &restored);
    assert_eq!(mode(&restored), 0o700);
    assert_eq!(mode(&restored.join("store.sqlite3")), 0o600);
    assert_eq!(entries(&restored.join("artifacts")), files);
    let second = Daemon::start(&restored);
    let mut old = first.client();
    let mut new = second.client();

    // The same workspaces as at the export point, each with the same events
    // up to it, followed only by the interruption of the queries that were
    // unfinished then; the writes after the export point are not there.
    let restored_ids = workspace_ids(&mut new);
    assert_eq!(
        restored_ids,
        points.keys().cloned().collect::<BTreeSet<String>>()
    );
    assert!(restored_ids.contains(&workspace_id));
    assert!(workspace_ids(&mut old).len() > restored_ids.len());
    let mut interrupted = Vec::new();
    for (id, point) in &points {
        let point = usize::try_from(*point).unwrap();
        let original: Vec<Event> = replay(&first, id, 0);
        let copied: Vec<Event> = replay(&second, id, 0);
        assert!(original.len() >= point && copied.len() >= point, "{id}");
        assert_eq!(copied[..point], original[..point], "{id}");
        for event in &copied[point..] {
            assert_eq!(event.event_type, EventType::QueryInterrupted, "{event:?}");
            interrupted.push(event.subject_id.clone());
        }
        let restored = snapshot(&mut new, id);
        let original = snapshot(&mut old, id);
        for session in &restored.sessions {
            assert!(original.sessions.contains(session), "{session:?}");
        }
        assert!(
            restored
                .queries
                .iter()
                .all(|query| query.state.is_terminal()),
            "{:?}",
            restored.queries
        );
    }
    assert!(interrupted.contains(&running.id), "{interrupted:?}");
    assert!(points[&workspace_id] < desk.last_seq());

    // Every exported artifact, and only those, with the same rows as its
    // exported file; the artifacts the first daemon still holds with the
    // same metadata and rows there.
    let mut restored_desk = Desk {
        client: second.client(),
        workspace_id: workspace_id.clone(),
        session_id: session_id.clone(),
    };
    let served: Vec<_> = restored_ids
        .iter()
        .flat_map(|id| snapshot(&mut new, id).artifacts)
        .collect();
    assert_eq!(
        served
            .iter()
            .map(|artifact| artifact.id.clone())
            .collect::<BTreeSet<String>>(),
        recorded_ids
    );
    let still_there: BTreeSet<String> = snapshot(&mut old, &workspace_id)
        .artifacts
        .into_iter()
        .map(|artifact| artifact.id)
        .collect();
    for artifact in &served {
        let (_, rows) = restored_desk.read_all(&artifact.id, 7);
        let file = dest
            .join("artifacts")
            .join(format!("{}.arrow", artifact.query_id));
        assert_same_rows(&rows, &file_rows(&file));
        if still_there.contains(&artifact.id) {
            assert_eq!(&desk.artifact(&artifact.id), artifact);
            let (_, original) = desk.read_all(&artifact.id, 7);
            assert_same_rows(&rows, &original);
        }
    }
    for id in &kept {
        assert!(still_there.contains(id));
    }
    assert_eq!(
        restored_desk.show(&running.id).state,
        ExecutionState::Interrupted
    );

    // The restored daemon runs queries on the restored sources, and has a
    // token of its own: the first daemon's is refused.
    completed(&mut restored_desk, &csv, PAYMENTS);
    let events = local::events_path(&workspace_id);
    let mut stale = Client::connect(second.address(), Some(&bearer(&token)));
    assert_eq!(
        stale.upgrade(&events).error(401).code,
        ErrorCode::Unauthenticated
    );
    let handshake = websocket_handshake(second.address(), &events, Some(&bearer(&token)));
    assert_eq!(handshake.status, 401);
    assert_ne!(second.token(), token);

    let stopped = first.stop();
    assert!(
        stopped.stdout.starts_with(&first_readiness),
        "{}",
        stopped.stderr
    );
}

#[test]
fn export_refuses_a_destination_that_is_not_an_empty_directory() {
    let dir = scratch("export-refusals");
    let state_dir = dir.join("state");
    let created = noetaxisd(
        &state_dir,
        &[
            OsStr::new("workspace"),
            OsStr::new("create"),
            OsStr::new("one"),
        ],
    );
    assert_eq!(created.status.code(), Some(0));

    let full = dir.join("full");
    fs::create_dir(&full).unwrap();
    fs::write(full.join("keep"), "kept").unwrap();
    assert_refused(
        &export(&state_dir, &full),
        "must not exist or be an empty directory",
    );
    assert_eq!(entries(&full), ["keep"]);
    assert_eq!(fs::read_to_string(full.join("keep")).unwrap(), "kept");

    let file = dir.join("file");
    fs::write(&file, "a file").unwrap();
    assert_refused(
        &export(&state_dir, &file),
        "must not exist or be an empty directory",
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "a file");

    // An empty directory is taken and narrowed to owner-only.
    let empty = dir.join("empty");
    fs::create_dir(&empty).unwrap();
    fs::set_permissions(&empty, fs::Permissions::from_mode(0o755)).unwrap();
    assert_ok(&export(&state_dir, &empty), &empty);
    assert_eq!(mode(&empty), 0o700);
    assert_eq!(entries(&empty), ["artifacts", "store.sqlite3"]);
}

#[test]
fn restore_refuses_a_state_directory_that_is_not_empty() {
    let dir = scratch("restore-refusals");
    let state_dir = dir.join("state");
    let created = noetaxisd(
        &state_dir,
        &[
            OsStr::new("workspace"),
            OsStr::new("create"),
            OsStr::new("one"),
        ],
    );
    assert_eq!(created.status.code(), Some(0));
    let dest = dir.join("export");
    assert_ok(&export(&state_dir, &dest), &dest);

    // The source state directory itself is not empty.
    let before = entries(&state_dir);
    assert_refused(
        &restore(&dest, &state_dir),
        "must not exist or be an empty directory",
    );
    assert_eq!(entries(&state_dir), before);

    let taken = dir.join("taken");
    fs::create_dir(&taken).unwrap();
    fs::write(taken.join("keep"), "kept").unwrap();
    assert_refused(
        &restore(&dest, &taken),
        "must not exist or be an empty directory",
    );
    assert_eq!(entries(&taken), ["keep"]);

    let fresh = dir.join("fresh");
    assert_ok(&restore(&dest, &fresh), &fresh);
    let listed = noetaxisd(&fresh, &[OsStr::new("workspace"), OsStr::new("list")]);
    assert_eq!(listed.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&listed.stdout),
        String::from_utf8_lossy(
            &noetaxisd(&state_dir, &[OsStr::new("workspace"), OsStr::new("list")]).stdout
        )
    );
}

#[test]
fn an_export_whose_recorded_artifact_file_is_gone_fails_and_leaves_nothing() {
    let dir = scratch("vanished");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "vanished");
    let csv = csv_source(&mut desk, "fixtures");
    let query = desk.run(&csv, PAYMENTS, &json!({}));
    assert_eq!(query.state, ExecutionState::Completed, "{query:?}");
    fs::remove_file(
        state_dir
            .join("artifacts")
            .join(format!("{}.arrow", query.id)),
    )
    .unwrap();

    let absent = dir.join("absent");
    let message = format!("in each of {EXPORT_ATTEMPTS} attempts");
    assert_refused(&export(&state_dir, &absent), &message);
    assert!(!absent.exists());
    let empty = dir.join("empty");
    fs::create_dir(&empty).unwrap();
    assert_refused(&export(&state_dir, &empty), &message);
    assert!(entries(&empty).is_empty());
}

#[test]
fn a_restore_of_an_export_without_an_artifact_file_fails_and_leaves_nothing() {
    let dir = scratch("incomplete");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "incomplete");
    let csv = csv_source(&mut desk, "fixtures");
    let artifact_id = completed(&mut desk, &csv, PAYMENTS);
    let dest = dir.join("export");
    assert_ok(&export(&state_dir, &dest), &dest);
    let artifact = desk.artifact(&artifact_id);
    fs::remove_file(
        dest.join("artifacts")
            .join(format!("{}.arrow", artifact.query_id)),
    )
    .unwrap();

    let absent = dir.join("absent");
    assert_refused(
        &restore(&dest, &absent),
        &format!("artifact {artifact_id} records the file"),
    );
    assert!(!absent.exists());
    let empty = dir.join("empty");
    fs::create_dir(&empty).unwrap();
    assert_refused(&restore(&dest, &empty), "which the export does not hold");
    assert!(entries(&empty).is_empty());
}
