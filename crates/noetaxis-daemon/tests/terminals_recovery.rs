//! Terminal blocks across a stop of a real `noetaxisd run`: after a
//! `kill -9` of the daemon, a terminal that was running is recorded
//! `interrupted` exactly once at the next start, with the reason
//! `daemon_restart`, its block `interrupted` and one event, and its
//! snapshot is the screen the test saw persisted; after a graceful stop
//! (SIGTERM) the same holds with the reason `daemon_shutdown`, the status
//! the daemon reaped and the final screen, and its output stream is closed
//! going away; in both, input, resize and signal are refused, no process is
//! started for it, a second restart records nothing more, and the files no
//! terminal names are swept from the terminals directory.
//! No zombie and no leaked descriptor: after a terminal's process exits
//! and is reaped, after a graceful stop with a running terminal, and after
//! `kill -9` of the daemon and a restart, the terminal's process no longer
//! exists, not even as a zombie, and the running daemon's descriptor count
//! is back at its baseline.
//! A terminal stays served while an input to it waits for a process that
//! never reads: a resize, a snapshot, the status, a `kill` signal and a
//! graceful stop that records `daemon_shutdown` are each answered.
//!
//! Each test runs its own daemons on its own state directory under
//! `CARGO_TARGET_TMPDIR`, on ports the operating system chose.
//! The daemon is stopped by a real SIGKILL or SIGTERM of its process; the
//! child's process ID is the one its shell prints, checked with `ps` to be
//! the daemon's child, and the daemon's descriptors are counted by the
//! system (`/proc/<PID>/fd` or `lsof`), with every client connection of the
//! test dropped before each count.
//! Every wait is for a message, a status the daemon reports, a persisted
//! offset, an exit or a process state, never for a fixed time.

mod daemon_support;

#[path = "daemon_support/processes.rs"]
mod process_support;

#[path = "daemon_support/signals.rs"]
mod signal_support;

#[path = "daemon_support/terminals.rs"]
mod terminal_support;

mod scratch_support;

use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::thread;

use noetaxis_daemon::id::WorkspaceId;
use noetaxis_daemon::service::terminals::SCREEN_FILE;
use noetaxis_daemon::state_dir::TERMINALS_DIR;
use noetaxis_daemon::store::Store;
use noetaxis_protocol::local::{self, bearer};
use noetaxis_protocol::{
    CreateSessionResponse, CreateWorkspaceResponse, ErrorCode, ResizeTerminalResponse,
    SignalTerminalResponse, Snapshot, Terminal, TerminalExitReason, TerminalExitStatus,
    TerminalInputRequest, TerminalServerMessage, TerminalSnapshotResponse, TerminalState,
};
use serde_json::json;

use daemon_support::{Client, Daemon, websocket_handshake};
use scratch_support::Scratch;
use terminal_support::{
    ALTERNATE_SCREEN, Output, PARKED, Requests, create, expected_alternate_screen, key,
    screen_rows, sh, snapshot, status, wait_for_state, wait_persisted,
};

/// A fresh directory for one test; its state directory is `state` inside
/// it, which does not exist yet, and its terminals start in `work`.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-terminals-recovery", test);
    fs::create_dir_all(dir.join("work")).unwrap();
    dir
}

/// One client with a workspace and an open session of its own.
struct Desk {
    client: Client,
    workspace_id: String,
    session_id: String,
}

impl Desk {
    fn open(daemon: &Daemon, name: &str) -> Self {
        let mut client = daemon.client();
        let workspace: CreateWorkspaceResponse = client
            .post(
                local::WORKSPACES_PATH,
                Some(&key("workspace")),
                &json!({ "name": name }).to_string(),
            )
            .json();
        let workspace_id = workspace.workspace.id;
        let session: CreateSessionResponse = client
            .post(
                &local::sessions_path(&workspace_id),
                Some(&key("session")),
                "{}",
            )
            .json();
        Self {
            client,
            workspace_id,
            session_id: session.session.id,
        }
    }

    /// The snapshot of the workspace.
    fn workspace(&mut self) -> Snapshot {
        self.client
            .get(&local::snapshot_path(&self.workspace_id))
            .json()
    }
}

