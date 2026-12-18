//! `noetaxis daemon block`, `query` and `artifact` end to end: the built
//! `noetaxis` binary against a real `noetaxisd run` over its loopback
//! listener.
//!
//! The daemon is the `noetaxisd` binary next to the `noetaxis` binary under
//! test, which `cargo test --workspace` builds with it.
//! When it is absent, as in `cargo test -p noetaxis-cli` alone, these tests
//! skip with a notice, and they fail instead when `CI` is set, as
//! tests/daemon_source.rs does.
//!
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, listening on a port the operating system chose, with
//! the owner-only file secret backend and the default artifact caps.
//! The sources are the committed fixtures: the CSV files of fixtures/data,
//! read in place, and a copy of the core's SQLite fixture.
//! A slow statement is slow by construction (a cross join of a million by a
//! million rows in DuckDB), and every wait is for a line or a state the
//! daemon reports, polled with a generous deadline, never for a fixed time.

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

/// How long a test waits for a line or a state before it fails.
const DEADLINE: Duration = Duration::from_secs(120);

/// How long a test waits between two reads of a query's state.
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// The query over the CSV fixtures whose rows the pages are compared with.
const EVENTS: &str = "SELECT id, user_id, event_type FROM events ORDER BY id";

/// A cross join of 10^6 by 10^6 rows summed inside DuckDB: far longer than
/// any test waits, finite.
const DUCKDB_LONG: &str =
    "SELECT sum(a.i * b.i) AS total FROM range(1000000) a(i), range(1000000) b(i)";

