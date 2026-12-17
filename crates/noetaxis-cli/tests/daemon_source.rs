//! `noetaxis daemon source` end to end: the built `noetaxis` binary against a
//! real `noetaxisd run` over its loopback listener.
//!
//! The daemon is the `noetaxisd` binary next to the `noetaxis` binary under
//! test, which `cargo test --workspace` builds with it.
//! When it is absent, as in `cargo test -p noetaxis-cli` alone, these tests
//! skip with a notice, and they fail instead when `CI` is set, as
//! tests/daemon_client.rs does.
//!
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, listening on a port the operating system chose, with
//! the owner-only file secret backend (`NOETAXIS_SECRET_BACKEND=file`), so no
//! test touches an OS keyring.
//! The sources are the committed fixtures, read in place: the CSV files of
//! the oracle in fixtures/data and the core's SQLite fixture.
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
use std::time::Duration;

use scratch_support::Scratch;

/// How long a test waits for a line before it fails.
const DEADLINE: Duration = Duration::from_secs(120);

/// A password that must never be printed.
const MARKER: &str = "cli-source-pw-5e2b";

/// The `noetaxisd` binary next to the `noetaxis` binary under test, or `None`
/// when it is absent outside CI.
fn noetaxisd() -> Option<PathBuf> {
    let path = Path::new(env!("CARGO_BIN_EXE_noetaxis")).with_file_name("noetaxisd");
    if path.is_file() {
        return Some(path);
    }
    if std::env::var_os("CI").is_some_and(|value| !value.is_empty()) {
        panic!(
            "{} is not built, and CI is set, so the daemon source tests cannot be skipped; run \
             them with `cargo test --workspace`, which builds noetaxisd",
            path.display()
        );
    }
    // Written to the stderr handle rather than with eprintln!, which the test
    // harness captures, so the notice shows in a normal `cargo test` run.
    static NOTICE: Once = Once::new();
    NOTICE.call_once(|| {
        let notice = format!(
            "notice: {} is not built, so the daemon source tests are skipped; run them with \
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
    let dir = scratch_support::scratch("noetaxis-cli-daemon-source", test);
    fs::create_dir(&dir).unwrap();
    dir
}

/// The repository's root directory, canonical.
fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

/// The absolute path of the CSV fixtures, whose known relationships are
/// payments.user_id->users.id and events.user_id->users.id.
fn csv_dir() -> String {
    repository()
        .join("fixtures/data")
        .to_str()
        .unwrap()
        .to_owned()
}

/// The absolute path of the core's SQLite fixture.
fn sqlite_file() -> String {
    repository()
        .join("crates/noetaxis-core/tests/fixtures/sample.db")
        .to_str()
        .unwrap()
        .to_owned()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn lines(bytes: &[u8]) -> Vec<String> {
    text(bytes).lines().map(str::to_owned).collect()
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
}

impl Daemon {
    /// Starts `noetaxisd run` on `state_dir` with an ephemeral loopback port
    /// and the file secret backend, and waits for its readiness line.
    fn start(binary: &Path, state_dir: &Path) -> Self {
        let mut child = Command::new(binary)
            .arg("--state-dir")
            .arg(state_dir)
            .args(["run", "--listen", "127.0.0.1:0"])
            .env_remove("NOETAXIS_STATE_DIR")
            .env_remove("NOETAXIS_EVENT_RETENTION")
            .env_remove("NOETAXIS_EVENT_BUFFER")
            .env_remove("NOETAXIS_LOG_LEVEL")
            .env_remove("PGPASSWORD")
            .env("NOETAXIS_SECRET_BACKEND", "file")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let lines = lines_of(&mut child);
        let readiness = next_line(&lines, "readiness");
        assert!(
            readiness.starts_with("noetaxisd ready listen="),
            "not a readiness line: {readiness}"
        );
        Self {
            child,
            binary: binary.to_path_buf(),
            state_dir: state_dir.to_path_buf(),
        }
    }

    /// The `event <SEQ> <TYPE> <SUBJECT_ID>` lines of the workspace's events,
    /// as the daemon's administrative command prints them from the store.
    fn events(&self, workspace_id: &str) -> Vec<String> {
        let output = Command::new(&self.binary)
            .arg("--state-dir")
            .arg(&self.state_dir)
            .args(["workspace", "show", workspace_id])
            .env_remove("NOETAXIS_STATE_DIR")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        lines(&output.stdout)
            .into_iter()
            .filter(|line| line.starts_with("event "))
            .collect()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `noetaxis daemon --state-dir <state_dir> <args>` in the repository's root
/// directory, run to its end.
fn client(state_dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .arg("daemon")
        .arg("--state-dir")
        .arg(state_dir)
        .args(args)
        .current_dir(repository())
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

/// Creates a workspace and returns its ID.
fn workspace(state_dir: &Path, name: &str) -> String {
    let printed = success(
        state_dir,
        &["workspace", "create", name, "--idempotency-key", "w1"],
    );
    ok(&printed[0]).0
}

/// The `workspace <ID> seq=<LAST_SEQ> name=<NAME>` line of `workspace_id`.
fn workspace_line(state_dir: &Path, workspace_id: &str) -> String {
    success(state_dir, &["workspace", "show", workspace_id])
        .into_iter()
        .next()
        .unwrap()
}

/// Registers a source with the extra arguments `extra` and returns its ID,
/// its sequence number and its source line.
fn register(
    state_dir: &Path,
    workspace_id: &str,
    name: &str,
    location: &str,
    extra: &[&str],
) -> (String, u64, String) {
    let mut args = vec!["source", "register", workspace_id, name, location];
    args.extend_from_slice(extra);
    let printed = success(state_dir, &args);
    assert_eq!(printed.len(), 2, "{args:?}: {printed:?}");
    let (id, seq) = ok(&printed[0]);
    assert!(id.starts_with("src_"), "{id}");
    (id, seq, printed[1].clone())
}

#[test]
fn the_help_lists_the_five_source_subcommands() {
    let output = Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .args(["daemon", "--help"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert!(text(&output.stdout).contains("source"));

    let output = Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .args(["daemon", "source", "--help"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let help = text(&output.stdout);
    for command in ["register", "list", "show", "remove", "discover"] {
        assert!(
            help.lines()
                .any(|line| line.trim_start().starts_with(&format!("{command} "))),
            "{command}: {help}"
        );
    }
    let output = Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .args(["daemon", "source", "register", "--help"])
        .output()
        .unwrap();
    let help = text(&output.stdout);
    for flag in [
        "--kind",
        "--password-env",
        "--password-file",
        "--idempotency-key",
    ] {
        assert!(help.contains(flag), "{flag}: {help}");
    }
}

#[test]
fn sources_are_registered_listed_shown_and_removed_with_their_events() {
    let Some(binary) = noetaxisd() else { return };
    let dir = scratch("crud");
    let state = dir.join("state");
    let daemon = Daemon::start(&binary, &state);
    let workspace = workspace(&state, "sources");
    assert_eq!(
        success(&state, &["source", "list", &workspace]),
        Vec::<String>::new()
    );

    // A relative path is made absolute against the client's directory, the
    // repository's root, and a directory needs its kind.
    let (activity, seq, activity_line) = register(
        &state,
        &workspace,
        "activity",
        "fixtures/data",
        &["--kind", "csv", "--idempotency-key", "r1"],
    );
    assert_eq!(seq, 2);
    assert_eq!(
        activity_line,
        format!("source {activity} csv name=activity location={}", csv_dir())
    );
    // A SQLite file's kind is detected from its header.
    let (shop, seq, shop_line) = register(
        &state,
        &workspace,
        "shop",
        &sqlite_file(),
        &["--idempotency-key", "r2"],
    );
    assert_eq!(seq, 3);
    assert_eq!(
        shop_line,
        format!("source {shop} sqlite name=shop location={}", sqlite_file())
    );
    assert_eq!(
        success(&state, &["source", "list", &workspace]),
        [activity_line.clone(), shop_line.clone()]
    );
    // Before any discovery, show prints the source line alone.
    assert_eq!(success(&state, &["source", "show", &shop]), [shop_line]);

    let removed = success(
        &state,
        &["source", "remove", &shop, "--idempotency-key", "d1"],
    );
    assert_eq!(removed, [format!("ok {shop} seq=4")]);
    assert_eq!(
        success(&state, &["source", "list", &workspace]),
        [activity_line]
    );
    assert_eq!(
        daemon.events(&workspace),
        [
            format!("event 1 workspace.created {workspace}"),
            format!("event 2 source.registered {activity}"),
            format!("event 3 source.registered {shop}"),
            format!("event 4 source.removed {shop}"),
        ]
    );
    let error = failure(&state, &["source", "show", &shop]);
    assert!(error.starts_with("error: unknown_source: "), "{error}");
    let error = failure(&state, &["source", "list", "ws_unknown"]);
    assert!(error.starts_with("error: unknown_workspace: "), "{error}");
}

#[test]
fn the_same_idempotency_key_twice_returns_the_same_id_and_seq() {
    let Some(binary) = noetaxisd() else { return };
    let dir = scratch("idempotency");
    let state = dir.join("state");
    let daemon = Daemon::start(&binary, &state);
    let workspace = workspace(&state, "retries");

    // Without a key, the client draws one and prints it first.
    let printed = success(
        &state,
        &["source", "register", &workspace, "shop", &sqlite_file()],
    );
    assert_eq!(printed.len(), 3, "{printed:?}");
    let key = printed[0]
        .strip_prefix("idempotency-key ")
        .unwrap_or_else(|| panic!("no key line: {printed:?}"))
        .to_owned();
    let retried = success(
        &state,
        &[
            "source",
            "register",
            &workspace,
            "shop",
            &sqlite_file(),
            "--idempotency-key",
            &key,
        ],
    );
    assert_eq!(retried, printed[1..]);
    let (shop, seq) = ok(&printed[1]);
    assert_eq!(seq, 2);

    let discover = ["source", "discover", &shop, "--idempotency-key", "x1"];
    let discovered = success(&state, &discover);
    assert_eq!(success(&state, &discover), discovered);
    assert!(
        discovered[0].starts_with(&format!("ok {shop} seq=3 revision=1 tables=")),
        "{discovered:?}"
    );

    let remove = ["source", "remove", &shop, "--idempotency-key", "d1"];
    let removed = success(&state, &remove);
    assert_eq!(removed, [format!("ok {shop} seq=4")]);
    assert_eq!(success(&state, &remove), removed);

    // One source, and one event per change.
    assert_eq!(
        daemon.events(&workspace),
        [
            format!("event 1 workspace.created {workspace}"),
            format!("event 2 source.registered {shop}"),
            format!("event 3 source.discovered {shop}"),
            format!("event 4 source.removed {shop}"),
        ]
    );
    // The same key for another request is refused.
    let error = failure(
        &state,
        &[
            "source",
            "register",
            &workspace,
            "other",
            &sqlite_file(),
            "--idempotency-key",
            &key,
        ],
    );
    assert!(
        error.starts_with("error: idempotency_key_reused: "),
        "{error}"
    );
}

#[test]
fn refused_registrations_print_one_error_line_and_change_nothing() {
    let Some(binary) = noetaxisd() else { return };
    let dir = scratch("refusals");
    let state = dir.join("state");
    let daemon = Daemon::start(&binary, &state);
    let workspace = workspace(&state, "refusals");
    let (shop, _, _) = register(
        &state,
        &workspace,
        "shop",
        &sqlite_file(),
        &["--idempotency-key", "r1"],
    );
    let sources = success(&state, &["source", "list", &workspace]);
    let workspace_before = workspace_line(&state, &workspace);
    let missing = dir.join("missing.csv");
    let missing = missing.to_str().unwrap();
    let marked = format!("postgres://reader:{MARKER}@127.0.0.1:1/nothing?sslmode=disable");

    for (what, key, args, code) in [
        (
            "missing file",
            "k1",
            vec!["source", "register", &workspace, "gone", missing],
            "source_unavailable",
        ),
        (
            "duplicate name",
            "k2",
            vec!["source", "register", &workspace, "shop", &sqlite_file()],
            "source_name_taken",
        ),
        (
            "unreachable server",
            "k3",
            vec![
                "source",
                "register",
                &workspace,
                "nothing",
                "postgres://localhost:1/nothing",
            ],
            "source_unavailable",
        ),
        (
            "unreachable server with a password in its URL",
            "k4",
            vec!["source", "register", &workspace, "nothing", &marked],
            "source_unavailable",
        ),
        (
            "unknown workspace",
            "k5",
            vec![
                "source",
                "register",
                "ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
                "shop",
                &sqlite_file(),
            ],
            "unknown_workspace",
        ),
    ] {
        let mut args = args;
        args.extend(["--idempotency-key", key]);
        let error = failure(&state, &args);
        assert!(
            error.starts_with(&format!("error: {code}: ")),
            "{what}: {error}"
        );
        assert!(!error.contains(MARKER), "{what}: {error}");
        assert_eq!(
            success(&state, &["source", "list", &workspace]),
            sources,
            "{what}"
        );
        assert_eq!(
            workspace_line(&state, &workspace),
            workspace_before,
            "{what}"
        );
    }

    // A directory without its kind is refused by the client, which names the
    // flag.
    let error = failure(
        &state,
        &[
            "source",
            "register",
            &workspace,
            "activity",
            &csv_dir(),
            "--idempotency-key",
            "dir",
        ],
    );
    assert!(error.starts_with("error: "), "{error}");
    assert!(error.contains("--kind"), "{error}");

    // Usage errors exit with status 2 before anything is sent.
    for args in [
        &["source", "register", &workspace, "only-a-name"][..],
        &[
            "source",
            "register",
            &workspace,
            "ledger",
            "postgres://localhost:1/nothing",
            "--password-env",
            "PGPASS",
            "--password-file",
            "pgpass",
        ],
        &[
            "source",
            "register",
            &workspace,
            "other",
            &sqlite_file(),
            "--kind",
            "mysql",
        ],
        &["source", "discover"],
        &["source", "forget", &shop],
    ] {
        let output = client(&state, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert_eq!(text(&output.stdout), "", "{args:?}");
    }
    assert_eq!(success(&state, &["source", "list", &workspace]), sources);
    assert_eq!(workspace_line(&state, &workspace), workspace_before);
    assert_eq!(
        daemon.events(&workspace),
        [
            format!("event 1 workspace.created {workspace}"),
            format!("event 2 source.registered {shop}"),
        ]
    );
}

#[test]
fn discover_prints_its_counts_and_show_prints_the_recorded_graph() {
    let Some(binary) = noetaxisd() else { return };
    let dir = scratch("discover");
    let state = dir.join("state");
    let daemon = Daemon::start(&binary, &state);
    let workspace = workspace(&state, "discovery");
    let (activity, _, activity_line) = register(
        &state,
        &workspace,
        "activity",
        &csv_dir(),
        &["--kind", "csv", "--idempotency-key", "r1"],
    );

    let printed = success(
        &state,
        &["source", "discover", &activity, "--idempotency-key", "x1"],
    );
    assert_eq!(printed.len(), 1, "{printed:?}");
    let prefix = format!("ok {activity} seq=3 revision=1 tables=3 relationships=");
    let relationships: usize = printed[0]
        .strip_prefix(&prefix)
        .unwrap_or_else(|| panic!("not a discovery line: {}", printed[0]))
        .parse()
        .unwrap();
    assert!(relationships >= 2, "{printed:?}");

    let shown = success(&state, &["source", "show", &activity]);
    assert_eq!(shown[0], activity_line);
    assert_eq!(
        shown[1],
        format!("graph revision=1 tables=3 relationships={relationships}")
    );
    let tables: Vec<&String> = shown
        .iter()
        .filter(|line| line.starts_with("table "))
        .collect();
    assert_eq!(tables.len(), 3, "{shown:?}");
    for table in ["users", "payments", "events"] {
        assert!(
            tables
                .iter()
                .any(|line| line.ends_with(&format!(".{table}"))),
            "{table}: {shown:?}"
        );
    }
    let relationship_lines: Vec<&String> = shown
        .iter()
        .filter(|line| line.starts_with("relationship "))
        .collect();
    assert_eq!(relationship_lines.len(), relationships, "{shown:?}");
    for key in ["payments.user_id->users.id", "events.user_id->users.id"] {
        assert!(
            relationship_lines
                .iter()
                .any(|line| line.starts_with(&format!("relationship {key} "))),
            "{key}: {shown:?}"
        );
    }
    assert_eq!(shown.len(), 2 + tables.len() + relationship_lines.len());

    // A second discovery records the next revision.
    let printed = success(
        &state,
        &["source", "discover", &activity, "--idempotency-key", "x2"],
    );
    assert!(
        printed[0].starts_with(&format!("ok {activity} seq=4 revision=2 tables=3 ")),
        "{printed:?}"
    );

    // A removed or unknown source has nothing to discover.
    success(
        &state,
        &["source", "remove", &activity, "--idempotency-key", "d1"],
    );
    for source in [activity.as_str(), "src_01jfz8m7r1n5c2h3k4p5q6r7sb", "nope"] {
        let error = failure(
            &state,
            &["source", "discover", source, "--idempotency-key", "x3"],
        );
        assert!(error.starts_with("error: unknown_source: "), "{error}");
    }
    assert_eq!(
        daemon.events(&workspace),
        [
            format!("event 1 workspace.created {workspace}"),
            format!("event 2 source.registered {activity}"),
            format!("event 3 source.discovered {activity}"),
            format!("event 4 source.discovered {activity}"),
            format!("event 5 source.removed {activity}"),
        ]
    );
}

#[test]
fn the_snapshot_prints_the_sources_and_follow_prints_a_later_registration() {
    let Some(binary) = noetaxisd() else { return };
    let dir = scratch("snapshot");
    let state = dir.join("state");
    let _daemon = Daemon::start(&binary, &state);
    let workspace = workspace(&state, "snapshots");
    let (shop, _, shop_line) = register(
        &state,
        &workspace,
        "shop",
        &sqlite_file(),
        &["--idempotency-key", "r1"],
    );
    let snapshot = success(&state, &["snapshot", &workspace]);
    assert_eq!(
        snapshot,
        [
            format!("snapshot {workspace} seq=2"),
            format!("workspace {workspace} seq=2 name=snapshots"),
            shop_line.clone(),
        ]
    );

    // Following from the snapshot's sequence number prints the next
    // registration as an event with a greater number.
    let mut follower = Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .arg("daemon")
        .arg("--state-dir")
        .arg(&state)
        .args(["follow", &workspace, "--after", "2"])
        .env_remove("NOETAXIS_STATE_DIR")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let followed = lines_of(&mut follower);
    assert_eq!(
        next_line(&followed, "subscription"),
        format!("following {workspace} after=2 latest_seq=2")
    );
    let (activity, seq, activity_line) = register(
        &state,
        &workspace,
        "activity",
        &csv_dir(),
        &["--kind", "csv", "--idempotency-key", "r2"],
    );
    assert_eq!(seq, 3);
    assert_eq!(
        next_line(&followed, "event"),
        format!("event 3 source.registered {activity}")
    );
    let _ = follower.kill();
    let _ = follower.wait();

    let snapshot = success(&state, &["snapshot", &workspace]);
    assert_eq!(
        snapshot,
        [
            format!("snapshot {workspace} seq=3"),
            format!("workspace {workspace} seq=3 name=snapshots"),
            shop_line,
            activity_line,
        ]
    );
    assert!(shop.starts_with("src_"));
}
