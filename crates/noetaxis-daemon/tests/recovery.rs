//! Startup recovery of a real `noetaxisd run` after it was killed: a query
//! that was running when the daemon got SIGKILL is recorded interrupted
//! with exactly one `query.interrupted` event at the next start and never
//! run again, artifacts completed before the kill read by pages as before,
//! and the artifact directory holds only recorded files; files planted in
//! the artifact directory before a start are removed; a recorded artifact
//! whose file is missing or unreadable stops the start, naming it; and
//! SIGKILL while artifacts are being written never leaves a record without
//! a complete file.
//! A restarted daemon refuses the local token of the run before it, and
//! cancels and deletes as before.
//! Approvals survive a SIGKILL: a settled one keeps its decision, decider
//! and times, every approval event replays with its sequence number, a
//! pending one is still pending and answerable, and one whose short timeout
//! ran out across the restart is denied by its timeout exactly once, never
//! approved.
//!
//! Each test runs its own daemons on its own state directory under
//! `CARGO_TARGET_TMPDIR`, so test binaries and copies of them run side by
//! side.
//! A slow statement is slow by construction (a count over a recursive
//! sequence of a billion rows in SQLite), and every wait is for a state the
//! daemon reports or an exit, never for a fixed time.

mod daemon_support;

#[path = "daemon_support/approvals.rs"]
mod approval_support;

#[path = "daemon_support/queries.rs"]
mod query_support;

#[path = "daemon_support/signals.rs"]
mod signal_support;

mod scratch_support;

use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Instant;

use noetaxis_protocol::local::{self, bearer};
use noetaxis_protocol::{
    ApprovalDecider, ApprovalState, AttachResponse, CancelQueryResponse, DecideApprovalResponse,
    DeleteArtifactResponse, ErrorCode, Event, EventType, ExecutionState, Query, Snapshot,
};
use serde_json::json;

use approval_support::{DECLARED, INFERRED, Workbench, decision};
use daemon_support::{Client, DEADLINE, Daemon, websocket_handshake};
use query_support::{Desk, Follower, POLL_INTERVAL, key, replay};
use scratch_support::Scratch;

/// Counts a billion rows inside SQLite and returns nothing until it is done:
/// minutes of engine work, finite.
const SQLITE_LONG: &str = "WITH RECURSIVE n(x) AS \
     (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 1000000000) SELECT count(*) AS n FROM n";

/// The SQLite query over the sample database.
const CUSTOMERS: &str =
    "SELECT \"Customer ID\" AS id, email FROM Customers ORDER BY \"Customer ID\"";

/// Two hundred thousand rows from DuckDB: an artifact of a few megabytes,
/// written in several batches.
const DUCKDB_ROWS: &str = "SELECT i, i * 2 AS j, 'row ' || i AS label FROM range(200000) t(i)";

/// A fresh directory for one test; its state directory is `state` inside
/// it, which does not exist yet.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-recovery", test);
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

fn sqlite_source(desk: &mut Desk, path: &Path) -> String {
    desk.register(&json!({ "name": "shop", "kind": "sqlite", "location": path.to_str().unwrap() }))
}

fn csv_source(desk: &mut Desk) -> String {
    desk.register(
        &json!({ "name": "activity", "kind": "csv", "location": csv_dir().to_str().unwrap() }),
    )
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

/// The artifact files of `queries`, sorted as [`entries`] lists them.
fn files_of<'a>(queries: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut names: Vec<String> = queries
        .into_iter()
        .map(|query_id| format!("{query_id}.arrow"))
        .collect();
    names.sort();
    names
}

/// A desk on the workspace and session of `desk`, through a new client of
/// `daemon`.
fn reopen(daemon: &Daemon, desk: &Desk) -> Desk {
    Desk {
        client: daemon.client(),
        workspace_id: desk.workspace_id.clone(),
        session_id: desk.session_id.clone(),
    }
}

fn snapshot(desk: &mut Desk) -> Snapshot {
    let path = local::snapshot_path(&desk.workspace_id);
    desk.client.get(&path).json()
}

/// The raw bytes of every page of at most `limit` rows of the artifact
/// `artifact_id`, read until a page holds fewer rows.
fn raw_pages(desk: &mut Desk, artifact_id: &str, limit: u64) -> Vec<Vec<u8>> {
    let (mut pages, mut offset) = (Vec::new(), 0);
    loop {
        let page = desk.page(artifact_id, offset, limit);
        assert_eq!(page.status, 200);
        let (_, batches) = query_support::decode(&page.body);
        let held = query_support::rows(&batches) as u64;
        pages.push(page.body);
        offset += held;
        if held < limit {
            return pages;
        }
    }
}