/// The `noetaxisd` binary next to the `noetaxis` binary under test, or `None`
/// when it is absent outside CI.
fn noetaxisd() -> Option<PathBuf> {
    let path = Path::new(env!("CARGO_BIN_EXE_noetaxis")).with_file_name("noetaxisd");
    if path.is_file() {
        return Some(path);
    }
    if std::env::var_os("CI").is_some_and(|value| !value.is_empty()) {
        panic!(
            "{} is not built, and CI is set, so the daemon query tests cannot be skipped; run \
             them with `cargo test --workspace`, which builds noetaxisd",
            path.display()
        );
    }
    // Written to the stderr handle rather than with eprintln!, which the test
    // harness captures, so the notice shows in a normal `cargo test` run.
    static NOTICE: Once = Once::new();
    NOTICE.call_once(|| {
        let notice = format!(
            "notice: {} is not built, so the daemon query tests are skipped; run them with \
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
    let dir = scratch_support::scratch("noetaxis-cli-daemon-query", test);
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

/// The absolute path of the CSV fixtures.
fn csv_dir() -> String {
    repository()
        .join("fixtures/data")
        .to_str()
        .unwrap()
        .to_owned()
}

/// A copy of the core's SQLite fixture in `dir`, so no test can touch the
/// committed file.
fn sqlite_copy(dir: &Path) -> String {
    let copy = dir.join("sample.db");
    fs::copy(
        repository().join("crates/noetaxis-core/tests/fixtures/sample.db"),
        &copy,
    )
    .unwrap();
    copy.to_str().unwrap().to_owned()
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
}

impl Daemon {
    /// Starts `noetaxisd run` on `state_dir` with an ephemeral loopback port,
    /// the file secret backend and the default artifact caps, and waits for
    /// its readiness line.
    fn start(binary: &Path, state_dir: &Path) -> Self {
        let mut child = Command::new(binary)
            .arg("--state-dir")
            .arg(state_dir)
            .args(["run", "--listen", "127.0.0.1:0"])
            .env_remove("NOETAXIS_STATE_DIR")
            .env_remove("NOETAXIS_EVENT_RETENTION")
            .env_remove("NOETAXIS_EVENT_BUFFER")
            .env_remove("NOETAXIS_LOG_LEVEL")
            .env_remove("NOETAXIS_ARTIFACT_MAX_ROWS")
            .env_remove("NOETAXIS_ARTIFACT_MAX_BYTES")
            .env_remove("NOETAXIS_WORKSPACE_QUOTA_BYTES")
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
        Self { child }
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

/// The ID and the sequence number of the one `ok` line of a mutating
/// command given its idempotency key.
fn change(state_dir: &Path, args: &[&str]) -> (String, u64) {
    let printed = success(state_dir, args);
    assert_eq!(printed.len(), 1, "{args:?}: {printed:?}");
    ok(&printed[0])
}

/// A desk of one test: a workspace with an open session, on a daemon's
/// state directory.
struct Desk {
    state_dir: PathBuf,
    workspace_id: String,
    session_id: String,
    keys: u32,
}

impl Desk {
    fn open(state_dir: &Path, name: &str) -> Self {
        let (workspace_id, _) = change(
            state_dir,
            &["workspace", "create", name, "--idempotency-key", "w1"],
        );
        let (session_id, _) = change(
            state_dir,
            &[
                "session",
                "create",
                &workspace_id,
                "--idempotency-key",
                "s1",
            ],
        );
        Self {
            state_dir: state_dir.to_path_buf(),
            workspace_id,
            session_id,
            keys: 0,
        }
    }

    /// A key not used before by this desk.
    fn key(&mut self) -> String {
        self.keys += 1;
        format!("k{}", self.keys)
    }

    /// Registers a source with the extra arguments `extra` and returns its
    /// ID.
    fn register(&mut self, name: &str, location: &str, extra: &[&str]) -> String {
        let key = self.key();
        let mut args = vec![
            "source",
            "register",
            &self.workspace_id,
            name,
            location,
            "--idempotency-key",
            &key,
        ];
        args.extend_from_slice(extra);
        let printed = success(&self.state_dir, &args);
        assert_eq!(printed.len(), 2, "{printed:?}");
        ok(&printed[0]).0
    }

    /// Creates an SQL block of `sql` on `source_id` with the extra arguments
    /// `extra` and returns its ID and sequence number.
    fn sql_block(&mut self, source_id: &str, sql: &str, extra: &[&str]) -> (String, u64) {
        let key = self.key();
        let mut args = vec![
            "block",
            "create-sql",
            &self.session_id,
            "--source",
            source_id,
            "--sql",
            sql,
            "--key",
            &key,
        ];
        args.extend_from_slice(extra);
        let (id, seq) = change(&self.state_dir, &args);
        assert!(id.starts_with("blk_"), "{id}");
        (id, seq)
    }

    /// Runs the block `block_id` and returns the query's ID and the sequence
    /// number of its query.queued event.
    fn run(&mut self, block_id: &str) -> (String, u64) {
        let key = self.key();
        let (id, seq) = change(
            &self.state_dir,
            &["query", "run", block_id, "--idempotency-key", &key],
        );
        assert!(id.starts_with("qry_"), "{id}");
        (id, seq)
    }

    /// The `query show` line of `query_id`.
    fn show(&self, query_id: &str) -> String {
        let printed = success(&self.state_dir, &["query", "show", query_id]);
        assert_eq!(printed.len(), 1, "{printed:?}");
        printed.into_iter().next().unwrap()
    }

    /// The `query show` line of `query_id` once it is in `state`, polled
    /// until [`DEADLINE`]; a query that ends in another state fails the test.
    fn wait_for(&self, query_id: &str, state: &str) -> String {
        let started = Instant::now();
        loop {
            let line = self.show(query_id);
            let reached = state_of(&line);
            if reached == state {
                return line;
            }
            assert!(
                matches!(reached, "queued" | "running"),
                "query {query_id} ended before {state}: {line}"
            );
            assert!(
                started.elapsed() < DEADLINE,
                "query {query_id} is still {reached} after {DEADLINE:?}"
            );
            thread::sleep(POLL_INTERVAL);
        }
    }

    /// The last sequence number of the workspace.
    fn last_seq(&self) -> u64 {
        let printed = success(&self.state_dir, &["workspace", "show", &self.workspace_id]);
        printed[0]
            .split(' ')
            .find_map(|field| field.strip_prefix("seq="))
            .and_then(|seq| seq.parse().ok())
            .unwrap_or_else(|| panic!("not a workspace line: {}", printed[0]))
    }
}

/// The state of a `query <ID> <STATE> ...` line.
fn state_of(line: &str) -> &str {
    line.strip_prefix("query ")
        .and_then(|rest| rest.split(' ').nth(1))
        .unwrap_or_else(|| panic!("not a query line: {line}"))
}

/// The value of the field `name=` of a line, if it has one.
fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    line.split(' ')
        .find_map(|token| token.strip_prefix(name)?.strip_prefix('='))
}

/// The rows of fixtures/data/events.csv as `artifact page` prints the result
/// of [`EVENTS`]: integers bare and text as an SQL string literal.
fn events_rows() -> Vec<String> {
    let csv = fs::read_to_string(repository().join("fixtures/data/events.csv")).unwrap();
    let mut rows = csv.lines();
    assert_eq!(rows.next(), Some("id,user_id,event_type"));
    rows.map(|row| {
        let fields: Vec<&str> = row.split(',').collect();
        assert_eq!(fields.len(), 3, "{row}");
        format!("{}\t{}\t'{}'", fields[0], fields[1], fields[2])
    })
    .collect()
}

#[test]
fn the_help_lists_the_block_query_and_artifact_commands() {
    let help = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_noetaxis"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        text(&output.stdout)
    };
    let listed = |help: &str, command: &str| {
        help.lines()
            .any(|line| line.trim_start().starts_with(&format!("{command} ")))
    };
    let daemon = help(&["daemon", "--help"]);
    for command in [
        "workspace",
        "session",
        "source",
        "block",
        "query",
        "artifact",
        "attach",
        "snapshot",
        "follow",
    ] {
        assert!(listed(&daemon, command), "{command}: {daemon}");
    }
    for (group, commands) in [
        ("block", &["create-sql"][..]),
        ("query", &["run", "show", "cancel"]),
        ("artifact", &["show", "page", "delete"]),
    ] {
        let help = help(&["daemon", group, "--help"]);
        for command in commands {
            assert!(listed(&help, command), "{group} {command}: {help}");
        }
    }
    let create = help(&["daemon", "block", "create-sql", "--help"]);
    for flag in [
        "--source",
        "--sql",
        "--route",
        "--max-rows",
        "--statement-timeout-ms",
        "--idempotency-key",
    ] {
        assert!(create.contains(flag), "{flag}: {create}");
    }
    let page = help(&["daemon", "artifact", "page", "--help"]);
    for flag in ["--offset", "--limit"] {
        assert!(page.contains(flag), "{flag}: {page}");
    }
}

#[test]
fn an_sql_block_runs_and_its_artifact_is_shown_paged_and_deleted() {
    let Some(binary) = noetaxisd() else { return };
    let dir = scratch("artifact");
    let state = dir.join("state");
    let _daemon = Daemon::start(&binary, &state);
    let mut desk = Desk::open(&state, "results");
    let activity = desk.register("activity", &csv_dir(), &["--kind", "csv"]);

    // Without a key, the client draws one and prints it first.
    let printed = success(
        &state,
        &[
            "block",
            "create-sql",
            &desk.session_id,
            "--source",
            &activity,
            "--sql",
            EVENTS,
            "--max-rows",
            "1000",
            "--statement-timeout-ms",
            "60000",
        ],
    );
    assert_eq!(printed.len(), 2, "{printed:?}");
    assert!(printed[0].starts_with("idempotency-key "), "{printed:?}");
    let (block, block_seq) = ok(&printed[1]);
    assert_eq!(block_seq, 4);
    let (query, queued_seq) = desk.run(&block);
    assert_eq!(queued_seq, 5);

    let shown = desk.wait_for(&query, "completed");
    assert!(
        shown.starts_with(&format!(
            "query {query} completed block={block} source={activity} engine=duckdb artifact=art_"
        )),
        "{shown}"
    );
    assert_eq!(field(&shown, "error"), None, "{shown}");
    let artifact = field(&shown, "artifact").unwrap().to_owned();
    let table_block = field(&shown, "table_block").unwrap().to_owned();
    assert!(table_block.starts_with("blk_"), "{shown}");

    let metadata = success(&state, &["artifact", "show", &artifact]);
    let expected_head = [
        format!("artifact {artifact}"),
        format!("workspace_id {}", desk.workspace_id),
        format!("query_id {query}"),
        format!("block_id {block}"),
        "content_type application/vnd.apache.arrow.file".to_owned(),
    ];
    assert_eq!(metadata[..5], expected_head, "{metadata:?}");
    assert!(metadata[5].starts_with("created_at "), "{metadata:?}");
    assert_eq!(
        metadata[6],
        format!("source {activity} csv name=activity engine=duckdb")
    );
    assert_eq!(metadata[7], "row_count 10");
    let byte_size: u64 = metadata[8]
        .strip_prefix("byte_size ")
        .and_then(|size| size.parse().ok())
        .unwrap_or_else(|| panic!("not a byte size line: {}", metadata[8]));
    assert!(byte_size > 0);
    assert_eq!(metadata[9], "truncated false");
    assert_eq!(metadata[10], "retention keep_until_deleted");
    assert!(
        metadata[11].starts_with("execution started_at="),
        "{metadata:?}"
    );
    assert_eq!(field(&metadata[11], "max_rows"), Some("1000"));
    assert_eq!(field(&metadata[11], "statement_timeout_ms"), Some("60000"));
    // A client's query is no agent's: the provenance names its session and
    // query, and no agent.
    assert_eq!(
        metadata[12..14],
        [
            format!(
                "provenance session={} query={query} origin_block=none",
                desk.session_id
            ),
            "agent none".to_owned(),
        ]
    );
    let columns: Vec<&str> = metadata[14..]
        .iter()
        .map(|line| {
            let mut words = line.strip_prefix("column ").unwrap().split(' ');
            let name = words.next().unwrap();
            assert!(words.next().is_some_and(|data_type| !data_type.is_empty()));
            name
        })
        .collect();
    assert_eq!(columns, ["id", "user_id", "event_type"]);

    // Two pages, the second past the end of the first, equal the CSV rows in
    // order, each page with its header line.
    let header = "id\tuser_id\tevent_type";
    let first = success(
        &state,
        &[
            "artifact", "page", &artifact, "--offset", "0", "--limit", "4",
        ],
    );
    let second = success(
        &state,
        &[
            "artifact", "page", &artifact, "--offset", "4", "--limit", "100",
        ],
    );
    assert_eq!(first[0], header);
    assert_eq!(second[0], header);
    let mut paged = first[1..].to_vec();
    paged.extend_from_slice(&second[1..]);
    assert_eq!((first.len(), second.len()), (5, 7));
    assert_eq!(paged, events_rows());
    // The default page holds every row, and a page past the end the header
    // alone.
    let whole = success(&state, &["artifact", "page", &artifact]);
    assert_eq!(whole[1..], events_rows());
    assert_eq!(
        success(&state, &["artifact", "page", &artifact, "--offset", "10"]),
        [header]
    );

    // The snapshot lists the query and the artifact.
    let snapshot = success(&state, &["snapshot", &desk.workspace_id]);
    assert!(snapshot.contains(&shown), "{snapshot:?}");
    assert!(
        snapshot.contains(&format!(
            "artifact {artifact} query={query} rows=10 bytes={byte_size} truncated=false"
        )),
        "{snapshot:?}"
    );
    assert!(
        snapshot
            .iter()
            .any(|line| line.starts_with(&format!("block {table_block} table "))),
        "{snapshot:?}"
    );

    let delete = ["artifact", "delete", &artifact, "--idempotency-key", "d1"];
    let (deleted, deleted_seq) = change(&state, &delete);
    assert_eq!((deleted.as_str(), deleted_seq), (artifact.as_str(), 10));
    assert_eq!(change(&state, &delete), (artifact.clone(), 10));
    for args in [
        &["artifact", "show", &artifact][..],
        &["artifact", "page", &artifact],
        &["artifact", "delete", &artifact, "--idempotency-key", "d2"],
    ] {
        let error = failure(&state, args);
        assert!(error.starts_with("error: unknown_artifact: "), "{error}");
    }
    let snapshot = success(&state, &["snapshot", &desk.workspace_id]);
    assert!(
        !snapshot.iter().any(|line| line.starts_with("artifact ")),
        "{snapshot:?}"
    );

    // Following from 0 prints every event with the query and artifact ones.
    assert_eq!(desk.last_seq(), 10);
    let mut follower = Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .arg("daemon")
        .arg("--state-dir")
        .arg(&state)
        .args(["follow", &desk.workspace_id, "--after", "0"])
        .env_remove("NOETAXIS_STATE_DIR")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let followed = lines_of(&mut follower);
    assert_eq!(
        next_line(&followed, "subscription"),
        format!("following {} after=0 latest_seq=10", desk.workspace_id)
    );
    let events: Vec<String> = (0..10).map(|_| next_line(&followed, "event")).collect();
    let _ = follower.kill();
    let _ = follower.wait();
    assert_eq!(
        events,
        [
            format!("event 1 workspace.created {}", desk.workspace_id),
            format!("event 2 session.created {}", desk.session_id),
            format!("event 3 source.registered {activity}"),
            format!("event 4 block.created {block}"),
            format!("event 5 query.queued {query}"),
            format!("event 6 query.running {query}"),
            format!("event 7 query.completed {query}"),
            format!("event 8 artifact.created {artifact}"),
            format!("event 9 block.created {table_block}"),
            format!("event 10 artifact.deleted {artifact}"),
        ]
    );
}

#[test]
fn a_running_query_is_cancelled_and_shows_cancelled() {
    let Some(binary) = noetaxisd() else { return };
    let dir = scratch("cancel");
    let state = dir.join("state");
    let _daemon = Daemon::start(&binary, &state);
    let mut desk = Desk::open(&state, "cancels");
    let activity = desk.register("activity", &csv_dir(), &["--kind", "csv"]);
    let (block, _) = desk.sql_block(&activity, DUCKDB_LONG, &[]);
    let (query, _) = desk.run(&block);
    desk.wait_for(&query, "running");

    let cancel = ["query", "cancel", &query, "--idempotency-key", "c1"];
    let (cancelled, seq) = change(&state, &cancel);
    assert_eq!(cancelled, query);
    let shown = desk.show(&query);
    assert_eq!(
        shown,
        format!("query {query} cancelled block={block} source={activity} engine=duckdb")
    );
    assert_eq!(desk.last_seq(), seq);
    // The same key answers the first result; a new one changes nothing.
    assert_eq!(change(&state, &cancel), (query.clone(), seq));
    assert_eq!(
        success(
            &state,
            &["query", "cancel", &query, "--idempotency-key", "c2"]
        ),
        [format!("ok {query} unchanged")]
    );
    assert_eq!(desk.last_seq(), seq);

    // The source still runs a later query.
    let (block, _) = desk.sql_block(&activity, EVENTS, &[]);
    let (later, _) = desk.run(&block);
    desk.wait_for(&later, "completed");

    let error = failure(
        &state,
        &["query", "cancel", "qry_nope", "--idempotency-key", "c3"],
    );
    assert!(error.starts_with("error: unknown_query: "), "{error}");
}

#[test]
fn a_write_statement_shows_the_read_only_code_and_bad_requests_are_refused() {
    let Some(binary) = noetaxisd() else { return };
    let dir = scratch("refusals");
    let state = dir.join("state");
    let database = sqlite_copy(&dir);
    let before = fs::read(&database).unwrap();
    let _daemon = Daemon::start(&binary, &state);
    let mut desk = Desk::open(&state, "refusals");
    let shop = desk.register("shop", &database, &[]);

    let (block, _) = desk.sql_block(&shop, "DELETE FROM Customers", &["--route", "sqlite"]);
    let (query, queued) = desk.run(&block);
    let shown = desk.wait_for(&query, "failed");
    assert!(
        shown.starts_with(&format!(
            "query {query} failed block={block} source={shop} engine=sqlite error=read_only \
             message="
        )),
        "{shown}"
    );
    // Refused before it ran: query.failed follows query.queued, with no
    // query.running between them.
    assert_eq!(desk.last_seq(), queued + 1);
    assert_eq!(field(&shown, "artifact"), None, "{shown}");
    assert_eq!(fs::read(&database).unwrap(), before);
    assert!(
        !success(&state, &["snapshot", &desk.workspace_id])
            .iter()
            .any(|line| line.starts_with("artifact ")),
    );

    // Refusals by the daemon are one error line with the protocol code.
    for (args, code) in [
        (
            vec!["query", "run", "blk_nope", "--idempotency-key", "x1"],
            "unknown_block",
        ),
        (vec!["query", "show", "qry_nope"], "unknown_query"),
        (vec!["artifact", "show", "art_nope"], "unknown_artifact"),
        (
            vec!["artifact", "page", "art_nope", "--offset", "3"],
            "unknown_artifact",
        ),
        (
            vec![
                "block",
                "create-sql",
                "ses_nope",
                "--source",
                &shop,
                "--sql",
                "SELECT 1",
                "--idempotency-key",
                "x2",
            ],
            "unknown_session",
        ),
        (
            vec![
                "block",
                "create-sql",
                &desk.session_id,
                "--source",
                "src_nope",
                "--sql",
                "SELECT 1",
                "--idempotency-key",
                "x3",
            ],
            "unknown_source",
        ),
    ] {
        let error = failure(&state, &args);
        assert!(error.starts_with(&format!("error: {code}: ")), "{error}");
    }

    // Usage errors exit with status 2 before anything is sent.
    let seq = desk.last_seq();
    for args in [
        &["block", "create-sql", &desk.session_id, "--sql", "SELECT 1"][..],
        &["block", "create-sql", &desk.session_id, "--source", &shop],
        &[
            "block",
            "create-sql",
            &desk.session_id,
            "--source",
            &shop,
            "--sql",
            "SELECT 1",
            "--max-rows",
            "0",
        ],
        &[
            "block",
            "create-sql",
            &desk.session_id,
            "--source",
            &shop,
            "--sql",
            "SELECT 1",
            "--route",
            "oracle",
        ],
        &["query", "run"],
        &["query", "forget", &query],
        &["artifact", "page", "art_nope", "--limit", "0"],
        &["artifact", "page", "art_nope", "--offset", "-1"],
    ] {
        let output = client(&state, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert_eq!(text(&output.stdout), "", "{args:?}");
    }
    assert_eq!(desk.last_seq(), seq);
}