/// The process ID of a running daemon.
fn pid_of(daemon: &Daemon) -> u32 {
    daemon.child.id()
}

/// A script that prints its own process ID on a line, `pid=<PID>`, before
/// it runs `rest`.
fn printing_pid(rest: &str) -> String {
    format!("printf 'pid=%s\\n' $$; {rest}")
}

/// Follows the terminal `id` from its first byte, reads the line
/// [`printing_pid`] printed and answers the process ID with the stream.
fn read_pid(daemon: &Daemon, id: &str) -> (u32, Output) {
    let (mut output, following) = Output::local(daemon, id, 0);
    assert!(
        matches!(following, TerminalServerMessage::Following(ref answer) if answer.from == 0),
        "{following:?}"
    );
    let seen = output.read_until(b"\r\n");
    let text = String::from_utf8(seen).unwrap();
    let pid = text
        .trim_end()
        .strip_prefix("pid=")
        .and_then(|pid| pid.parse().ok())
        .unwrap_or_else(|| panic!("no process ID in {text:?}"));
    (pid, output)
}

/// Creates a terminal of [`ALTERNATE_SCREEN`] after [`printing_pid`] in
/// `desk`'s session, has it draw its screen, and answers the terminal, the
/// process ID of its shell, the stream that followed it to the parked
/// cursor and the live snapshot taken there.
fn drawn_terminal(
    daemon: &Daemon,
    desk: &mut Desk,
    work: &Path,
) -> (Terminal, u32, Output, TerminalSnapshotResponse) {
    let terminal = create(
        &mut desk.client,
        &desk.session_id,
        &sh(&printing_pid(ALTERNATE_SCREEN), work, 10, 40),
    );
    let (pid, mut output) = read_pid(daemon, &terminal.id);
    assert_eq!(
        process_support::parent(pid),
        pid_of(daemon),
        "the terminal's shell is the daemon's child"
    );
    input(&mut desk.client, &terminal.id, b"go\n");
    let seen = output.read_until(PARKED);
    assert!(
        seen.ends_with(PARKED),
        "{:?}",
        String::from_utf8_lossy(&seen)
    );
    let live = snapshot(&mut desk.client, &terminal.id, None);
    assert_eq!(live.state, TerminalState::Running);
    assert_eq!(live.output_offset, output.offset());
    assert_eq!(live.screen, expected_alternate_screen());
    (terminal, pid, output, live)
}

/// Sends `bytes` to the terminal `id` as input under a fresh key, which must
/// be accepted.
fn input(client: &mut impl Requests, id: &str, bytes: &[u8]) {
    let written = client.post(
        &local::terminal_input_path(id),
        Some(&key("input")),
        &serde_json::to_string(&TerminalInputRequest::from_bytes(bytes)).unwrap(),
    );
    assert_eq!(written.status, 200, "{}", written.body);
}

/// Checks that input, a resize and a signal to the terminal `id` are each
/// refused with `terminal_not_running`.
fn refuses_driving(client: &mut Client, id: &str) {
    let refused = client
        .post(
            &local::terminal_input_path(id),
            Some(&key("late-input")),
            &serde_json::to_string(&TerminalInputRequest::from_bytes(b"x\n")).unwrap(),
        )
        .error(409);
    assert_eq!(refused.code, ErrorCode::TerminalNotRunning);
    let refused = client
        .post(
            &local::terminal_resize_path(id),
            None,
            &json!({ "size": { "rows": 30, "cols": 90 } }).to_string(),
        )
        .error(409);
    assert_eq!(refused.code, ErrorCode::TerminalNotRunning);
    let refused = client
        .post(
            &local::terminal_signal_path(id),
            Some(&key("late-signal")),
            &json!({ "signal": "kill" }).to_string(),
        )
        .error(409);
    assert_eq!(refused.code, ErrorCode::TerminalNotRunning);
}

/// The `(type, subject_id)` of every event of the workspace `workspace_id`,
/// read from the store beside the daemon.
fn events(state_dir: &Path, workspace_id: &str) -> Vec<(String, String)> {
    Store::open(state_dir)
        .unwrap()
        .events(&WorkspaceId::parse(workspace_id).unwrap())
        .unwrap()
        .into_iter()
        .map(|event| (event.kind.as_str().to_owned(), event.subject_id))
        .collect()
}