/// The types of the events of the query `query_id` among `events`.
fn types_of(events: &[Event], query_id: &str) -> Vec<EventType> {
    events
        .iter()
        .filter(|event| event.subject_id == query_id)
        .map(|event| event.event_type.clone())
        .collect()
}

/// Kills `daemon` with SIGKILL and waits for its process to end; it wrote
/// its readiness line and nothing else.
fn kill(daemon: Daemon) {
    let readiness = format!("{}\n", daemon.readiness());
    signal_support::send(&daemon, "KILL");
    let exited = signal_support::exit(daemon);
    assert_eq!(exited.status.signal(), Some(9), "{:?}", exited.status);
    assert_eq!(exited.stdout, readiness);
    assert_eq!(exited.stderr, "");
}

/// Checks that `daemon`, restarted on a state directory, refuses `token`,
/// the local token of the run before it, on a request, an upgrade and a
/// WebSocket handshake of the events of `workspace_id`.
fn refuses_the_earlier_token(daemon: &Daemon, token: &str, workspace_id: &str) {
    assert_ne!(daemon.token(), token);
    let authorization = bearer(token);
    let events = local::events_path(workspace_id);
    let mut client = Client::connect(daemon.address(), Some(&authorization));
    let refusal = client.get(local::WORKSPACES_PATH).error(401);
    assert_eq!(refusal.code, ErrorCode::Unauthenticated);
    assert_eq!(
        client.upgrade(&events).error(401).code,
        ErrorCode::Unauthenticated
    );
    let handshake = websocket_handshake(daemon.address(), &events, Some(&authorization));
    assert_eq!(handshake.status, 401);
}

