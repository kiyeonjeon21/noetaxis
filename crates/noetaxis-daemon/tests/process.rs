//! `noetaxisd` as real processes on real state directories: the readiness
//! line of the foreground run, commits that survive SIGKILL of the daemon
//! that made them, the lock against a second daemon, the refusal of a newer
//! store, owner-only files under a permissive umask, the workspace and
//! session commands, and an online backup restored into a fresh state
//! directory.
//!
//! The harness spawns `env!("CARGO_BIN_EXE_noetaxisd")` with piped stdio,
//! reads its stdout on a thread and waits for the readiness line and for each
//! answer with a generous deadline; no fixed sleep gates an assertion.
//! A daemon is killed and waited for when its handle is dropped.
//! Every state directory lives in its own directory under
//! `CARGO_TARGET_TMPDIR`.

mod scratch_support;

use std::fs::{self, File, TryLockError};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use noetaxis_daemon::control::readiness_line;
use noetaxis_daemon::id::{SessionId, WorkspaceId};
use noetaxis_daemon::state_dir::LOCK_FILE;
use noetaxis_daemon::store::{DATABASE_FILE, SCHEMA_VERSION};
use noetaxis_protocol::local::{ADDRESS_FILE, TOKEN_FILE};
use rusqlite::{Connection, OpenFlags};

use scratch_support::Scratch;

/// How long the harness waits for a line or an exit before it fails the
/// test.
const DEADLINE: Duration = Duration::from_secs(120);

/// Starts the shell command's last word, `exec "$0" "$@"`, under umask 000,
/// after creating the file named by `NOETAXIS_TEST_PROBE` to show the umask
/// took effect.
const PERMISSIVE: &str = "umask 000; : > \"$NOETAXIS_TEST_PROBE\"; exec \"$0\" \"$@\"";

/// A fresh directory for one test, under the target tmp dir, that no other
/// test or run uses; nothing exists inside it.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-process", test);
    fs::create_dir(&dir).unwrap();
    dir
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn side_file(database: &Path, suffix: &str) -> PathBuf {
    let mut path = database.as_os_str().to_owned();
    path.push(suffix);
    PathBuf::from(path)
}

/// `noetaxisd --state-dir <state_dir> <args>`, with the state directory
/// variable removed.
fn noetaxisd(state_dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_noetaxisd"));
    command
        .arg("--state-dir")
        .arg(state_dir)
        .args(args)
        .env_remove("NOETAXIS_STATE_DIR");
    command
}