/// How many `terminal.interrupted` events of the terminal `id` are among
/// `events`.
fn interruptions(events: &[(String, String)], id: &str) -> usize {
    events
        .iter()
        .filter(|(kind, subject)| kind == "terminal.interrupted" && subject == id)
        .count()
}

/// Checks that the restarted `daemon` serves the terminal `id`, which a stop
/// interrupted with `reason` and `exit_status` once the process wrote
/// `offset` bytes, from its persisted screen, equal to `seen`, that its
/// block is `interrupted` with one event, that driving it is refused and
/// that the daemon started no process.
fn served_interrupted(
    daemon: &Daemon,
    state_dir: &Path,
    id: &str,
    (reason, exit_status): (TerminalExitReason, Option<TerminalExitStatus>),
    seen: &TerminalSnapshotResponse,
) {
    assert_eq!(
        process_support::children(pid_of(daemon)),
        Vec::<u32>::new(),
        "the restarted daemon starts no process"
    );
    let mut desk = daemon.client();
    let interrupted = status(&mut desk, id);
    assert_eq!(interrupted.state, TerminalState::Interrupted);
    assert_eq!(interrupted.exit_reason, Some(reason.clone()));
    assert_eq!(interrupted.exit_status, exit_status);
    assert_eq!(interrupted.output_offset, seen.output_offset);
    assert_eq!(interrupted.persisted_offset, Some(seen.output_offset));
    assert!(interrupted.ended_at.is_some());

    let restored = snapshot(&mut desk, id, Some(10));
    assert_eq!(restored.state, TerminalState::Interrupted);
    assert_eq!(restored.output_offset, seen.output_offset);
    assert_eq!(restored.screen, seen.screen);
    // The history above the alternate screen holds no row: the line with
    // the process ID is on the primary screen.
    assert_eq!(restored.scrollback, Some(Vec::new()));

    let workspace: Snapshot = desk
        .get(&local::snapshot_path(&interrupted.workspace_id))
        .json();
    let blocks: Vec<(&str, &str, &str, u64)> = workspace
        .blocks
        .iter()
        .map(|block| {
            (
                block.id.as_str(),
                block.block_type.as_str(),
                block.lifecycle.as_str(),
                block.version,
            )
        })
        .collect();
    assert_eq!(blocks, vec![(id, "terminal", "interrupted", 2)]);
    let recorded = events(state_dir, &interrupted.workspace_id);
    assert_eq!(interruptions(&recorded, id), 1, "{recorded:?}");

    refuses_driving(&mut desk, id);
    // The interrupted terminal is followed from its persisted screen, and
    // its stream ends at once.
    let (mut late, following) = Output::local(daemon, id, seen.output_offset);
    assert!(
        matches!(following, TerminalServerMessage::Following(_)),
        "{following:?}"
    );
    let (bytes, messages, close) = late.rest();
    assert!(bytes.is_empty());
    match messages.as_slice() {
        [TerminalServerMessage::Ended(ended)] => {
            assert_eq!(ended.state, TerminalState::Interrupted);
            assert_eq!(ended.exit_reason, Some(reason));
            assert_eq!(ended.output_offset, seen.output_offset);
        }
        other => panic!("expected ended, got {other:?}"),
    }
    assert_eq!(close, (4007, "terminal_ended".to_owned()));
    assert_eq!(
        process_support::children(pid_of(daemon)),
        Vec::<u32>::new(),
        "serving the interrupted terminal starts no process"
    );
}