/// Section 9 case: `kill -9` restart.
/// Section 9 label: state recovery.
///
/// After one query completed, a long query is running when SIGKILL ends the
/// daemon; restarted on the same state directory, the same workspace and
/// session IDs attach, the earlier artifact reads by pages with the same
/// rows, the events up to the kill replay unchanged from a cursor, and the
/// running query is interrupted with exactly one event and never run again.
#[test]
fn a_query_running_at_sigkill_is_interrupted_once_at_the_next_start_and_never_run_again() {
    let dir = scratch("killed-running");
    let state_dir = dir.join("state");
    let artifacts = state_dir.join("artifacts");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "recovery");
    let shop = sqlite_source(&mut desk, &sample_db());
    let done = desk.run(&shop, CUSTOMERS, &json!({}));
    assert_eq!(done.state, ExecutionState::Completed, "{done:?}");
    let artifact_id = done.artifact_id.clone().unwrap();
    let metadata = desk.artifact(&artifact_id);
    // Pages of two rows, so the result takes several.
    let pages = raw_pages(&mut desk, &artifact_id, 2);
    assert!(pages.len() > 1);
    let (_, rows_before) = desk.read_all(&artifact_id, 2);
    let done_seq = desk.last_seq();

    let block = desk.sql_block(&shop, SQLITE_LONG, &json!({}));
    let long = desk.execute(&block.id);
    desk.wait_for(&long.id, ExecutionState::Running);
    let seq = desk.last_seq();
    let before = replay(&daemon, &desk.workspace_id, 0);
    assert_eq!(before.len() as u64, seq);
    let token = daemon.token().to_owned();
    // The partial file of the running query may or may not exist yet.
    kill(daemon);

    let daemon = Daemon::start(&state_dir);
    refuses_the_earlier_token(&daemon, &token, &desk.workspace_id);
    let mut desk = reopen(&daemon, &desk);
    // The same session attaches by its ID, in the same workspace.
    let attached: AttachResponse = desk
        .client
        .post(&local::attach_session_path(&desk.session_id), None, "")
        .json();
    assert_eq!(attached.session.id, desk.session_id);
    assert_eq!(attached.snapshot.workspace.id, desk.workspace_id);
    // The start recorded one event, the interruption, and nothing else.
    assert_eq!(attached.snapshot.seq, seq + 1);
    assert_eq!(desk.last_seq(), seq + 1);
    let interrupted = desk.show(&long.id);
    assert_eq!(
        interrupted.state,
        ExecutionState::Interrupted,
        "{interrupted:?}"
    );
    assert_eq!(interrupted.error, None);
    assert_eq!(
        (&interrupted.artifact_id, &interrupted.table_block_id),
        (&None, &None)
    );
    assert!(interrupted.finished_at.is_some());
    let events = replay(&daemon, &desk.workspace_id, 0);
    // The events up to the kill replay unchanged, from 0 and from a cursor.
    assert_eq!(events[..before.len()], before[..]);
    let from_cursor = replay(&daemon, &desk.workspace_id, done_seq);
    assert_eq!(
        from_cursor[..],
        events[usize::try_from(done_seq).unwrap()..]
    );
    assert_eq!(
        types_of(&events, &long.id),
        [
            EventType::QueryQueued,
            EventType::QueryRunning,
            EventType::QueryInterrupted
        ]
    );
    let interruptions = events
        .iter()
        .filter(|event| event.event_type == EventType::QueryInterrupted)
        .count();
    assert_eq!(interruptions, 1);
    let event = events
        .iter()
        .find(|event| event.event_type == EventType::QueryInterrupted)
        .unwrap();
    assert_eq!(event.subject_id, long.id);
    assert_eq!(event.seq, seq + 1);
    assert_eq!(event.payload["from"], json!("running"));
    // The query is its block's most recent one, so the block ends with it.
    assert_eq!(event.payload["block_lifecycle"], json!("interrupted"));
    // Cancelling an interrupted query changes nothing.
    let cancel: CancelQueryResponse = desk.cancel_with(&long.id, &key("cancel")).json();
    assert_eq!((cancel.query, cancel.seq), (interrupted.clone(), None));
    assert_eq!(desk.last_seq(), seq + 1);

    // The earlier artifact reads as before, page for page and row for row.
    assert_eq!(desk.artifact(&artifact_id), metadata);
    assert_eq!(raw_pages(&mut desk, &artifact_id, 2), pages);
    let (_, rows_after) = desk.read_all(&artifact_id, 2);
    query_support::assert_same_rows(&rows_after, &rows_before);
    // The partial file of the killed query was swept.
    assert_eq!(entries(&artifacts), files_of([done.id.as_str()]));

    // Later work completes, and the interrupted query stays as it is.
    let later = desk.run(&shop, CUSTOMERS, &json!({}));
    assert_eq!(later.state, ExecutionState::Completed, "{later:?}");
    assert_eq!(desk.show(&long.id), interrupted);
    let events = replay(&daemon, &desk.workspace_id, 0);
    assert_eq!(
        types_of(&events, &long.id),
        [
            EventType::QueryQueued,
            EventType::QueryRunning,
            EventType::QueryInterrupted
        ]
    );
    assert_eq!(
        entries(&artifacts),
        files_of([done.id.as_str(), later.id.as_str()])
    );
    let snapshot = snapshot(&mut desk);
    assert!(
        snapshot
            .artifacts
            .iter()
            .all(|artifact| artifact.query_id != long.id)
    );
    // The block of the interrupted query has that query and no other.
    let of_block: Vec<&Query> = snapshot
        .queries
        .iter()
        .filter(|query| query.block_id == block.id)
        .collect();
    assert_eq!(of_block, [&interrupted]);
}

#[test]
fn files_planted_in_the_artifact_directory_before_a_start_are_removed() {
    let dir = scratch("planted");
    let state_dir = dir.join("state");
    let artifacts = state_dir.join("artifacts");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "planted");
    let shop = sqlite_source(&mut desk, &sample_db());
    let done = desk.run(&shop, CUSTOMERS, &json!({}));
    let artifact_id = done.artifact_id.clone().unwrap();
    let pages = raw_pages(&mut desk, &artifact_id, 3);
    let readiness = daemon.readiness().to_owned();
    let stopped = daemon.stop();
    assert_eq!(stopped.stdout, format!("{readiness}\n"));
    assert_eq!(stopped.stderr, "");

    // A complete file no record points at, a temporary file and a
    // directory, as a crash or a stray copy would leave them.
    let recorded = artifacts.join(format!("{}.arrow", done.id));
    fs::copy(&recorded, artifacts.join("qry_orphan.arrow")).unwrap();
    fs::write(artifacts.join("qry_partial.arrow.tmp"), b"ARROW1 partial").unwrap();
    fs::create_dir(artifacts.join("stray")).unwrap();
    fs::write(artifacts.join("stray").join("file"), b"stray").unwrap();
    assert_eq!(entries(&artifacts).len(), 4);

    let daemon = Daemon::start(&state_dir);
    assert_eq!(entries(&artifacts), files_of([done.id.as_str()]));
    let mut desk = reopen(&daemon, &desk);
    assert_eq!(raw_pages(&mut desk, &artifact_id, 3), pages);

    // The swept directory works as before: a delete removes the file.
    let deleted: DeleteArtifactResponse = desk.delete_with(&artifact_id, &key("delete")).json();
    assert_eq!(deleted.artifact_id, artifact_id);
    assert!(entries(&artifacts).is_empty());
    let refusal = desk
        .client
        .get(&local::artifact_path(&artifact_id))
        .error(404);
    assert_eq!(refusal.code, ErrorCode::UnknownArtifact);
}