/// The same command started through `sh` under umask 000, creating `probe`
/// first.
fn permissive(state_dir: &Path, args: &[&str], probe: &Path) -> Command {
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(PERMISSIVE)
        .arg(env!("CARGO_BIN_EXE_noetaxisd"))
        .arg("--state-dir")
        .arg(state_dir)
        .args(args)
        .env_remove("NOETAXIS_STATE_DIR")
        .env("NOETAXIS_TEST_PROBE", probe);
    command
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// The stdout lines of a command that must succeed without writing to
/// stderr.
fn succeeded(output: Output, what: &str) -> Vec<String> {
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{what}: {stderr}");
    assert!(stderr.is_empty(), "{what}: {stderr}");
    text(&output.stdout).lines().map(str::to_owned).collect()
}

/// The stdout lines of the administrative command `args` on `state_dir`,
/// which must succeed.
fn admin(state_dir: &Path, args: &[&str]) -> Vec<String> {
    succeeded(
        noetaxisd(state_dir, args).output().unwrap(),
        &format!("{args:?}"),
    )
}

/// The one `error:` line of the administrative command `args` on
/// `state_dir`, which must fail with exit status 1 and print nothing on
/// stdout.
fn admin_error(state_dir: &Path, args: &[&str]) -> String {
    let output = noetaxisd(state_dir, args).output().unwrap();
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
    assert!(
        output.stdout.is_empty(),
        "{args:?}: {}",
        text(&output.stdout)
    );
    assert_one_error_line(&stderr);
    stderr.trim_end().to_owned()
}

fn assert_one_error_line(stderr: &str) {
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(stderr.starts_with("error: "), "{stderr}");
    assert!(stderr.ends_with('\n'), "{stderr}");
}

/// The ID and sequence number of the answer `ok <id> seq=<n>`.
fn parse_ack(line: &str) -> (String, u64) {
    let rest = line
        .strip_prefix("ok ")
        .unwrap_or_else(|| panic!("not a commit: {line}"));
    let (id, seq) = rest.split_once(' ').unwrap();
    let seq = seq
        .strip_prefix("seq=")
        .unwrap_or_else(|| panic!("no seq: {line}"));
    (id.to_owned(), seq.parse().unwrap())
}

/// The administrative command `args` that commits, as its ID and sequence
/// number.
fn admin_commit(state_dir: &Path, args: &[&str]) -> (String, u64) {
    let lines = admin(state_dir, args);
    assert_eq!(lines.len(), 1, "{args:?}: {lines:?}");
    parse_ack(&lines[0])
}

/// How a process that was not killed ended.
struct Exited {
    status: ExitStatus,
    stdout: Vec<String>,
    stderr: String,
}

/// A `noetaxisd run` child, killed and waited for when dropped.
struct Daemon {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: Receiver<String>,
    stderr: Receiver<String>,
    state_dir: PathBuf,
}

impl Daemon {
    /// Spawns `noetaxisd run` on `state_dir` with stdin piped.
    fn spawn(state_dir: &Path) -> Self {
        Self::spawn_command(noetaxisd(state_dir, &["run"]), state_dir, true)
    }

    /// Spawns `noetaxisd run` on `state_dir` and waits for its readiness
    /// line.
    fn start(state_dir: &Path) -> Self {
        let daemon = Self::spawn(state_dir);
        daemon.expect_ready();
        daemon
    }

    /// Spawns `command` with stdout and stderr piped, and stdin piped or
    /// closed.
    fn spawn_command(mut command: Command, state_dir: &Path, stdin: bool) -> Self {
        let mut child = command
            .stdin(if stdin { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (line_sender, stdout_lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if line_sender.send(line).is_err() {
                    break;
                }
            }
        });
        let mut stderr = child.stderr.take().unwrap();
        let (text_sender, stderr_text) = mpsc::channel();
        thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            let _ = text_sender.send(text);
        });
        Self {
            stdin: child.stdin.take(),
            child,
            stdout: stdout_lines,
            stderr: stderr_text,
            state_dir: state_dir.to_path_buf(),
        }
    }

    /// Reads the readiness line, which names a loopback address with the
    /// port the operating system chose and the state directory, and
    /// returns the address.
    fn expect_ready(&self) -> SocketAddr {
        let line = self.line("the readiness line");
        let address = line
            .strip_prefix("noetaxisd ready listen=")
            .and_then(|rest| rest.split_once(' '))
            .and_then(|(address, _)| address.parse::<SocketAddr>().ok())
            .unwrap_or_else(|| panic!("not a readiness line: {line}"));
        assert!(address.ip().is_loopback(), "{line}");
        assert_ne!(address.port(), 0, "{line}");
        assert_eq!(line, readiness_line(address, &self.state_dir));
        address
    }

    /// The next stdout line.
    fn line(&self, what: &str) -> String {
        match self.stdout.recv_timeout(DEADLINE) {
            Ok(line) => line,
            Err(RecvTimeoutError::Timeout) => panic!("no {what} within {DEADLINE:?}"),
            Err(RecvTimeoutError::Disconnected) => panic!(
                "noetaxisd closed its stdout before {what}; stderr: {}",
                self.stderr.recv_timeout(DEADLINE).unwrap_or_default()
            ),
        }
    }

    /// Writes the command line `command` without waiting for its answer.
    fn write(&mut self, command: &str) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{command}").unwrap();
        stdin.flush().unwrap();
    }

    /// Sends the command line `command` and returns its answer.
    fn send(&mut self, command: &str) -> String {
        self.write(command);
        self.line(&format!("the answer to `{command}`"))
    }

    /// Sends `command`, which must commit, and returns its ID and sequence
    /// number.
    fn commit(&mut self, command: &str) -> (String, u64) {
        parse_ack(&self.send(command))
    }

    /// Closes stdin and waits for the process to end by itself.
    fn exit(mut self) -> Exited {
        drop(self.stdin.take());
        let deadline = Instant::now() + DEADLINE;
        let mut stdout = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.stdout.recv_timeout(left) {
                Ok(line) => stdout.push(line),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    panic!("noetaxisd did not exit within {DEADLINE:?}; stdout: {stdout:?}")
                }
            }
        }
        let stderr = self.stderr.recv_timeout(DEADLINE).unwrap();
        let status = self.child.wait().unwrap();
        Exited {
            status,
            stdout,
            stderr,
        }
    }

    /// Kills the process with SIGKILL, with no chance to clean up, and waits
    /// for it.
    fn kill(mut self) -> ExitStatus {
        self.child.kill().unwrap();
        self.child.wait().unwrap()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Checks that a daemon holds the lock of `state_dir`.
fn assert_locked(state_dir: &Path) {
    let lock = File::open(state_dir.join(LOCK_FILE)).unwrap();
    assert!(
        matches!(lock.try_lock(), Err(TryLockError::WouldBlock)),
        "the lock of {} is free",
        state_dir.display()
    );
}

/// `workspace show <id>` on `state_dir`.
fn show(state_dir: &Path, id: &str) -> Vec<String> {
    admin(state_dir, &["workspace", "show", id])
}

#[test]
fn readiness_comes_only_after_the_store_is_migrated_and_locked() {
    let dir = scratch("readiness");
    let state_dir = dir.join("state");
    let mut daemon = Daemon::spawn(&state_dir);
    daemon.expect_ready();

    assert_eq!(mode(&state_dir), 0o700);
    assert_locked(&state_dir);
    let database = state_dir.join(DATABASE_FILE);
    let connection =
        Connection::open_with_flags(&database, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let version: i64 = connection
        .query_row("SELECT max(version) FROM schema_migrations", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(version, i64::from(SCHEMA_VERSION));
    let journal_mode: String = connection
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .unwrap();
    assert_eq!(journal_mode, "wal");
    drop(connection);

    let (id, seq) = daemon.commit("workspace create First");
    assert!(id.starts_with("ws_"), "{id}");
    assert_eq!(seq, 1);
}

#[test]
fn commits_of_a_daemon_survive_its_sigkill_and_a_restart_shows_them_unchanged() {
    let dir = scratch("sigkill");
    let state_dir = dir.join("state");
    let mut daemon = Daemon::start(&state_dir);

    let (alpha, seq) = daemon.commit("workspace create Alpha");
    assert_eq!(seq, 1);
    let (beta, seq) = daemon.commit("workspace create Beta");
    assert_eq!(seq, 1);
    let (first, seq) = daemon.commit(&format!("session create {alpha}"));
    assert_eq!(seq, 2);
    let (second, seq) = daemon.commit(&format!("session create {alpha}"));
    assert_eq!(seq, 3);
    let (closed, seq) = daemon.commit(&format!("session close {first}"));
    assert_eq!((closed.as_str(), seq), (first.as_str(), 4));
    let (renamed, seq) = daemon.commit(&format!("workspace rename {beta} Gamma"));
    assert_eq!((renamed.as_str(), seq), (beta.as_str(), 2));
    let (third, seq) = daemon.commit(&format!("session create {beta}"));
    assert_eq!(seq, 3);

    let expected_alpha = vec![
        format!("workspace {alpha} seq=4 name=Alpha"),
        format!("session {first} closed"),
        format!("session {second} open"),
        format!("event 1 workspace.created {alpha}"),
        format!("event 2 session.created {first}"),
        format!("event 3 session.created {second}"),
        format!("event 4 session.closed {first}"),
    ];
    let expected_beta = vec![
        format!("workspace {beta} seq=3 name=Gamma"),
        format!("session {third} open"),
        format!("event 1 workspace.created {beta}"),
        format!("event 2 workspace.renamed {beta}"),
        format!("event 3 session.created {third}"),
    ];

    // The commits are still in the WAL of the daemon's open store when it
    // is killed.
    let wal = side_file(&state_dir.join(DATABASE_FILE), "-wal");
    assert!(fs::metadata(&wal).unwrap().len() > 0);
    let status = daemon.kill();
    assert_eq!(status.signal(), Some(9), "{status:?}");

    let mut restarted = Daemon::start(&state_dir);
    assert_eq!(
        admin(&state_dir, &["workspace", "list"]),
        [
            format!("workspace {alpha} seq=4 name=Alpha"),
            format!("workspace {beta} seq=3 name=Gamma"),
        ]
    );
    assert_eq!(show(&state_dir, &alpha), expected_alpha);
    assert_eq!(show(&state_dir, &beta), expected_beta);

    // The restarted daemon continues each workspace's sequence.
    let (_, seq) = restarted.commit(&format!("session create {alpha}"));
    assert_eq!(seq, 5);
    let (_, seq) = restarted.commit(&format!("session close {second}"));
    assert_eq!(seq, 6);
}

#[test]
fn a_second_daemon_on_a_held_state_directory_exits_with_one_error_line() {
    let dir = scratch("second-daemon");
    let state_dir = dir.join("state");
    let mut first = Daemon::start(&state_dir);
    let (workspace, seq) = first.commit("workspace create Held");
    assert_eq!(seq, 1);

    let refused = |what: &str| {
        let second =
            Daemon::spawn_command(noetaxisd(&state_dir, &["run"]), &state_dir, false).exit();
        assert_eq!(second.status.code(), Some(1), "{what}: {}", second.stderr);
        assert!(second.stdout.is_empty(), "{what}: {:?}", second.stdout);
        assert_one_error_line(&second.stderr);
        assert_eq!(
            second.stderr.trim_end(),
            format!(
                "error: another noetaxisd holds the state directory {}",
                state_dir.display()
            ),
            "{what}"
        );
    };
    refused("while the first daemon reads commands");

    // The first daemon still answers.
    let (_, seq) = first.commit(&format!("workspace rename {workspace} Still held"));
    assert_eq!(seq, 2);

    // The end of its stdin does not stop the first daemon: it still holds
    // the state directory.
    drop(first.stdin.take());
    refused("after the first daemon's stdin ended");
    assert!(first.child.try_wait().unwrap().is_none());
    assert_eq!(
        admin(&state_dir, &["workspace", "list"]),
        [format!("workspace {workspace} seq=2 name=Still held")]
    );
}

#[test]
fn run_refuses_a_newer_schema_store_with_one_error_line_and_unchanged_bytes() {
    let dir = scratch("newer-schema");
    let state_dir = dir.join("state");
    fs::create_dir_all(&state_dir).unwrap();
    let database = state_dir.join(DATABASE_FILE);
    let newer = i64::from(SCHEMA_VERSION) + 1;
    let connection = Connection::open(&database).unwrap();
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
            [newer],
        )
        .unwrap();
    drop(connection);
    let before = fs::read(&database).unwrap();

    let exited = Daemon::spawn_command(noetaxisd(&state_dir, &["run"]), &state_dir, false).exit();
    assert_eq!(exited.status.code(), Some(1), "{}", exited.stderr);
    assert!(exited.stdout.is_empty(), "{:?}", exited.stdout);
    assert_one_error_line(&exited.stderr);
    for expected in [
        database.display().to_string(),
        format!("schema version {newer}"),
        format!("version {SCHEMA_VERSION} that this noetaxisd supports"),
    ] {
        assert!(exited.stderr.contains(&expected), "{}", exited.stderr);
    }
    assert_eq!(fs::read(&database).unwrap(), before);
    assert!(!side_file(&database, "-wal").exists());
}

#[test]
fn state_files_are_owner_only_under_a_permissive_umask() {
    let dir = scratch("permissions");
    let state_dir = dir.join("state");
    let probe = dir.join("umask-probe");
    let mut daemon =
        Daemon::spawn_command(permissive(&state_dir, &["run"], &probe), &state_dir, true);
    daemon.expect_ready();
    // The shell that became the daemon had umask 000.
    assert_eq!(mode(&probe), 0o666);

    let (workspace, _) = daemon.commit("workspace create Private");
    daemon.commit(&format!("session create {workspace}"));

    let database = state_dir.join(DATABASE_FILE);
    assert_eq!(mode(&state_dir), 0o700);
    for file in [
        database.clone(),
        side_file(&database, "-wal"),
        side_file(&database, "-shm"),
        state_dir.join(LOCK_FILE),
        state_dir.join(ADDRESS_FILE),
        state_dir.join(TOKEN_FILE),
    ] {
        assert!(file.exists(), "{}", file.display());
        assert_eq!(mode(&file), 0o600, "{}", file.display());
    }

    let backup = dir.join("backup.sqlite3");
    let backup_probe = dir.join("backup-umask-probe");
    let output = permissive(
        &state_dir,
        &["backup", backup.to_str().unwrap()],
        &backup_probe,
    )
    .output()
    .unwrap();
    assert_eq!(
        succeeded(output, "backup"),
        [format!("ok {}", backup.display())]
    );
    assert_eq!(mode(&backup_probe), 0o666);
    assert_eq!(mode(&backup), 0o600);

    let (_, seq) = daemon.commit(&format!("session create {workspace}"));
    assert_eq!(seq, 3);
}

#[test]
fn workspace_and_session_commands_work_end_to_end_and_persist_across_processes() {
    let dir = scratch("commands");
    let state_dir = dir.join("state");

    assert!(admin(&state_dir, &["workspace", "list"]).is_empty());
    let (alpha, seq) = admin_commit(&state_dir, &["workspace", "create", "Alpha"]);
    assert!(alpha.starts_with("ws_"), "{alpha}");
    assert_eq!(seq, 1);
    let (twin, seq) = admin_commit(&state_dir, &["workspace", "create", "Alpha"]);
    assert_ne!(twin, alpha);
    assert_eq!(seq, 1);
    assert_eq!(
        admin(&state_dir, &["workspace", "list"]),
        [
            format!("workspace {alpha} seq=1 name=Alpha"),
            format!("workspace {twin} seq=1 name=Alpha"),
        ]
    );

    assert_eq!(
        admin_commit(&state_dir, &["workspace", "rename", &alpha, "Alpha prime"]),
        (alpha.clone(), 2)
    );
    assert_eq!(
        admin(&state_dir, &["workspace", "rename", &alpha, "Alpha prime"]),
        [format!("ok {alpha} unchanged")]
    );

    let (first, seq) = admin_commit(&state_dir, &["session", "create", &alpha]);
    assert!(first.starts_with("ses_"), "{first}");
    assert_eq!(seq, 3);
    let (second, seq) = admin_commit(&state_dir, &["session", "create", &alpha]);
    assert_eq!(seq, 4);
    assert_eq!(
        admin_commit(&state_dir, &["session", "close", &first]),
        (first.clone(), 5)
    );
    assert_eq!(
        admin(&state_dir, &["session", "list", &alpha]),
        [
            format!("session {first} closed"),
            format!("session {second} open"),
        ]
    );
    assert!(admin(&state_dir, &["session", "list", &twin]).is_empty());
    assert_eq!(
        show(&state_dir, &alpha),
        [
            format!("workspace {alpha} seq=5 name=Alpha prime"),
            format!("session {first} closed"),
            format!("session {second} open"),
            format!("event 1 workspace.created {alpha}"),
            format!("event 2 workspace.renamed {alpha}"),
            format!("event 3 session.created {first}"),
            format!("event 4 session.created {second}"),
            format!("event 5 session.closed {first}"),
        ]
    );

    let unknown_workspace = WorkspaceId::mint().unwrap().to_string();
    let unknown_session = SessionId::mint().unwrap().to_string();
    for (args, expected) in [
        (
            vec!["session", "close", first.as_str()],
            format!("session {first} is already closed"),
        ),
        (
            vec!["session", "close", unknown_session.as_str()],
            format!("no session has the ID {unknown_session}"),
        ),
        (
            vec!["session", "create", unknown_workspace.as_str()],
            format!("no workspace has the ID {unknown_workspace}"),
        ),
        (
            vec!["session", "list", unknown_workspace.as_str()],
            format!("no workspace has the ID {unknown_workspace}"),
        ),
        (
            vec!["workspace", "show", unknown_workspace.as_str()],
            format!("no workspace has the ID {unknown_workspace}"),
        ),
        (
            vec!["workspace", "rename", unknown_workspace.as_str(), "Name"],
            format!("no workspace has the ID {unknown_workspace}"),
        ),
        (
            vec!["workspace", "create", " "],
            "a workspace name cannot be empty".to_owned(),
        ),
        (
            vec!["session", "close", "not-an-id"],
            "is not a session ID".to_owned(),
        ),
        (
            vec!["workspace", "show", first.as_str()],
            "its prefix names another kind".to_owned(),
        ),
    ] {
        let line = admin_error(&state_dir, &args);
        assert!(line.contains(&expected), "{args:?}: {line}");
    }

    // A daemon on the same state directory sees what the commands committed,
    // and the commands work beside it.
    let mut daemon = Daemon::start(&state_dir);
    assert_eq!(
        daemon.send(&format!("session close {first}")),
        format!("error: session {first} is already closed")
    );
    assert_eq!(
        daemon.send(&format!("session create {unknown_workspace}")),
        format!("error: no workspace has the ID {unknown_workspace}")
    );
    let answer = daemon.send("workspace remove x");
    assert!(answer.starts_with("error: unknown command"), "{answer}");
    let (third, seq) = daemon.commit(&format!("session create {alpha}"));
    assert_eq!(seq, 6);
    let (beside, seq) = admin_commit(&state_dir, &["workspace", "create", "Beside"]);
    assert_eq!(seq, 1);
    let (_, seq) = daemon.commit(&format!("session create {beside}"));
    assert_eq!(seq, 2);
    assert_eq!(
        daemon.commit(&format!("workspace rename {alpha} Alpha again")),
        (alpha.clone(), 7)
    );
    drop(daemon);

    // A new process lists all of it.
    assert_eq!(
        admin(&state_dir, &["workspace", "list"]),
        [
            format!("workspace {alpha} seq=7 name=Alpha again"),
            format!("workspace {twin} seq=1 name=Alpha"),
            format!("workspace {beside} seq=2 name=Beside"),
        ]
    );
    assert_eq!(
        admin(&state_dir, &["session", "list", &alpha]),
        [
            format!("session {first} closed"),
            format!("session {second} open"),
            format!("session {third} open"),
        ]
    );
}

#[test]
fn an_online_backup_taken_while_the_daemon_commits_restores_with_the_same_ids_and_seqs() {
    const BURST: usize = 300;
    let dir = scratch("backup");
    let state_dir = dir.join("state");
    let mut daemon = Daemon::start(&state_dir);

    let (alpha, _) = daemon.commit("workspace create Alpha");
    let (beta, _) = daemon.commit("workspace create Beta");
    let (open, _) = daemon.commit(&format!("session create {beta}"));
    let (closed, _) = daemon.commit(&format!("session create {beta}"));
    daemon.commit(&format!("session close {closed}"));
    daemon.commit(&format!("workspace rename {beta} Beta renamed"));
    let (_, acked_before) = daemon.commit(&format!("session create {alpha}"));
    assert_eq!(acked_before, 2);
    let beta_before = show(&state_dir, &beta);
    assert_eq!(
        beta_before[0],
        format!("workspace {beta} seq=5 name=Beta renamed")
    );

    // The daemon commits a burst of sessions while the backup runs.
    for _ in 0..BURST {
        daemon.write(&format!("session create {alpha}"));
    }
    parse_ack(&daemon.line("the first answer of the burst"));
    let backup = dir.join("backup.sqlite3");
    assert_eq!(
        admin(&state_dir, &["backup", backup.to_str().unwrap()]),
        [format!("ok {}", backup.display())]
    );
    let mut last = 0;
    for index in 1..BURST {
        let (_, seq) = parse_ack(&daemon.line(&format!("answer {index} of the burst")));
        last = seq;
    }
    assert_eq!(last, acked_before + BURST as u64);
    // The daemon is still usable after the backup.
    let (_, seq) = daemon.commit(&format!("session create {alpha}"));
    assert_eq!(seq, last + 1);
    let alpha_now = show(&state_dir, &alpha);

    // Restore: the backup becomes the store of a fresh state directory.
    let restored_dir = dir.join("restored");
    fs::create_dir_all(&restored_dir).unwrap();
    fs::copy(&backup, restored_dir.join(DATABASE_FILE)).unwrap();
    let mut restored = Daemon::start(&restored_dir);

    assert_eq!(show(&restored_dir, &beta), beta_before);
    assert!(beta_before.contains(&format!("session {open} open")));
    assert!(beta_before.contains(&format!("session {closed} closed")));

    // Alpha holds exactly what was committed up to some sequence number at
    // least as late as the last answer before the backup started.
    let alpha_restored = show(&restored_dir, &alpha);
    let (_, seq) = alpha_restored[0].split_once(" seq=").unwrap();
    let restored_seq: u64 = seq.split_once(' ').unwrap().0.parse().unwrap();
    assert!(
        (acked_before..=last).contains(&restored_seq),
        "{restored_seq}"
    );
    let events = |lines: &[String]| -> Vec<String> {
        lines
            .iter()
            .filter(|line| line.starts_with("event "))
            .cloned()
            .collect()
    };
    let sessions = |lines: &[String]| -> Vec<String> {
        lines
            .iter()
            .filter(|line| line.starts_with("session "))
            .cloned()
            .collect()
    };
    let restored_events = events(&alpha_restored);
    let restored_count = usize::try_from(restored_seq).unwrap();
    assert_eq!(restored_events, events(&alpha_now)[..restored_count]);
    let restored_sessions = sessions(&alpha_restored);
    assert_eq!(restored_sessions.len(), restored_count - 1);
    assert_eq!(
        restored_sessions,
        sessions(&alpha_now)[..restored_sessions.len()]
    );

    // The restored store goes on from where the backup ends; the original
    // daemon is unaffected.
    let (_, seq) = restored.commit(&format!("session create {alpha}"));
    assert_eq!(seq, restored_seq + 1);
    let (_, seq) = daemon.commit(&format!("session close {open}"));
    assert_eq!(seq, 6);
}