/// Cross-device case: `kill -9` restart with a running terminal.
/// Section 9 label: state recovery.
///
/// After `kill -9` of the daemon, a terminal that was running a full-screen
/// program is, at the next start, `interrupted` exactly once with the reason
/// `daemon_restart` and no exit status, its block `interrupted` with one
/// `terminal.interrupted` event; its snapshot is the screen the test saw
/// persisted before the kill, cell for cell; input, resize and signal are
/// refused; no process is started for it; the files no terminal names are
/// swept; and a second restart adds no event.
#[test]
fn kill_9_of_the_daemon_leaves_a_running_terminal_interrupted_once_with_its_persisted_screen() {
    let dir = scratch("kill-9");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "kill-9");
    let (terminal, pid, output, seen) = drawn_terminal(&daemon, &mut desk, &dir.join("work"));
    drop(output);
    // The screen the test saw is the one persisted: the program prints
    // nothing more, and the persisted offset reached the output offset.
    let persisted = wait_persisted(&mut desk.client, &terminal.id, seen.output_offset);
    assert_eq!(persisted.output_offset, seen.output_offset);
    assert_eq!(persisted.persisted_offset, Some(seen.output_offset));
    drop(desk);

    signal_support::send(&daemon, "KILL");
    let killed = signal_support::exit(daemon);
    assert_eq!(killed.status.signal(), Some(9));
    assert!(
        killed.stdout.starts_with("noetaxisd ready "),
        "{}",
        killed.stdout
    );
    // The shell ends by the hangup of its closed PTY and is reaped by the
    // system, not by any daemon.
    process_support::wait_gone(pid);

    // Files no terminal names, and a temporary screen a write left, are
    // swept at the next start; the terminal's screen stays.
    let terminals = state_dir.join(TERMINALS_DIR);
    fs::create_dir_all(terminals.join("blk_planted")).unwrap();
    fs::write(terminals.join("blk_planted").join(SCREEN_FILE), b"x").unwrap();
    fs::write(terminals.join("stray"), b"x").unwrap();
    fs::write(terminals.join(&terminal.id).join("screen.tmp"), b"x").unwrap();

    let daemon = Daemon::start(&state_dir);
    served_interrupted(
        &daemon,
        &state_dir,
        &terminal.id,
        (TerminalExitReason::DaemonRestart, None),
        &seen,
    );
    assert!(!terminals.join("blk_planted").exists());
    assert!(!terminals.join("stray").exists());
    assert!(!terminals.join(&terminal.id).join("screen.tmp").exists());
    assert!(terminals.join(&terminal.id).join(SCREEN_FILE).is_file());

    // A second restart finds nothing to interrupt and records nothing.
    let before = events(&state_dir, &persisted.workspace_id);
    let readiness = daemon.readiness().to_owned();
    let stopped = daemon.stop();
    assert!(stopped.stdout.contains(&readiness), "{}", stopped.stdout);
    assert_eq!(stopped.stderr, "", "the recovery logs no warning");
    let daemon = Daemon::start(&state_dir);
    assert_eq!(events(&state_dir, &persisted.workspace_id), before);
    let mut client = daemon.client();
    let again = status(&mut client, &terminal.id);
    assert_eq!(again, status(&mut client, &terminal.id));
    assert_eq!(again.state, TerminalState::Interrupted);
    assert_eq!(again.exit_reason, Some(TerminalExitReason::DaemonRestart));
    assert_eq!(
        snapshot(&mut client, &terminal.id, None).screen,
        seen.screen
    );
}