/// Runs `noetaxisd run` on `state_dir`, which must fail before its
/// readiness line, and returns its stderr.
fn failed_start(state_dir: &Path) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_noetaxisd"))
        .arg("--state-dir")
        .arg(state_dir)
        .args(["run", "--listen", "127.0.0.1:0"])
        .env_remove("NOETAXIS_STATE_DIR")
        .env_remove("NOETAXIS_LOG_LEVEL")
        .env("NOETAXIS_SECRET_BACKEND", "file")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let started = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if started.elapsed() > DEADLINE {
            let _ = child.kill();
            panic!("noetaxisd started on a state directory it must refuse");
        }
        thread::sleep(POLL_INTERVAL);
    }
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "");
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn a_recorded_artifact_whose_file_is_unreadable_or_missing_stops_the_start_naming_it() {
    let dir = scratch("missing");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "missing");
    let shop = sqlite_source(&mut desk, &sample_db());
    let done = desk.run(&shop, CUSTOMERS, &json!({}));
    let artifact_id = done.artifact_id.clone().unwrap();
    kill(daemon);
    let file = state_dir
        .join("artifacts")
        .join(format!("{}.arrow", done.id));

    fs::write(&file, b"not an arrow file").unwrap();
    let stderr = failed_start(&state_dir);
    assert!(stderr.starts_with("error: "), "{stderr}");
    assert!(stderr.contains(&artifact_id), "{stderr}");
    assert!(stderr.contains("not a readable Arrow IPC file"), "{stderr}");

    fs::remove_file(&file).unwrap();
    let stderr = failed_start(&state_dir);
    assert!(stderr.contains(&artifact_id), "{stderr}");
    assert!(stderr.contains("is missing"), "{stderr}");
}

#[test]
fn sigkill_during_artifact_writes_never_leaves_a_record_without_a_complete_file() {
    let dir = scratch("killed-writing");
    let state_dir = dir.join("state");
    let artifacts = state_dir.join("artifacts");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "writes");
    let activity = csv_source(&mut desk);
    let block = desk.sql_block(&activity, DUCKDB_ROWS, &json!({}));
    let mut daemon = Some(daemon);
    let mut executed: Vec<String> = Vec::new();
    for round in 0..3 {
        let running = daemon.take().unwrap();
        let mut desk = reopen(&running, &desk);
        let queries: Vec<Query> = (0..6).map(|_| desk.execute(&block.id)).collect();
        executed.extend(queries.iter().map(|query| query.id.clone()));
        // Killed once the first of them completed, while the others are
        // still reading and writing.
        desk.wait_until(&queries[0].id, ExecutionState::is_terminal);
        kill(running);

        // A record without a complete file would stop this start.
        let restarted = Daemon::start(&state_dir);
        let mut desk = reopen(&restarted, &desk);
        let snapshot = snapshot(&mut desk);
        for query in snapshot
            .queries
            .iter()
            .filter(|query| executed.contains(&query.id))
        {
            assert!(
                matches!(
                    query.state,
                    ExecutionState::Completed | ExecutionState::Interrupted
                ),
                "round {round}: {query:?}"
            );
        }
        for artifact in &snapshot.artifacts {
            let (_, batches) = desk.read_all(&artifact.id, 100_000);
            assert_eq!(
                query_support::rows(&batches) as u64,
                artifact.row_count,
                "round {round}"
            );
            assert_eq!(artifact.row_count, 200_000, "round {round}");
        }
        assert_eq!(
            entries(&artifacts),
            files_of(
                snapshot
                    .artifacts
                    .iter()
                    .map(|artifact| artifact.query_id.as_str())
            ),
            "round {round}"
        );
        daemon = Some(restarted);
    }
}

