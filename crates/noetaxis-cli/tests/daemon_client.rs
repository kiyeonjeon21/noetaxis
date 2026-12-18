//! `noetaxis daemon` end to end: the built `noetaxis` binary against a real
//! `noetaxisd run` over its loopback listener.
//!
//! The daemon is the `noetaxisd` binary next to the `noetaxis` binary under
//! test, which `cargo test --workspace` builds with it.
//! When it is absent, as in `cargo test -p noetaxis-cli` alone, these tests
//! skip with a notice, and they fail instead when `CI` is set, as the
//! PostgreSQL tests do.
//!
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, listening on a port the operating system chose, so
//! copies of this binary run side by side.
//! No fixed sleep gates an assertion: every wait is for the readiness line,
//! an output line or an exit, with a generous deadline.

#[path = "../../noetaxis-daemon/tests/scratch_support/mod.rs"]
mod scratch_support;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::Once;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use scratch_support::Scratch;

/// How long a test waits for a line or an exit before it fails.
const DEADLINE: Duration = Duration::from_secs(120);

/// The `noetaxisd` binary next to the `noetaxis` binary under test, or `None`
/// when it is absent outside CI.
fn noetaxisd() -> Option<PathBuf> {
    let path = Path::new(env!("CARGO_BIN_EXE_noetaxis")).with_file_name("noetaxisd");
    if path.is_file() {
        return Some(path);
    }
    if std::env::var_os("CI").is_some_and(|value| !value.is_empty()) {
        panic!(
            "{} is not built, and CI is set, so the daemon client tests cannot be skipped; run \
             them with `cargo test --workspace`, which builds noetaxisd",
            path.display()
        );
    }
    // Written to the stderr handle rather than with eprintln!, which the test
    // harness captures, so the notice shows in a normal `cargo test` run.
    static NOTICE: Once = Once::new();
    NOTICE.call_once(|| {
        let notice = format!(
            "notice: {} is not built, so the daemon client tests are skipped; run them with \
             `cargo test --workspace`\n",
            path.display()
        );
        std::io::stderr().write_all(notice.as_bytes()).unwrap();
    });
    None
}

/// A fresh directory for one test; its state directory is `state` inside it,
/// which does not exist yet.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-cli-daemon-client", test);
    fs::create_dir(&dir).unwrap();
    dir
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// The lines of a child's stdout, read on a thread.
fn lines_of(child: &mut Child) -> Receiver<String> {
    let stdout = child.stdout.take().unwrap();
    let (sender, lines) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    lines
}

/// The next line of `lines`, waiting up to [`DEADLINE`].
fn next_line(lines: &Receiver<String>, what: &str) -> String {
    match lines.recv_timeout(DEADLINE) {
        Ok(line) => line,
        Err(RecvTimeoutError::Timeout) => panic!("no {what} line within {DEADLINE:?}"),
        Err(RecvTimeoutError::Disconnected) => panic!("the output ended before the {what} line"),
    }
}

/// A `noetaxisd run` child, killed and waited for when dropped.
struct Daemon {
    child: Child,
    binary: PathBuf,
    state_dir: PathBuf,
    address: String,
}

impl Daemon {
    /// Starts `noetaxisd run` on `state_dir` with an ephemeral loopback port
    /// and the extra `run` arguments `args`, and waits for its readiness line.
    fn start(binary: &Path, state_dir: &Path, args: &[&str]) -> Self {
        let mut child = Command::new(binary)
            .arg("--state-dir")
            .arg(state_dir)
            .args(["run", "--listen", "127.0.0.1:0"])
            .args(args)
            .env_remove("NOETAXIS_STATE_DIR")
            .env_remove("NOETAXIS_EVENT_RETENTION")
            .env_remove("NOETAXIS_EVENT_BUFFER")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let lines = lines_of(&mut child);
        let readiness = next_line(&lines, "readiness");
        let address = readiness
            .strip_prefix("noetaxisd ready listen=")
            .and_then(|rest| rest.split_once(" state-dir="))
            .map(|(address, _)| address.to_owned())
            .unwrap_or_else(|| panic!("not a readiness line: {readiness}"));
        Self {
            child,
            binary: binary.to_path_buf(),
            state_dir: state_dir.to_path_buf(),
            address,
        }
    }