/// Cross-device case: graceful restart with a running terminal.
/// Section 9 label: state recovery.
///
/// After a graceful stop of the daemon (SIGTERM), a terminal that was
/// running a full-screen program is `interrupted` exactly once with the
/// reason `daemon_shutdown` and the status of the `SIGKILL` the daemon
/// reaped, its block `interrupted` with one `terminal.interrupted` event,
/// and the stream that followed it closed going away; at the next start its
/// snapshot is the final screen, cell for cell; input, resize and signal are
/// refused; no process is started for it; and a second restart adds no
/// event.
#[test]
fn a_graceful_stop_leaves_a_running_terminal_interrupted_once_with_its_final_screen() {
    let dir = scratch("graceful");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "graceful");
    let (terminal, pid, mut output, seen) = drawn_terminal(&daemon, &mut desk, &dir.join("work"));
    let workspace_id = desk.workspace_id.clone();
    let blocks = desk.workspace().blocks;
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].lifecycle, "running");
    drop(desk);

    signal_support::send(&daemon, "TERM");
    // The stream still attached is closed going away, after nothing the
    // program did not print.
    let (bytes, messages, close) = output.rest();
    assert!(bytes.is_empty(), "{:?}", String::from_utf8_lossy(&bytes));
    assert!(messages.is_empty(), "{messages:?}");
    assert_eq!(close, (1001, "going_away".to_owned()));
    let stopped = signal_support::exit(daemon);
    assert_eq!(stopped.status.code(), Some(0), "{}", stopped.stderr);
    // The daemon reaped the shell itself before it exited.
    assert_eq!(process_support::state(pid), None);
    let recorded = events(&state_dir, &workspace_id);
    assert_eq!(interruptions(&recorded, &terminal.id), 1, "{recorded:?}");

    let daemon = Daemon::start(&state_dir);
    served_interrupted(
        &daemon,
        &state_dir,
        &terminal.id,
        (
            TerminalExitReason::DaemonShutdown,
            Some(TerminalExitStatus::Signal { signal: 9 }),
        ),
        &seen,
    );
    assert_eq!(events(&state_dir, &workspace_id), recorded);

    // A second restart, after another graceful stop, records nothing.
    signal_support::send(&daemon, "TERM");
    let stopped = signal_support::exit(daemon);
    assert_eq!(stopped.status.code(), Some(0), "{}", stopped.stderr);
    let daemon = Daemon::start(&state_dir);
    assert_eq!(events(&state_dir, &workspace_id), recorded);
    let mut client = daemon.client();
    let restored = snapshot(&mut client, &terminal.id, None);
    assert_eq!(restored.screen, seen.screen);
    assert_eq!(restored.output_offset, seen.output_offset);
}

/// A script that waits for a line, then puts its terminal in raw mode
/// without echo, prints `ready`, reads [`CONSUMED`] bytes of input, prints
/// `consumed` and never reads again.
const UNREAD_INPUT: &str = "read go; stty raw -echo; printf 'ready\\n'; \
                            dd bs=1 count=16 of=/dev/null 2>/dev/null; \
                            printf 'consumed\\n'; exec sleep 1000";

/// How many bytes of input [`UNREAD_INPUT`] reads before it stops reading.
const CONSUMED: usize = 16;

/// The bytes of the input [`UNREAD_INPUT`] leaves unread: the most one
/// request takes, more than the input buffer of a PTY (1022 bytes on macOS
/// 26 and 18432 on Linux 6, measured with Python's `pty.openpty` in raw
/// mode), so its write waits for good once the script stopped reading.
fn unread_input() -> Vec<u8> {
    vec![b'a'; noetaxis_protocol::MAX_TERMINAL_INPUT_BYTES]
}

/// Creates a terminal of [`UNREAD_INPUT`] in `desk`'s session, sends it
/// [`unread_input`] from a client of its own on a thread, and returns once
/// the script read the first [`CONSUMED`] bytes of it, so the write of the
/// rest holds the PTY's writer and cannot end while the process lives; the
/// thread answers the input's reply.
fn stalled_input(
    daemon: &Daemon,
    desk: &mut Desk,
    work: &Path,
) -> (Terminal, Output, thread::JoinHandle<daemon_support::Reply>) {
    let terminal = create(
        &mut desk.client,
        &desk.session_id,
        &sh(UNREAD_INPUT, work, 24, 80),
    );
    let (mut output, _) = Output::local(daemon, &terminal.id, 0);
    input(&mut desk.client, &terminal.id, b"go\n");
    output.read_until(b"ready\n");
    let mut writer = daemon.client();
    let id = terminal.id.clone();
    let stalled = thread::spawn(move || {
        writer.post(
            &local::terminal_input_path(&id),
            Some(&key("unread")),
            &serde_json::to_string(&TerminalInputRequest::from_bytes(&unread_input())).unwrap(),
        )
    });
    output.read_until(b"consumed\n");
    assert!(CONSUMED < unread_input().len());
    (terminal, output, stalled)
}