/// Section 9 case: `kill -9` restart.
/// Section 9 label: state recovery.
///
/// One approval was approved, one is pending with minutes to wait and one
/// has a short timeout when SIGKILL ends the daemon; restarted on the same
/// state directory, the settled approval lists with its decision, decider
/// and times, every event up to the kill replays unchanged, the pending one
/// is still pending and can be answered, and the short one is denied by its
/// timeout once, whether its deadline passed before the restart or after.
#[test]
fn approvals_and_their_events_survive_a_restart() {
    let dir = scratch("approvals");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut bench = Workbench::open(&daemon, &state_dir, &dir, "restart");
    let workspace_id = bench.workspace_id.clone();

    let settled = bench.propose("settled", INFERRED, "accepted");
    let approved: DecideApprovalResponse = bench
        .client
        .post(
            &local::decide_approval_path(&settled.approval.id),
            None,
            &decision("approve"),
        )
        .json();
    assert_eq!(approved.approval.state, ApprovalState::Approved);
    let pending = bench.propose("pending", DECLARED, "rejected");
    // The next approval waits two seconds only; the two before keep the
    // deadline they were requested with.
    let output = Command::new(env!("CARGO_BIN_EXE_noetaxisd"))
        .arg("--state-dir")
        .arg(&state_dir)
        .args(["workspace", "approvals", "set", &workspace_id])
        .args(["--timeout-ms", "2000"])
        .env_remove("NOETAXIS_STATE_DIR")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let short = bench.propose("short", DECLARED, "accepted");
    assert_eq!(
        short.approval.expires_at - short.approval.requested_at,
        2_000
    );
    let events_before = replay(&daemon, &workspace_id, 0);
    let graph_before = bench.graph_state();
    kill(daemon);

    let daemon = Daemon::start(&state_dir);
    let mut bench = Workbench {
        client: daemon.client(),
        ..bench
    };
    // The short one is denied by its timeout: at the start when its
    // deadline passed while no daemon ran, else by its timer once it does.
    let (mut follower, _) = Follower::subscribe(&daemon, &workspace_id, short.seq);
    let denial = follower.event();
    assert_eq!(denial.event_type, EventType::ApprovalDenied);
    assert_eq!(denial.subject_id, short.approval.id);
    let timed_out = bench.approval(&short.approval.id);
    assert_eq!(timed_out.state, ApprovalState::Denied);
    assert_eq!(timed_out.decided_by, Some(ApprovalDecider::Timeout));
    assert!(timed_out.decided_at.unwrap() >= timed_out.expires_at);

    // The settled approval as it was decided, and the pending one pending.
    assert_eq!(bench.approval(&settled.approval.id), approved.approval);
    assert_eq!(bench.approvals(true), vec![pending.approval.clone()]);
    assert_eq!(
        bench.approvals(false),
        vec![
            approved.approval.clone(),
            pending.approval.clone(),
            timed_out.clone()
        ]
    );

    // Every event up to the kill replays unchanged, with its sequence
    // number; the timeout's denial is the one event after them, if it was
    // not among them already.
    let events_after = replay(&daemon, &workspace_id, 0);
    assert_eq!(events_after[..events_before.len()], events_before[..]);
    let of = |id: &str| -> Vec<(u64, EventType)> {
        events_after
            .iter()
            .filter(|event| event.subject_id == id)
            .map(|event| (event.seq, event.event_type.clone()))
            .collect()
    };
    assert_eq!(
        of(&settled.approval.id),
        vec![
            (settled.seq, EventType::ApprovalRequested),
            (approved.seq.unwrap(), EventType::ApprovalApproved)
        ]
    );
    assert_eq!(
        of(&pending.approval.id),
        vec![(pending.seq, EventType::ApprovalRequested)]
    );
    assert_eq!(
        of(&short.approval.id),
        vec![
            (short.seq, EventType::ApprovalRequested),
            (denial.seq, EventType::ApprovalDenied)
        ]
    );
    assert_eq!(bench.graph_state(), graph_before);

    // The pending approval is still answered, until its original deadline.
    let denied: DecideApprovalResponse = bench
        .client
        .post(
            &local::decide_approval_path(&pending.approval.id),
            None,
            &decision("deny"),
        )
        .json();
    assert_eq!(
        denied.approval.decided_by,
        Some(ApprovalDecider::LocalOwner)
    );
    assert_eq!(denied.approval.expires_at, pending.approval.expires_at);
    assert_eq!(denied.seq, Some(bench.last_seq()));
    assert_eq!(bench.graph_state(), graph_before);
}