    /// The stdout lines of the administrative command `args` on the store,
    /// which must succeed.
    fn admin(&self, args: &[&str]) -> Vec<String> {
        let output = Command::new(&self.binary)
            .arg("--state-dir")
            .arg(&self.state_dir)
            .args(args)
            .env_remove("NOETAXIS_STATE_DIR")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{args:?}: {output:?}");
        lines(&output.stdout)
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn lines(bytes: &[u8]) -> Vec<String> {
    text(bytes).lines().map(str::to_owned).collect()
}

/// `noetaxis daemon --state-dir <state_dir> <args>`, run to its end.
fn client(state_dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .arg("daemon")
        .arg("--state-dir")
        .arg(state_dir)
        .args(args)
        .env_remove("NOETAXIS_STATE_DIR")
        .output()
        .unwrap()
}

/// The stdout lines of a client command that must succeed without writing
/// to stderr.
fn success(state_dir: &Path, args: &[&str]) -> Vec<String> {
    let output = client(state_dir, args);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{args:?}: {stderr}");
    assert!(stderr.is_empty(), "{args:?}: {stderr}");
    lines(&output.stdout)
}

/// The one stderr line of a client command that must fail with status 1 and
/// print nothing on stdout.
fn failure(state_dir: &Path, args: &[&str]) -> String {
    let output = client(state_dir, args);
    assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
    assert_eq!(text(&output.stdout), "", "{args:?}");
    let stderr = lines(&output.stderr);
    assert_eq!(stderr.len(), 1, "{args:?}: {stderr:?}");
    stderr.into_iter().next().unwrap()
}

/// The ID and the sequence number of an `ok <ID> seq=<N>` line.
fn ok(line: &str) -> (String, u64) {
    let (id, seq) = line
        .strip_prefix("ok ")
        .and_then(|rest| rest.split_once(" seq="))
        .unwrap_or_else(|| panic!("not an ok line: {line}"));
    (id.to_owned(), seq.parse().unwrap())
}

/// The one `ok` line of a mutating command given its idempotency key.
fn change(state_dir: &Path, args: &[&str]) -> (String, u64) {
    let printed = success(state_dir, args);
    assert_eq!(printed.len(), 1, "{args:?}: {printed:?}");
    ok(&printed[0])
}

/// A running `noetaxis daemon follow`, killed and waited for when dropped.
struct Follower {
    child: Child,
    lines: Receiver<String>,
}

impl Follower {
    fn start(state_dir: &Path, workspace_id: &str, after: u64) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_noetaxis"))
            .arg("daemon")
            .arg("--state-dir")
            .arg(state_dir)
            .args(["follow", workspace_id, "--after", &after.to_string()])
            .env_remove("NOETAXIS_STATE_DIR")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let lines = lines_of(&mut child);
        Self { child, lines }
    }

    fn next(&self, what: &str) -> String {
        next_line(&self.lines, what)
    }

    /// Kills the follower and returns every line it printed after those
    /// already read.
    fn stop(mut self) -> Vec<String> {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
        let mut rest = Vec::new();
        let deadline = Instant::now() + DEADLINE;
        loop {
            match self
                .lines
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(line) => rest.push(line),
                Err(RecvTimeoutError::Disconnected) => return rest,
                Err(RecvTimeoutError::Timeout) => {
                    panic!("the follower's stdout did not end within {DEADLINE:?}")
                }
            }
        }
    }
}