/// Checks that a resize, the snapshot and the status of the terminal `id`
/// are answered while an input to it waits for the process to read, and
/// answers the snapshot, which has the new size.
fn served_while_input_waits(client: &mut Client, id: &str) -> TerminalSnapshotResponse {
    let resized: ResizeTerminalResponse = client
        .post(
            &local::terminal_resize_path(id),
            None,
            &json!({ "size": { "rows": 30, "cols": 100 } }).to_string(),
        )
        .json();
    assert_eq!(
        (resized.terminal.size.rows, resized.terminal.size.cols),
        (30, 100)
    );
    let taken = snapshot(client, id, None);
    assert_eq!(taken.state, TerminalState::Running);
    assert_eq!((taken.screen.rows, taken.screen.cols), (30, 100));
    let running = status(client, id);
    assert_eq!(running.state, TerminalState::Running);
    assert_eq!((running.size.rows, running.size.cols), (30, 100));
    taken
}

/// Cross-device case: a terminal stays served while its input waits.
/// Section 9 label: continuation of running work.
///
/// While an input larger than the PTY's input buffer waits for a process
/// in raw mode that never reads, a resize, a snapshot, the status and a
/// `kill` signal of the terminal are each answered within the harness
/// deadline, the process ends by the signal and is recorded `exited`, and
/// the waiting input is answered `terminal_not_running`.
#[test]
fn a_terminal_whose_input_waits_still_resizes_snapshots_and_takes_a_kill() {
    let dir = scratch("unread-input-kill");
    let daemon = Daemon::start(&dir.join("state"));
    let mut desk = Desk::open(&daemon, "unread-input-kill");
    let (terminal, _output, stalled) = stalled_input(&daemon, &mut desk, &dir.join("work"));
    served_while_input_waits(&mut desk.client, &terminal.id);

    let sent: SignalTerminalResponse = desk
        .client
        .post(
            &local::terminal_signal_path(&terminal.id),
            Some(&key("kill")),
            &json!({ "signal": "kill" }).to_string(),
        )
        .json();
    assert_eq!(sent.terminal.id, terminal.id);
    let ended = wait_for_state(&mut desk.client, &terminal.id, TerminalState::Exited);
    assert_eq!(
        ended.exit_status,
        Some(TerminalExitStatus::Signal { signal: 9 })
    );
    let refused = stalled.join().unwrap().error(409);
    assert_eq!(refused.code, ErrorCode::TerminalNotRunning);
    let last = snapshot(&mut desk.client, &terminal.id, None);
    assert_eq!(last.state, TerminalState::Exited);
    assert_eq!((last.screen.rows, last.screen.cols), (30, 100));
}

/// Cross-device case: graceful restart while a terminal's input waits.
/// Section 9 label: state recovery.
///
/// While an input larger than the PTY's input buffer waits for a process
/// in raw mode that never reads, and after a resize, a graceful stop
/// (SIGTERM) ends within the daemon's shutdown deadline without logging that
/// it passed, answers the waiting input `terminal_not_running`, records the
/// terminal `interrupted` with the reason `daemon_shutdown`, and the next
/// start serves the final screen, of the new size, cell for cell.
#[test]
fn a_graceful_stop_while_a_terminals_input_waits_records_daemon_shutdown() {
    let dir = scratch("unread-input-stop");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "unread-input-stop");
    let (terminal, output, stalled) = stalled_input(&daemon, &mut desk, &dir.join("work"));
    let seen = served_while_input_waits(&mut desk.client, &terminal.id);
    drop(output);
    drop(desk);

    signal_support::send(&daemon, "TERM");
    let stopped = signal_support::exit(daemon);
    assert_eq!(stopped.status.code(), Some(0), "{}", stopped.stderr);
    assert!(
        !stopped.stderr.contains("shutdown deadline passed"),
        "{}",
        stopped.stderr
    );
    let refused = stalled.join().unwrap().error(409);
    assert_eq!(refused.code, ErrorCode::TerminalNotRunning);

    let daemon = Daemon::start(&state_dir);
    let mut client = daemon.client();
    let interrupted = status(&mut client, &terminal.id);
    assert_eq!(interrupted.state, TerminalState::Interrupted);
    assert_eq!(
        interrupted.exit_reason,
        Some(TerminalExitReason::DaemonShutdown)
    );
    assert_eq!(
        interrupted.exit_status,
        Some(TerminalExitStatus::Signal { signal: 9 })
    );
    assert_eq!(interrupted.persisted_offset, Some(seen.output_offset));
    let restored = snapshot(&mut client, &terminal.id, None);
    assert_eq!(restored.output_offset, seen.output_offset);
    assert_eq!(restored.screen, seen.screen);
}