impl Drop for Follower {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The sequence number of an `event <SEQ> <TYPE> <SUBJECT_ID>` line.
fn event_seq(line: &str) -> u64 {
    line.strip_prefix("event ")
        .and_then(|rest| rest.split(' ').next())
        .and_then(|seq| seq.parse().ok())
        .unwrap_or_else(|| panic!("not an event line: {line}"))
}

#[test]
fn the_help_lists_the_daemon_group_and_its_commands() {
    let output = Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .arg("--help")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let top = text(&output.stdout);
    assert!(top.contains("daemon"), "{top}");

    let output = Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .args(["daemon", "--help"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let help = text(&output.stdout);
    for command in [
        "workspace",
        "session",
        "source",
        "block",
        "query",
        "artifact",
        "approval",
        "terminal",
        "attach",
        "snapshot",
        "follow",
        "enroll",
    ] {
        assert!(help.contains(command), "{command}: {help}");
    }
    for flag in ["--state-dir", "--address", "--token-file", "--device"] {
        assert!(help.contains(flag), "{flag}: {help}");
    }
    let output = Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .args(["daemon", "follow", "--help"])
        .output()
        .unwrap();
    assert!(text(&output.stdout).contains("--after"));
}

#[test]
fn workspaces_and_sessions_are_listed_created_renamed_and_closed_as_the_store_holds_them() {
    let Some(binary) = noetaxisd() else { return };
    let dir = scratch("crud");
    let state = dir.join("state");
    let daemon = Daemon::start(&binary, &state, &[]);

    assert_eq!(
        success(&state, &["workspace", "list"]),
        Vec::<String>::new()
    );
    let (workspace, seq) = change(
        &state,
        &["workspace", "create", "sales", "--idempotency-key", "w1"],
    );
    assert!(workspace.starts_with("ws_"), "{workspace}");
    assert_eq!(seq, 1);
    assert_eq!(
        success(&state, &["workspace", "list"]),
        [format!("workspace {workspace} seq=1 name=sales")]
    );
    assert_eq!(
        change(
            &state,
            &[
                "workspace",
                "rename",
                &workspace,
                "revenue",
                "--idempotency-key",
                "w2"
            ]
        ),
        (workspace.clone(), 2)
    );
    assert_eq!(
        success(
            &state,
            &[
                "workspace",
                "rename",
                &workspace,
                "revenue",
                "--idempotency-key",
                "w3"
            ]
        ),
        [format!("ok {workspace} unchanged")]
    );

    let (open, seq) = change(
        &state,
        &["session", "create", &workspace, "--idempotency-key", "s1"],
    );
    assert!(open.starts_with("ses_"), "{open}");
    assert_eq!(seq, 3);
    let (closed, _) = change(
        &state,
        &["session", "create", &workspace, "--idempotency-key", "s2"],
    );
    assert_eq!(
        change(
            &state,
            &["session", "close", &closed, "--idempotency-key", "s3"]
        ),
        (closed.clone(), 5)
    );
    let error = failure(
        &state,
        &["session", "close", &closed, "--idempotency-key", "s4"],
    );
    assert!(error.starts_with("error: session_closed: "), "{error}");

    let sessions = [
        format!("session {open} open"),
        format!("session {closed} closed"),
    ];
    assert_eq!(success(&state, &["session", "list", &workspace]), sessions);
    let shown = success(&state, &["workspace", "show", &workspace]);
    assert_eq!(
        shown[0],
        format!("workspace {workspace} seq=5 name=revenue")
    );
    assert_eq!(shown[1..], sessions);
    // The daemon's administrative view of the store agrees.
    let admin = daemon.admin(&["workspace", "show", &workspace]);
    assert_eq!(admin[..3], shown[..]);
    assert_eq!(
        admin[3..],
        [
            format!("event 1 workspace.created {workspace}"),
            format!("event 2 workspace.renamed {workspace}"),
            format!("event 3 session.created {open}"),
            format!("event 4 session.created {closed}"),
            format!("event 5 session.closed {closed}"),
        ]
    );
    assert_eq!(
        daemon.admin(&["workspace", "list"]),
        success(&state, &["workspace", "list"])
    );

    let error = failure(&state, &["workspace", "show", "ws_unknown"]);
    assert!(error.starts_with("error: unknown_workspace: "), "{error}");

    // The state directory also comes from NOETAXIS_STATE_DIR, and the address
    // and the token file from their flags without any state directory.
    let output = Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .args(["daemon", "workspace", "list"])
        .env("NOETAXIS_STATE_DIR", &state)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        lines(&output.stdout),
        [format!("workspace {workspace} seq=5 name=revenue")]
    );
    let output = Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .args(["daemon", "--address", &daemon.address, "--token-file"])
        .arg(state.join("local-token"))
        .args(["session", "list", &workspace])
        .env_remove("NOETAXIS_STATE_DIR")
        .env_remove("HOME")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(lines(&output.stdout), sessions);
}

#[test]
fn attach_and_snapshot_print_the_sequence_number_and_change_nothing() {
    let Some(binary) = noetaxisd() else { return };
    let dir = scratch("attach");
    let state = dir.join("state");
    let daemon = Daemon::start(&binary, &state, &[]);
    let (workspace, _) = change(
        &state,
        &["workspace", "create", "sales", "--idempotency-key", "w1"],
    );
    let (session, seq) = change(
        &state,
        &["session", "create", &workspace, "--idempotency-key", "s1"],
    );
    assert_eq!(seq, 2);
    let before = daemon.admin(&["workspace", "show", &workspace]);

    let snapshot = [
        format!("snapshot {workspace} seq=2"),
        format!("workspace {workspace} seq=2 name=sales"),
        format!("session {session} open"),
    ];
    assert_eq!(success(&state, &["snapshot", &workspace]), snapshot);
    for _ in 0..3 {
        let attached = success(&state, &["attach", &session]);
        assert_eq!(attached[0], format!("attached {session}"));
        assert_eq!(attached[1..4], snapshot);
        assert_eq!(attached[4..], [format!("detached {session}")]);
    }
    assert_eq!(daemon.admin(&["workspace", "show", &workspace]), before);

    let error = failure(&state, &["attach", "ses_unknown"]);
    assert!(error.starts_with("error: unknown_session: "), "{error}");
    let error = failure(&state, &["snapshot", "ws_unknown"]);
    assert!(error.starts_with("error: unknown_workspace: "), "{error}");
}

#[test]
fn follow_prints_live_events_and_replays_from_a_cursor_after_a_restart_each_once() {
    let Some(binary) = noetaxisd() else { return };
    let dir = scratch("follow");
    let state = dir.join("state");
    let daemon = Daemon::start(&binary, &state, &[]);
    let (workspace, _) = change(
        &state,
        &["workspace", "create", "sales", "--idempotency-key", "w1"],
    );

    let mut printed = Vec::new();
    let first = Follower::start(&state, &workspace, 0);
    assert_eq!(
        first.next("subscription"),
        format!("following {workspace} after=0 latest_seq=1")
    );
    printed.push(first.next("replayed event"));
    // Live events: each committed change arrives once the follower is
    // subscribed.
    let (session, _) = change(
        &state,
        &["session", "create", &workspace, "--idempotency-key", "s1"],
    );
    printed.push(first.next("live event"));
    change(
        &state,
        &[
            "workspace",
            "rename",
            &workspace,
            "revenue",
            "--idempotency-key",
            "w2",
        ],
    );
    printed.push(first.next("live event"));
    assert_eq!(
        printed,
        [
            format!("event 1 workspace.created {workspace}"),
            format!("event 2 session.created {session}"),
            format!("event 3 workspace.renamed {workspace}"),
        ]
    );
    printed.extend(first.stop());
    let cursor = printed.iter().map(|line| event_seq(line)).max().unwrap();
    assert_eq!(cursor, 3);

    // Changes while no follower runs, then a new follower from the cursor:
    // it replays exactly the later events, then continues live.
    change(
        &state,
        &["session", "close", &session, "--idempotency-key", "s2"],
    );
    let (second_session, _) = change(
        &state,
        &["session", "create", &workspace, "--idempotency-key", "s3"],
    );
    let second = Follower::start(&state, &workspace, cursor);
    assert_eq!(
        second.next("subscription"),
        format!("following {workspace} after=3 latest_seq=5")
    );
    printed.push(second.next("replayed event"));
    printed.push(second.next("replayed event"));
    change(
        &state,
        &[
            "workspace",
            "rename",
            &workspace,
            "sales",
            "--idempotency-key",
            "w3",
        ],
    );
    printed.push(second.next("live event"));
    printed.extend(second.stop());

    let seqs: Vec<u64> = printed.iter().map(|line| event_seq(line)).collect();
    assert_eq!(seqs, [1, 2, 3, 4, 5, 6]);
    assert_eq!(
        printed[3..],
        [
            format!("event 4 session.closed {session}"),
            format!("event 5 session.created {second_session}"),
            format!("event 6 workspace.renamed {workspace}"),
        ]
    );
    // Every line is the store's event line.
    let admin = daemon.admin(&["workspace", "show", &workspace]);
    let stored: Vec<&String> = admin
        .iter()
        .filter(|line| line.starts_with("event "))
        .collect();
    assert_eq!(stored, printed.iter().collect::<Vec<_>>());

    // A cursor at the latest sequence number replays nothing.
    let third = Follower::start(&state, &workspace, 6);
    assert_eq!(
        third.next("subscription"),
        format!("following {workspace} after=6 latest_seq=6")
    );
    assert_eq!(third.stop(), Vec::<String>::new());

    let error = failure(&state, &["follow", "ws_unknown"]);
    assert!(error.starts_with("error: unknown_workspace: "), "{error}");
}

#[test]
fn a_cursor_older_than_retention_prints_the_resnapshot_answer_and_fails() {
    let Some(binary) = noetaxisd() else { return };
    let dir = scratch("resnapshot");
    let state = dir.join("state");
    let _daemon = Daemon::start(&binary, &state, &["--event-retention", "2"]);
    let (workspace, _) = change(
        &state,
        &["workspace", "create", "a", "--idempotency-key", "w1"],
    );
    for (key, name) in [("w2", "b"), ("w3", "c"), ("w4", "d")] {
        change(
            &state,
            &[
                "workspace",
                "rename",
                &workspace,
                name,
                "--idempotency-key",
                key,
            ],
        );
    }
    let error = failure(&state, &["follow", &workspace, "--after", "1"]);
    assert!(error.starts_with("error: resnapshot_required: "), "{error}");
    assert!(
        error.ends_with(" first_available_seq=3 latest_seq=4"),
        "{error}"
    );
    // The snapshot's sequence number is a cursor that can be followed.
    let snapshot = success(&state, &["snapshot", &workspace]);
    assert_eq!(snapshot[0], format!("snapshot {workspace} seq=4"));
    let follower = Follower::start(&state, &workspace, 4);
    assert_eq!(
        follower.next("subscription"),
        format!("following {workspace} after=4 latest_seq=4")
    );
}

#[test]
fn the_same_idempotency_key_twice_returns_the_same_id_and_seq() {
    let Some(binary) = noetaxisd() else { return };
    let dir = scratch("idempotency");
    let state = dir.join("state");
    let daemon = Daemon::start(&binary, &state, &[]);

    // Without a key, the client draws one and prints it first.
    let printed = success(&state, &["workspace", "create", "sales"]);
    assert_eq!(printed.len(), 2, "{printed:?}");
    let key = printed[0]
        .strip_prefix("idempotency-key ")
        .unwrap_or_else(|| panic!("no key line: {printed:?}"))
        .to_owned();
    let created = ok(&printed[1]);
    assert_eq!(
        change(
            &state,
            &["workspace", "create", "sales", "--idempotency-key", &key]
        ),
        created
    );
    let workspace = created.0;

    let session = change(
        &state,
        &["session", "create", &workspace, "--idempotency-key", "s1"],
    );
    assert_eq!(
        change(
            &state,
            &["session", "create", &workspace, "--idempotency-key", "s1"]
        ),
        session
    );
    let closed = change(
        &state,
        &["session", "close", &session.0, "--idempotency-key", "c1"],
    );
    assert_eq!(
        change(
            &state,
            &["session", "close", &session.0, "--idempotency-key", "c1"]
        ),
        closed
    );
    // One workspace, one session, and one event per change.
    assert_eq!(
        success(&state, &["workspace", "list"]),
        [format!("workspace {workspace} seq=3 name=sales")]
    );
    let admin = daemon.admin(&["workspace", "show", &workspace]);
    assert_eq!(
        admin[1..],
        [
            format!("session {} closed", session.0),
            format!("event 1 workspace.created {workspace}"),
            format!("event 2 session.created {}", session.0),
            format!("event 3 session.closed {}", session.0),
        ]
    );

    // The same key for another request is refused.
    let error = failure(
        &state,
        &["workspace", "create", "other", "--idempotency-key", &key],
    );
    assert!(
        error.starts_with("error: idempotency_key_reused: "),
        "{error}"
    );
}

#[test]
fn a_wrong_token_file_gives_one_authentication_error_line() {
    let Some(binary) = noetaxisd() else { return };
    let dir = scratch("wrong-token");
    let state = dir.join("state");
    let _daemon = Daemon::start(&binary, &state, &[]);
    let token = fs::read_to_string(state.join("local-token")).unwrap();
    let wrong = dir.join("wrong-token");
    fs::write(&wrong, "not-the-local-token\n").unwrap();
    let wrong = wrong.to_str().unwrap();

    for args in [
        &["--token-file", wrong, "workspace", "list"][..],
        &[
            "--token-file",
            wrong,
            "workspace",
            "create",
            "sales",
            "--idempotency-key",
            "w1",
        ],
        &["--token-file", wrong, "follow", "ws_any"],
    ] {
        let error = failure(&state, args);
        assert!(error.starts_with("error: unauthenticated: "), "{error}");
        assert!(!error.contains(token.trim_end()), "{error}");
        assert!(!error.contains("not-the-local-token"), "{error}");
    }
    // Nothing was created.
    assert_eq!(
        success(&state, &["workspace", "list"]),
        Vec::<String>::new()
    );
}