/// Creates a terminal that ends at once in `session_id` and waits until it
/// exited, so the descriptors a daemon opens on its first terminal are open
/// before a baseline is taken.
fn warm_up(daemon: &Daemon, session_id: &str, work: &Path) {
    let mut client = daemon.client();
    let warm = create(&mut client, session_id, &sh("exit 0", work, 24, 80));
    let (mut output, _) = Output::local(daemon, &warm.id, 0);
    let (_, messages, close) = output.rest();
    assert!(
        matches!(messages.as_slice(), [TerminalServerMessage::Ended(_)]),
        "{messages:?}"
    );
    assert_eq!(close.0, 4007);
    let ended = wait_for_state(&mut client, &warm.id, TerminalState::Exited);
    assert_eq!(
        ended.exit_status,
        Some(TerminalExitStatus::Code { code: 0 })
    );
}

/// Cross-device case: no zombie or leaked descriptor after a process exit.
/// Section 9 label: continuation of running work.
///
/// A terminal whose process exits and is reaped leaves no process behind,
/// not even a zombie, and the daemon's descriptor count, which its running
/// terminal raised, falls back to its baseline.
#[test]
fn a_reaped_terminal_leaves_no_zombie_and_no_descriptor() {
    let dir = scratch("reaped");
    let daemon = Daemon::start(&dir.join("state"));
    let daemon_pid = pid_of(&daemon);
    let desk = Desk::open(&daemon, "reaped");
    let session_id = desk.session_id.clone();
    drop(desk);
    warm_up(&daemon, &session_id, &dir.join("work"));
    let baseline = process_support::settled_descriptors(daemon_pid);

    let mut client = daemon.client();
    let terminal = create(
        &mut client,
        &session_id,
        &sh(&printing_pid("read go; exit 3"), &dir.join("work"), 24, 80),
    );
    let (pid, output) = read_pid(&daemon, &terminal.id);
    assert_eq!(process_support::parent(pid), daemon_pid);
    drop(output);
    drop(client);
    // The count sees the running terminal: its PTY is open in the daemon.
    let running = process_support::descriptors(daemon_pid);
    assert!(
        running > baseline,
        "{running} descriptors with a running terminal, baseline {baseline}"
    );

    let mut client = daemon.client();
    input(&mut client, &terminal.id, b"go\n");
    let ended = wait_for_state(&mut client, &terminal.id, TerminalState::Exited);
    assert_eq!(
        ended.exit_status,
        Some(TerminalExitStatus::Code { code: 3 })
    );
    // Recorded only once reaped: the process is gone, not a zombie.
    assert_eq!(process_support::state(pid), None);
    assert_eq!(process_support::children(daemon_pid), Vec::<u32>::new());
    drop(client);
    process_support::wait_descriptors_at_most(daemon_pid, baseline, "after the reap");
}

/// Checks, on the daemon restarted after a stop that interrupted the
/// terminal `id`, that serving it opens no descriptor for good: the count
/// after a warm-up terminal is the baseline, and after the interrupted
/// terminal's status, snapshot, output stream and refused input it is back
/// at it.
fn serves_without_descriptors(daemon: &Daemon, id: &str, work: &Path) {
    let daemon_pid = pid_of(daemon);
    let mut client = daemon.client();
    let session_id = status(&mut client, id).session_id;
    drop(client);
    warm_up(daemon, &session_id, work);
    let baseline = process_support::settled_descriptors(daemon_pid);

    let mut client = daemon.client();
    let interrupted = status(&mut client, id);
    assert_eq!(interrupted.state, TerminalState::Interrupted);
    let restored = snapshot(&mut client, id, Some(10));
    assert_eq!(screen_rows(&restored.screen)[1], "    noetaxis");
    let (mut late, _) = Output::local(daemon, id, interrupted.output_offset);
    let (_, _, close) = late.rest();
    assert_eq!(close.0, 4007);
    refuses_driving(&mut client, id);
    // The output route of the restarted daemon takes only its own token.
    assert_eq!(
        websocket_handshake(
            daemon.address(),
            &local::terminal_output_path(id),
            Some(&bearer(daemon.token()))
        )
        .status,
        101
    );
    let mut stranger = Client::connect(daemon.address(), Some(&bearer("not-the-token")));
    assert_eq!(
        stranger
            .upgrade(&local::terminal_output_path(id))
            .error(401)
            .code,
        ErrorCode::Unauthenticated
    );
    drop(stranger);
    drop(late);
    drop(client);
    assert_eq!(process_support::children(daemon_pid), Vec::<u32>::new());
    process_support::wait_descriptors_at_most(
        daemon_pid,
        baseline,
        "after serving the interrupted terminal",
    );
}

/// Cross-device case: no zombie or leaked descriptor after a graceful stop.
/// Section 9 label: state recovery.
///
/// A graceful stop of the daemon with a running terminal kills and reaps its
/// process before the daemon exits, so no process is left, not even a
/// zombie, and the restarted daemon serves the interrupted terminal with its
/// descriptor count back at its baseline.
#[test]
fn a_graceful_stop_with_a_running_terminal_leaves_no_zombie_and_no_descriptor() {
    let dir = scratch("graceful-leaks");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "graceful-leaks");
    let terminal = create(
        &mut desk.client,
        &desk.session_id,
        &sh(&printing_pid(ALTERNATE_SCREEN), &dir.join("work"), 10, 40),
    );
    let (pid, mut output) = read_pid(&daemon, &terminal.id);
    assert_eq!(process_support::parent(pid), pid_of(&daemon));
    input(&mut desk.client, &terminal.id, b"go\n");
    output.read_until(PARKED);
    drop(output);
    drop(desk);

    signal_support::send(&daemon, "TERM");
    let stopped = signal_support::exit(daemon);
    assert_eq!(stopped.status.code(), Some(0), "{}", stopped.stderr);
    // Gone at once, reaped by the daemon itself: its status is recorded.
    assert_eq!(process_support::state(pid), None);

    let daemon = Daemon::start(&state_dir);
    let mut client = daemon.client();
    assert_eq!(
        status(&mut client, &terminal.id).exit_status,
        Some(TerminalExitStatus::Signal { signal: 9 })
    );
    drop(client);
    serves_without_descriptors(&daemon, &terminal.id, &dir.join("work"));
}

/// Cross-device case: no zombie or leaked descriptor after `kill -9` and a restart.
/// Section 9 label: state recovery.
///
/// After `kill -9` of the daemon and a restart, the process of the terminal
/// that was running is gone, not even a zombie, the restarted daemon has no
/// child, and it serves the interrupted terminal with its descriptor count
/// back at its baseline.
#[test]
fn kill_9_and_a_restart_leave_no_zombie_and_no_descriptor() {
    let dir = scratch("kill-9-leaks");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "kill-9-leaks");
    let terminal = create(
        &mut desk.client,
        &desk.session_id,
        &sh(&printing_pid(ALTERNATE_SCREEN), &dir.join("work"), 10, 40),
    );
    let (pid, mut output) = read_pid(&daemon, &terminal.id);
    assert_eq!(process_support::parent(pid), pid_of(&daemon));
    input(&mut desk.client, &terminal.id, b"go\n");
    output.read_until(PARKED);
    let reached = output.offset();
    drop(output);
    wait_persisted(&mut desk.client, &terminal.id, reached);
    drop(desk);

    signal_support::send(&daemon, "KILL");
    let killed = signal_support::exit(daemon);
    assert_eq!(killed.status.signal(), Some(9));
    process_support::wait_gone(pid);

    let daemon = Daemon::start(&state_dir);
    assert_eq!(
        process_support::children(pid_of(&daemon)),
        Vec::<u32>::new()
    );
    assert_eq!(process_support::state(pid), None);
    serves_without_descriptors(&daemon, &terminal.id, &dir.join("work"));
}
