//! The initial vertical slice of master prompt section 28, all 18 steps, end
//! to end: a real `noetaxisd run` with its TLS remote listener, the
//! PostgreSQL fixture server, a local CSV dataset, an agent speaking MCP to
//! a `noetaxis mcp` child and two `noetaxis daemon` clients run as
//! processes.
//! Each step is labeled `Step <N>` where the test does it.
//!
//! Client A is local: every one of its commands passes `--state-dir` and
//! never `--device`.
//! Client B is the device enrolled under the name `mobile`: every one of its
//! commands passes `--device` with its credential file, never
//! `--state-dir`, so it reaches the daemon over TLS pinned to the daemon's
//! certificate, as a phone on another network would.
//! The agent of steps 9 and 10 is the scripted rmcp client of
//! tests/mcp_support/client.rs: it spawns `noetaxis mcp` bound to the
//! workspace and the session as the local owner, completes the MCP
//! handshake, discovers the sources and a schema, and runs its query with
//! the `execute_query` tool on the PostgreSQL source.
//! No `noetaxis daemon` client issues the agent's query: step 11 and the
//! steps after it check what the daemon recorded for it, the events with
//! the agent's attribution, its SQL and Table blocks and its artifact's
//! provenance, as both clients see them ([ADR 0034], [ADR 0035],
//! [ADR 0038]).
//!
//! The daemon is the `noetaxisd` binary next to the `noetaxis` binary under
//! test, which `cargo test --workspace` builds with it, and the server is the
//! one of `NOETAXIS_TEST_POSTGRES_URL` with the test certificate authority of
//! `NOETAXIS_TEST_POSTGRES_CA`, through the support module of the core's
//! PostgreSQL tests, which loads the fixture.
//! Without either, the test skips with a notice, and it fails instead when
//! `CI` is set, naming what is missing.
//! The source registered is the fixture server's URL as that variable gives
//! it, with its password, which the daemon moves to its secret backend;
//! the local dataset is the committed CSV files of evals/dataset, read in
//! place, outside the daemon's state directory.
//!
//! The stdout and stderr of every client command, of every follower and of
//! the `noetaxis mcp` child, and the text of every tool result, are kept,
//! and at the end none of them may hold a password of the fixture server,
//! the enrollment token or the device secret, plain or percent-encoded; no
//! failure message prints any of them either.
//!
//! The test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, with the file secret backend and both listeners on
//! ports the operating system chose, so copies of this binary run side by
//! side.
//! No fixed sleep gates an assertion: every wait is for the readiness line,
//! an output line, an MCP answer or a query state the daemon reports, polled
//! with a generous deadline.
//!
//! [ADR 0034]: ../../../docs/decisions/0034-agent-request-identification-and-attribution.md
//! [ADR 0035]: ../../../docs/decisions/0035-artifact-provenance.md
//! [ADR 0038]: ../../../docs/decisions/0038-mcp-query-tools.md

#[path = "../../noetaxis-core/tests/postgres_support/mod.rs"]
mod postgres_support;

#[path = "../../noetaxis-daemon/tests/scratch_support/mod.rs"]
mod scratch_support;

#[path = "mcp_support/client.rs"]
mod mcp_client;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::Once;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use mcp_client::{Mcp, success, text as tool_text};
use noetaxis_protocol::EnrollmentPayload;
use postgres_support::{Server, URL_VARIABLE, server};
use rmcp::model::Implementation;
use scratch_support::Scratch;
use serde_json::{Value, json};

/// How long the test waits for a line, an exit or a query state before it
/// fails.
const DEADLINE: Duration = Duration::from_secs(120);

/// How long the test waits between two reads of a query's state.
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// The native PostgreSQL query of step 5, on the fixture's customers.
const CUSTOMERS: &str = "SELECT id, email, name, city FROM shop.customers ORDER BY id";

/// The rows of [`CUSTOMERS`] as `artifact page` prints them, header first,
/// from the committed fixture, crates/noetaxis-core/tests/fixtures/postgres.sql.
const CUSTOMER_ROWS: [&str; 5] = [
    "id\temail\tname\tcity",
    "1\t'alice@example.com'\t'Alice'\t'Seoul'",
    "2\t'bob@example.com'\t'Bob'\tNULL",
    "3\t'carol@example.com'\t'Carol'\t'Busan'",
    "4\t'dan@example.com'\t'Dan'\t'Seoul'",
];

/// The analytical DuckDB query of step 6 on the local dataset: the orders of
/// each billing region.
const ORDERS_BY_REGION: &str = "SELECT r.name AS region, count(*) AS orders \
     FROM orders o JOIN regions r ON r.id = o.billing_region_id \
     GROUP BY r.name ORDER BY r.name";

/// The query the agent requests in step 10, a native PostgreSQL query: the
/// orders of each customer, one with none.
const ORDERS_BY_CUSTOMER: &str = "SELECT c.name, count(o.id) AS orders \
     FROM shop.customers c LEFT JOIN shop.orders o ON o.customer_id = c.id \
     GROUP BY c.name ORDER BY c.name";

/// The rows of [`ORDERS_BY_CUSTOMER`] as `artifact page` prints them, header
/// first, from the committed fixture.
const CUSTOMER_ORDER_ROWS: [&str; 5] = [
    "name\torders",
    "'Alice'\t2",
    "'Bob'\t1",
    "'Carol'\t1",
    "'Dan'\t0",
];

/// The additional request of step 17, a native PostgreSQL query: the orders
/// of each status.
const ORDERS_BY_STATUS: &str =
    "SELECT status, count(*) AS orders FROM shop.orders GROUP BY status ORDER BY status";

/// The rows of [`ORDERS_BY_STATUS`] as `artifact page` prints them, header
/// first, from the committed fixture.
const STATUS_ROWS: [&str; 4] = [
    "status\torders",
    "'cancelled'\t1",
    "'pending'\t1",
    "'shipped'\t2",
];

/// The `noetaxisd` binary next to the `noetaxis` binary under test and the
/// fixture server, or `None` when either is missing outside CI.
///
/// Under CI, a missing binary or a missing `NOETAXIS_TEST_POSTGRES_URL`
/// fails the test with a message that names each of them.
fn prerequisites() -> Option<(PathBuf, &'static Server)> {
    let binary = Path::new(env!("CARGO_BIN_EXE_noetaxis")).with_file_name("noetaxisd");
    let mut missing = Vec::new();
    if !binary.is_file() {
        missing.push(format!("{} is not built", binary.display()));
    }
    if !std::env::var(URL_VARIABLE).is_ok_and(|url| !url.is_empty()) {
        missing.push(format!("{URL_VARIABLE} is not set"));
    }
    if missing.is_empty() {
        let server = server().unwrap();
        return Some((binary, server));
    }
    let missing = missing.join(", and ");
    if std::env::var_os("CI").is_some_and(|value| !value.is_empty()) {
        panic!(
            "{missing}, and CI is set, so the vertical slice cannot be skipped; run it with the \
             fixture server and noetaxisd built, such as `bash scripts/postgres-fixture.sh run \
             cargo test --workspace`"
        );
    }
    // Written to the stderr handle rather than with eprintln!, which the test
    // harness captures, so the notice shows in a normal `cargo test` run.
    static NOTICE: Once = Once::new();
    NOTICE.call_once(|| {
        let notice = format!(
            "notice: {missing}, so the vertical slice is skipped; run it with `bash \
             scripts/postgres-fixture.sh run cargo test --workspace`\n"
        );
        std::io::stderr().write_all(notice.as_bytes()).unwrap();
    });
    None
}

/// A fresh directory for the test; its state directory is `state` inside it,
/// which does not exist yet.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-cli-daemon-slice", test);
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

/// The local dataset: the committed CSV files of evals/dataset, outside any
/// state directory.
fn dataset() -> PathBuf {
    repository().join("evals/dataset")
}

/// The rows of [`ORDERS_BY_REGION`] as `artifact page` prints them, header
/// first, counted from the dataset's CSV files.
fn region_rows() -> Vec<String> {
    let read = |name: &str| fs::read_to_string(dataset().join(name)).unwrap();
    let regions = read("regions.csv");
    let mut regions = regions.lines();
    assert_eq!(regions.next(), Some("id,name,country"));
    let names: BTreeMap<&str, &str> = regions
        .map(|row| {
            let fields: Vec<&str> = row.split(',').collect();
            assert_eq!(fields.len(), 3, "{row}");
            (fields[0], fields[1])
        })
        .collect();
    let orders = read("orders.csv");
    let mut orders = orders.lines();
    assert_eq!(
        orders.next(),
        Some("id,customer_id,billing_region_id,shipping_region_id,ordered_on")
    );
    let mut counts: BTreeMap<&str, u64> = BTreeMap::new();
    for row in orders {
        let fields: Vec<&str> = row.split(',').collect();
        assert_eq!(fields.len(), 5, "{row}");
        *counts.entry(names[fields[2]]).or_default() += 1;
    }
    std::iter::once("region\torders".to_owned())
        .chain(
            counts
                .into_iter()
                .map(|(region, count)| format!("'{region}'\t{count}")),
        )
        .collect()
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

/// `value` with every byte other than an ASCII letter, digit, `-`, `.`, `_`
/// or `~` written as `%` and two hexadecimal digits of `hex`.
fn percent_encoded(value: &str, hex: &[u8; 16]) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(hex[usize::from(byte >> 4)]));
            encoded.push(char::from(hex[usize::from(byte & 0x0f)]));
        }
    }
    encoded
}

/// What every client printed, and the secrets none of it may hold.
///
/// Every failure message of the test passes through [`Transcript::redact`],
/// so no assertion prints a secret either.
#[derive(Default)]
struct Transcript {
    /// Each secret form, with the name of the secret and of the form, which
    /// is all a message names.
    secrets: RefCell<Vec<(String, String)>>,
    /// Each output kept, with what printed it.
    outputs: RefCell<Vec<(String, String)>>,
}

impl Transcript {
    /// Adds the secret `value`, named `name`, in its plain and
    /// percent-encoded forms; an empty value is no secret.
    fn secret(&self, name: &str, value: &str) {
        if value.is_empty() {
            return;
        }
        let mut secrets = self.secrets.borrow_mut();
        for (form, value) in [
            ("plain", value.to_owned()),
            (
                "percent-encoded in upper case",
                percent_encoded(value, b"0123456789ABCDEF"),
            ),
            (
                "percent-encoded in lower case",
                percent_encoded(value, b"0123456789abcdef"),
            ),
        ] {
            secrets.push((format!("{name}, {form}"), value));
        }
    }

    /// `text` with every secret form replaced by `<redacted>`.
    fn redact(&self, text: &str) -> String {
        let mut redacted = text.to_owned();
        for (_, value) in self.secrets.borrow().iter() {
            redacted = redacted.replace(value.as_str(), "<redacted>");
        }
        redacted
    }

    /// Asserts that the lines `left` and `right`, outputs about `what`, are
    /// equal, printing them redacted when they are not.
    fn assert_same(&self, left: &[String], right: &[String], what: &str) {
        assert!(
            left == right,
            "{what} differ:\n{}\n---\n{}",
            self.redact(&left.join("\n")),
            self.redact(&right.join("\n"))
        );
    }

    /// Keeps `output`, printed by `what`.
    fn record(&self, what: String, output: String) {
        self.outputs.borrow_mut().push((what, output));
    }

    /// Asserts that no output kept holds any secret form, naming only what
    /// printed it and the secret's name.
    fn assert_clean(&self) {
        let outputs = self.outputs.borrow();
        assert!(!outputs.is_empty());
        for (what, output) in outputs.iter() {
            for (name, value) in self.secrets.borrow().iter() {
                assert!(!output.contains(value.as_str()), "{what} holds the {name}");
            }
        }
    }
}

/// A `noetaxisd run` child with a remote listener, killed and waited for
/// when dropped.
struct RemoteDaemon {
    child: Child,
    binary: PathBuf,
    state_dir: PathBuf,
    /// The remote listener's address.
    address: String,
    /// The fingerprint of the daemon's certificate.
    fingerprint: String,
}

impl RemoteDaemon {
    /// Starts `noetaxisd run` on `state_dir` with an ephemeral loopback port
    /// for each listener and the file secret backend, and reads its remote
    /// line and its readiness line.
    fn start(binary: &Path, state_dir: &Path) -> Self {
        let mut child = Command::new(binary)
            .arg("--state-dir")
            .arg(state_dir)
            .args([
                "run",
                "--listen",
                "127.0.0.1:0",
                "--remote-listen",
                "127.0.0.1:0",
            ])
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
        let remote = next_line(&lines, "remote");
        let (address, fingerprint) = remote
            .strip_prefix("noetaxisd remote listen=")
            .and_then(|rest| rest.split_once(" fingerprint="))
            .unwrap_or_else(|| panic!("not a remote line: {remote}"));
        let readiness = next_line(&lines, "readiness");
        assert!(
            readiness.starts_with("noetaxisd ready listen="),
            "{readiness}"
        );
        Self {
            child,
            binary: binary.to_path_buf(),
            state_dir: state_dir.to_path_buf(),
            address: address.to_owned(),
            fingerprint: fingerprint.to_owned(),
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
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        lines(&output.stdout)
    }

    /// The enrollment payload of a new token valid for ten minutes, as
    /// `noetaxisd device token` prints it.
    fn token(&self) -> String {
        let printed = self.admin(&["device", "token", "--ttl", "10m"]);
        assert_eq!(
            printed.len(),
            1,
            "device token printed {} lines",
            printed.len()
        );
        let payload = EnrollmentPayload::parse(&printed[0]).unwrap();
        assert_eq!(payload.fingerprint(), self.fingerprint);
        assert_eq!(payload.address(), Some(self.address.as_str()));
        printed[0].clone()
    }
}

impl Drop for RemoteDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One `noetaxis daemon` client: its target arguments, `--state-dir` or
/// `--device` and its value, before every command, and the transcript that
/// keeps all it prints.
struct Client<'a> {
    name: &'static str,
    target: [String; 2],
    transcript: &'a Transcript,
}

impl Client<'_> {
    /// What `args` of this client is, redacted, for messages.
    fn describe(&self, args: &[&str]) -> String {
        format!(
            "client {} `{}`",
            self.name,
            self.transcript.redact(&args.join(" "))
        )
    }

    /// `noetaxis daemon <target> <args>` in the repository's root directory,
    /// run to its end, with its stdout and stderr kept.
    fn output(&self, args: &[&str]) -> Output {
        let output = Command::new(env!("CARGO_BIN_EXE_noetaxis"))
            .arg("daemon")
            .args(&self.target)
            .args(args)
            .current_dir(repository())
            .env_remove("NOETAXIS_STATE_DIR")
            .env_remove("NOETAXIS_DEVICE")
            .env_remove("PGPASSWORD")
            .output()
            .unwrap();
        let what = self.describe(args);
        self.transcript
            .record(format!("the stdout of {what}"), text(&output.stdout));
        self.transcript
            .record(format!("the stderr of {what}"), text(&output.stderr));
        output
    }

    /// The stdout lines of a command that must succeed without writing to
    /// stderr.
    fn success(&self, args: &[&str]) -> Vec<String> {
        let output = self.output(args);
        let what = self.describe(args);
        let stderr = self.transcript.redact(&text(&output.stderr));
        assert_eq!(output.status.code(), Some(0), "{what}: {stderr}");
        assert!(stderr.is_empty(), "{what}: {stderr}");
        lines(&output.stdout)
    }

    /// The ID and the sequence number of the one `ok <ID> seq=<N>` line of a
    /// mutating command given its idempotency key.
    fn change(&self, args: &[&str]) -> (String, u64) {
        let printed = self.success(args);
        let what = self.describe(args);
        let [line] = printed.as_slice() else {
            panic!("{what} printed {} lines", printed.len());
        };
        let (id, seq) = line
            .strip_prefix("ok ")
            .and_then(|rest| rest.split_once(" seq="))
            .unwrap_or_else(|| panic!("{what}: not an ok line: {}", self.transcript.redact(line)));
        (id.to_owned(), seq.parse().unwrap())
    }

    /// The `query show` line of `query_id` once it is in `state`, polled
    /// until [`DEADLINE`]; a query that ends in another state fails the
    /// test.
    fn wait_for(&self, query_id: &str, state: &str) -> String {
        let started = Instant::now();
        loop {
            let printed = self.success(&["query", "show", query_id]);
            let [line] = printed.as_slice() else {
                panic!("query show printed {} lines", printed.len());
            };
            let reached = line
                .strip_prefix("query ")
                .and_then(|rest| rest.split(' ').nth(1))
                .unwrap_or_else(|| panic!("not a query line: {}", self.transcript.redact(line)));
            if reached == state {
                return line.clone();
            }
            assert!(
                matches!(reached, "queued" | "running"),
                "query {query_id} ended before {state}: {}",
                self.transcript.redact(line)
            );
            assert!(
                started.elapsed() < DEADLINE,
                "query {query_id} is still {reached} after {DEADLINE:?}"
            );
            thread::sleep(POLL_INTERVAL);
        }
    }

    /// Follows `workspace_id` after the sequence number `after`.
    fn follow(&self, workspace_id: &str, after: u64) -> Follower<'_> {
        let after = after.to_string();
        let args = ["follow", workspace_id, "--after", &after];
        let mut child = Command::new(env!("CARGO_BIN_EXE_noetaxis"))
            .arg("daemon")
            .args(&self.target)
            .args(args)
            .env_remove("NOETAXIS_STATE_DIR")
            .env_remove("NOETAXIS_DEVICE")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = lines_of(&mut child);
        let mut stderr = child.stderr.take().unwrap();
        let stderr = thread::spawn(move || {
            let mut text = Vec::new();
            let _ = stderr.read_to_end(&mut text);
            String::from_utf8_lossy(&text).into_owned()
        });
        Follower {
            what: self.describe(&args),
            child: Some(child),
            lines,
            stderr: Some(stderr),
            seen: Vec::new(),
            transcript: self.transcript,
        }
    }
}

/// A running `noetaxis daemon follow`, killed and waited for when stopped or
/// dropped; its output goes to the transcript when it is stopped.
struct Follower<'a> {
    what: String,
    child: Option<Child>,
    lines: Receiver<String>,
    stderr: Option<JoinHandle<String>>,
    /// The lines read so far.
    seen: Vec<String>,
    transcript: &'a Transcript,
}

impl Follower<'_> {
    /// The next line, waiting up to [`DEADLINE`].
    fn next(&mut self, what: &str) -> String {
        let line = next_line(&self.lines, what);
        self.seen.push(line.clone());
        line
    }

    /// Kills the follower, which disconnects it, keeps all it printed and
    /// returns the lines it printed after those already read.
    fn stop(mut self) -> Vec<String> {
        if let Some(mut child) = self.child.take() {
            child.kill().unwrap();
            child.wait().unwrap();
        }
        let mut rest = Vec::new();
        let deadline = Instant::now() + DEADLINE;
        loop {
            match self
                .lines
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(line) => rest.push(line),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    panic!(
                        "the stdout of {} did not end within {DEADLINE:?}",
                        self.what
                    )
                }
            }
        }
        let stderr = self.stderr.take().unwrap().join().unwrap();
        let mut stdout = self.seen.clone();
        stdout.extend(rest.iter().cloned());
        self.transcript
            .record(format!("the stdout of {}", self.what), stdout.join("\n"));
        self.transcript
            .record(format!("the stderr of {}", self.what), stderr);
        rest
    }
}

impl Drop for Follower<'_> {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// The value of the field `name=` of a line, if it has one.
fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    line.split(' ')
        .find_map(|token| token.strip_prefix(name)?.strip_prefix('='))
}

/// The sequence number of a `snapshot <WORKSPACE_ID> seq=<N>` line.
fn snapshot_seq(line: &str) -> u64 {
    assert!(line.starts_with("snapshot "), "not a snapshot line: {line}");
    field(line, "seq").unwrap().parse().unwrap()
}

/// The events of one completed query run from a new SQL block, in the order
/// the daemon records them: the block, the query's three states, its
/// artifact and its table block.
fn query_events(block: &str, query_line: &str) -> Vec<(String, String)> {
    let query = query_line.split(' ').nth(1).unwrap();
    let artifact = field(query_line, "artifact").unwrap();
    let table_block = field(query_line, "table_block").unwrap();
    [
        ("block.created", block),
        ("query.queued", query),
        ("query.running", query),
        ("query.completed", query),
        ("artifact.created", artifact),
        ("block.created", table_block),
    ]
    .into_iter()
    .map(|(event_type, subject)| (event_type.to_owned(), subject.to_owned()))
    .collect()
}

/// `event <SEQ> <TYPE> <SUBJECT_ID>` lines numbered from `first`.
fn event_lines(first: u64, events: &[(String, String)]) -> Vec<String> {
    (first..)
        .zip(events)
        .map(|(seq, (event_type, subject))| format!("event {seq} {event_type} {subject}"))
        .collect()
}

/// The label the scripted rmcp client reports in its MCP handshake, as an
/// attribution prints it.
fn agent_label() -> String {
    let client = Implementation::from_build_env();
    format!("{}/{}", client.name, client.version)
}

/// The rows of a tool result as `artifact page` prints them: an integer
/// bare, text as an SQL string literal and null as `NULL`.
fn page_lines(rows: &Value) -> Vec<String> {
    rows.as_array()
        .unwrap()
        .iter()
        .map(|row| {
            row.as_array()
                .unwrap()
                .iter()
                .map(|cell| match cell {
                    Value::Null => "NULL".to_owned(),
                    Value::String(text) => format!("'{}'", text.replace('\'', "''")),
                    other => other.to_string(),
                })
                .collect::<Vec<_>>()
                .join("\t")
        })
        .collect()
}

/// The agent of steps 9 and 10: the scripted rmcp client and the
/// `noetaxis mcp` child it speaks to, whose tool results and output go to
/// the transcript.
struct Agent<'a> {
    mcp: Mcp,
    transcript: &'a Transcript,
}

impl<'a> Agent<'a> {
    /// Spawns `noetaxis mcp` bound to `workspace_id` and `session_id` of the
    /// daemon of `state_dir`, as the local owner, and completes the MCP
    /// handshake with it.
    fn start(
        state_dir: &Path,
        workspace_id: &str,
        session_id: &str,
        transcript: &'a Transcript,
    ) -> Self {
        let args: Vec<OsString> = vec![
            "--state-dir".into(),
            state_dir.into(),
            "--workspace".into(),
            workspace_id.into(),
            "--session".into(),
            session_id.into(),
        ];
        Self {
            mcp: Mcp::start(&args),
            transcript,
        }
    }

    /// The structured content of the tool `name`'s result for `arguments`,
    /// which must succeed; the result's text goes to the transcript.
    fn call(&self, name: &str, arguments: Value) -> Value {
        let result = self.mcp.call(name, arguments);
        let text = tool_text(&result);
        self.transcript
            .record(format!("the result of the tool {name}"), text.clone());
        assert_eq!(
            result.is_error,
            Some(false),
            "{name} failed: {}",
            self.transcript.redact(&text)
        );
        success(&result)
    }

    /// Closes the client, keeps all the server printed, which must be MCP
    /// messages on stdout and nothing on stderr, and waits for its exit.
    fn close(self) {
        let stdout = self.mcp.stdout();
        let stderr = self.mcp.stderr();
        self.transcript
            .record("the stdout of noetaxis mcp".to_owned(), stdout.clone());
        self.transcript
            .record("the stderr of noetaxis mcp".to_owned(), stderr.clone());
        for line in stdout.lines() {
            let message: Value = serde_json::from_str(line)
                .unwrap_or_else(|_| panic!("not an MCP message: {}", self.transcript.redact(line)));
            assert_eq!(message["jsonrpc"], "2.0");
        }
        assert!(stderr.is_empty(), "{}", self.transcript.redact(&stderr));
        assert_eq!(self.mcp.close().code(), Some(0));
    }
}

#[test]
fn the_vertical_slice_runs_on_two_clients_against_postgres_and_a_local_dataset() {
    let Some((binary, server)) = prerequisites() else {
        return;
    };
    let transcript = Transcript::default();
    // The source is the fixture server's URL as NOETAXIS_TEST_POSTGRES_URL
    // gives it, the superuser's password included, with sslmode=verify-full
    // against NOETAXIS_TEST_POSTGRES_CA; the reader's password is the other
    // password of the fixture.
    let postgres_url = server.admin().build();
    transcript.secret("fixture server's password", &server.password);
    transcript.secret(
        "fixture reader's password",
        server.reader().password.as_deref().unwrap(),
    );
    let dir = scratch("slice");
    let state = dir.join("state");
    let dataset = dataset();
    assert!(!dataset.starts_with(&state));

    // Step 1: start noetaxisd, with its remote listener for the second
    // client.
    let daemon = RemoteDaemon::start(&binary, &state);
    let a = Client {
        name: "A",
        target: ["--state-dir".to_owned(), state.to_str().unwrap().to_owned()],
        transcript: &transcript,
    };

    // Step 8: create an analytical workspace, with the session the clients
    // later attach to. It comes first here because every source and block
    // of the protocol belongs to a workspace.
    let (workspace, _) = a.change(&["workspace", "create", "slice", "--idempotency-key", "w1"]);
    let (session, _) = a.change(&["session", "create", &workspace, "--idempotency-key", "s1"]);

    // Step 2: register a PostgreSQL data source; the daemon keeps its URL
    // without the password.
    let printed = a.success(&[
        "source",
        "register",
        &workspace,
        "warehouse",
        &postgres_url,
        "--idempotency-key",
        "r1",
    ]);
    assert_eq!(
        printed.len(),
        2,
        "source register printed {} lines",
        printed.len()
    );
    let warehouse = printed[0]
        .strip_prefix("ok ")
        .and_then(|rest| rest.split_once(" seq="))
        .map(|(id, _)| id.to_owned())
        .unwrap_or_else(|| panic!("not an ok line: {}", transcript.redact(&printed[0])));
    assert!(
        printed[1].starts_with(&format!(
            "source {warehouse} postgres name=warehouse location="
        )),
        "{}",
        transcript.redact(&printed[1])
    );

    // Step 3: discover its schema and its relationships, and show the
    // recorded graph.
    let discovered = a.success(&["source", "discover", &warehouse, "--idempotency-key", "x1"]);
    assert_eq!(discovered.len(), 1, "{discovered:?}");
    assert!(
        discovered[0].starts_with(&format!("ok {warehouse} seq=4 revision=1 tables=")),
        "{discovered:?}"
    );
    let shown = a.success(&["source", "show", &warehouse]);
    transcript.assert_same(&shown[..1], &printed[1..], "the source lines");
    // The password it moved to the file secret backend is named by its
    // backend alone.
    assert_eq!(shown[1], "credential stored file");
    assert!(
        shown[2].starts_with("graph revision=1 tables="),
        "{}",
        transcript.redact(&shown[2])
    );
    for table in ["shop.customers", "shop.orders"] {
        assert!(
            shown.contains(&format!("table {table}")),
            "no table {table} in the graph"
        );
    }
    assert!(
        shown
            .iter()
            .any(|line| line.starts_with("relationship orders.customer_id->customers.id declared")),
        "no declared orders.customer_id->customers.id in the graph"
    );

    // Step 4: register the local dataset, a directory of CSV files outside
    // the state directory.
    let dataset_path = dataset.to_str().unwrap();
    let printed = a.success(&[
        "source",
        "register",
        &workspace,
        "local",
        dataset_path,
        "--kind",
        "csv",
        "--idempotency-key",
        "r2",
    ]);
    assert_eq!(printed.len(), 2, "{printed:?}");
    let local = printed[0]
        .strip_prefix("ok ")
        .and_then(|rest| rest.strip_suffix(" seq=5"))
        .unwrap_or_else(|| panic!("not the ok line of event 5: {}", printed[0]))
        .to_owned();
    assert_eq!(
        printed[1],
        format!("source {local} csv name=local location={dataset_path}")
    );

    // Step 5: execute a read-only native PostgreSQL query, to completed.
    let (customers_block, _) = a.change(&[
        "block",
        "create-sql",
        &session,
        "--source",
        &warehouse,
        "--sql",
        CUSTOMERS,
        "--idempotency-key",
        "b1",
    ]);
    let (customers_query, _) =
        a.change(&["query", "run", &customers_block, "--idempotency-key", "q1"]);
    let customers_line = a.wait_for(&customers_query, "completed");
    assert!(
        customers_line.starts_with(&format!(
            "query {customers_query} completed block={customers_block} source={warehouse} \
             engine=postgres artifact=art_"
        )),
        "{}",
        transcript.redact(&customers_line)
    );

    // Step 6: execute a local DuckDB analytical query on the dataset, to
    // completed.
    let (regions_block, _) = a.change(&[
        "block",
        "create-sql",
        &session,
        "--source",
        &local,
        "--sql",
        ORDERS_BY_REGION,
        "--idempotency-key",
        "b2",
    ]);
    let (regions_query, _) = a.change(&["query", "run", &regions_block, "--idempotency-key", "q2"]);
    let regions_line = a.wait_for(&regions_query, "completed");
    assert!(
        regions_line.starts_with(&format!(
            "query {regions_query} completed block={regions_block} source={local} \
             engine=duckdb artifact=art_"
        )),
        "{regions_line}"
    );

    // Step 7: both results persist as artifacts, with their metadata and
    // their rows.
    let customers_artifact = field(&customers_line, "artifact").unwrap().to_owned();
    let regions_artifact = field(&regions_line, "artifact").unwrap().to_owned();
    let customers_metadata = a.success(&["artifact", "show", &customers_artifact]);
    assert_eq!(
        customers_metadata[..4],
        [
            format!("artifact {customers_artifact}"),
            format!("workspace_id {workspace}"),
            format!("query_id {customers_query}"),
            format!("block_id {customers_block}"),
        ]
    );
    for expected in [
        format!("source {warehouse} postgres name=warehouse engine=postgres"),
        "row_count 4".to_owned(),
        "truncated false".to_owned(),
        // A client's query names no agent.
        format!("provenance session={session} query={customers_query} origin_block=none"),
        "agent none".to_owned(),
    ] {
        assert!(
            customers_metadata.contains(&expected),
            "no {expected} line in {customers_metadata:?}"
        );
    }
    let regions_metadata = a.success(&["artifact", "show", &regions_artifact]);
    let region_rows = region_rows();
    for expected in [
        format!("artifact {regions_artifact}"),
        format!("query_id {regions_query}"),
        format!("source {local} csv name=local engine=duckdb"),
        format!("row_count {}", region_rows.len() - 1),
        "truncated false".to_owned(),
    ] {
        assert!(
            regions_metadata.contains(&expected),
            "no {expected} line in {regions_metadata:?}"
        );
    }
    let customers_page = a.success(&["artifact", "page", &customers_artifact]);
    assert_eq!(customers_page, CUSTOMER_ROWS);
    let regions_page = a.success(&["artifact", "page", &regions_artifact]);
    assert_eq!(regions_page, region_rows);

    // Step 9: an external AI agent connects through MCP. The scripted rmcp
    // client spawns `noetaxis mcp` bound to the workspace and the session as
    // the local owner, completes the handshake, finds the query tools among
    // those listed, lists the workspace's sources and reads the PostgreSQL
    // source's schema.
    let agent = Agent::start(&state, &workspace, &session, &transcript);
    let (server_name, _, tools_capability, _) = agent.mcp.server();
    assert_eq!((server_name.as_str(), tools_capability), ("noetaxis", true));
    let tools: Vec<String> = agent
        .mcp
        .tools()
        .iter()
        .map(|tool| tool.name.to_string())
        .collect();
    for tool in [
        "list_sources",
        "describe_schema",
        "execute_query",
        "inspect_artifact",
    ] {
        assert!(
            tools.iter().any(|name| name == tool),
            "no tool {tool} in {tools:?}"
        );
    }
    let sources = agent.call("list_sources", json!({}));
    assert_eq!(sources["workspace_id"], workspace.as_str());
    assert_eq!(sources["session_id"], session.as_str());
    let listed: Vec<(&str, &str, &str)> = sources["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|source| {
            (
                source["id"].as_str().unwrap(),
                source["name"].as_str().unwrap(),
                source["kind"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        listed,
        [
            (warehouse.as_str(), "warehouse", "postgres"),
            (local.as_str(), "local", "csv"),
        ]
    );
    let schema = agent.call("describe_schema", json!({"source_id": warehouse}));
    assert_eq!(schema["revision"], 1);
    for table in ["customers", "orders"] {
        assert!(
            schema["tables"]
                .as_array()
                .unwrap()
                .iter()
                .any(|found| found["schema"] == "shop" && found["name"] == table),
            "no table shop.{table} in the schema the agent read"
        );
    }

    // Step 10: the agent requests a read-only native PostgreSQL query with
    // execute_query, which waits for it to end and answers its query, its
    // blocks, its artifact and a preview of its rows; the agent then reads
    // the artifact back with inspect_artifact.
    let executed = agent.call(
        "execute_query",
        json!({
            "source_id": warehouse,
            "statement": ORDERS_BY_CUSTOMER,
            "idempotency_key": "agent-q1",
        }),
    );
    let id = |name: &str| executed[name].as_str().unwrap().to_owned();
    let agent_query = id("query_id");
    let agent_block = id("sql_block_id");
    let agent_artifact = id("artifact_id");
    let agent_table_block = id("table_block_id");
    assert_eq!(
        (
            &executed["row_count"],
            &executed["artifact_truncated"],
            &executed["truncated"]
        ),
        (&json!(4), &json!(false), &json!(false))
    );
    let columns: Vec<&str> = executed["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|column| column["name"].as_str().unwrap())
        .collect();
    assert_eq!(columns, ["name", "orders"]);
    let preview = page_lines(&executed["rows"]);
    assert_eq!(preview, CUSTOMER_ORDER_ROWS[1..]);
    let inspected = agent.call("inspect_artifact", json!({"artifact_id": agent_artifact}));
    assert_eq!(inspected["rows"], executed["rows"]);
    assert_eq!(inspected["columns"], executed["columns"]);
    assert_eq!(
        (&inspected["row_count"], &inspected["next_offset"]),
        (&json!(4), &Value::Null)
    );
    agent.close();

    // Step 11: the agent's result is structured workspace state and events.
    // Client A finds the agent's query completed with its SQL block, its
    // artifact and its Table block in the workspace's snapshot, and the
    // artifact's provenance names the agent, the session and the query.
    let attribution = format!(
        "agent=local_owner session={session} client={}",
        agent_label()
    );
    let agent_line = a.wait_for(&agent_query, "completed");
    assert_eq!(
        agent_line,
        format!(
            "query {agent_query} completed block={agent_block} source={warehouse} \
             engine=postgres artifact={agent_artifact} table_block={agent_table_block}"
        )
    );
    let snapshot = a.success(&["snapshot", &workspace]);
    let latest = snapshot_seq(&snapshot[0]);
    assert!(
        snapshot.contains(&agent_line),
        "no agent query in the snapshot"
    );
    for (block, kind) in [(&agent_block, "sql"), (&agent_table_block, "table")] {
        assert!(
            snapshot
                .iter()
                .any(|line| line.starts_with(&format!("block {block} {kind} "))),
            "no {kind} block {block} in the snapshot"
        );
    }
    let agent_metadata = a.success(&["artifact", "show", &agent_artifact]);
    assert_eq!(
        agent_metadata[..4],
        [
            format!("artifact {agent_artifact}"),
            format!("workspace_id {workspace}"),
            format!("query_id {agent_query}"),
            format!("block_id {agent_block}"),
        ]
    );
    for expected in [
        format!("source {warehouse} postgres name=warehouse engine=postgres"),
        "row_count 4".to_owned(),
        "truncated false".to_owned(),
        format!("provenance session={session} query={agent_query} origin_block=none"),
        format!("agent {attribution}"),
    ] {
        assert!(
            agent_metadata.contains(&expected),
            "no {expected} line in {agent_metadata:?}"
        );
    }
    let schema_lines: Vec<String> = executed["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|column| {
            format!(
                "column {} {}",
                column["name"].as_str().unwrap(),
                column["type"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(agent_metadata[agent_metadata.len() - 2..], schema_lines[..]);
    // Following from cursor 0, client A receives every event up to the
    // snapshot's: those of the client queries without an attribution, and
    // each of the agent query's with the attribution the daemon recorded,
    // the local owner, the session and the label the agent's client
    // reported.
    let mut follower = a.follow(&workspace, 0);
    assert_eq!(
        follower.next("subscription"),
        format!("following {workspace} after=0 latest_seq={latest}")
    );
    let replayed: Vec<String> = (0..latest)
        .map(|_| follower.next("replayed event"))
        .collect();
    let mut expected = vec![
        ("workspace.created".to_owned(), workspace.clone()),
        ("session.created".to_owned(), session.clone()),
        ("source.registered".to_owned(), warehouse.clone()),
        ("source.discovered".to_owned(), warehouse.clone()),
        ("source.registered".to_owned(), local.clone()),
    ];
    expected.extend(query_events(&customers_block, &customers_line));
    expected.extend(query_events(&regions_block, &regions_line));
    let mut expected_lines = event_lines(1, &expected);
    expected_lines.extend(
        event_lines(
            expected.len() as u64 + 1,
            &query_events(&agent_block, &agent_line),
        )
        .into_iter()
        .map(|line| format!("{line} {attribution}")),
    );
    assert_eq!(latest, expected_lines.len() as u64);
    transcript.assert_same(&replayed, &expected_lines, "the events client A followed");

    // Step 12: client A attaches to the session and receives the snapshot
    // of the workspace, with the client's two queries and the agent's, their
    // artifacts and the agent's Table block, and reads the agent's rows,
    // which are those of the agent's preview.
    let attached = a.success(&["attach", &session]);
    assert_eq!(attached[0], format!("attached {session}"));
    assert_eq!(attached.last().unwrap(), &format!("detached {session}"));
    transcript.assert_same(
        &attached[1..attached.len() - 1],
        &snapshot,
        "the attachment and the snapshot of client A",
    );
    for expected in [&customers_line, &regions_line, &agent_line] {
        assert!(
            attached.contains(expected),
            "{}",
            transcript.redact(expected)
        );
    }
    for (artifact, query) in [
        (&customers_artifact, &customers_query),
        (&regions_artifact, &regions_query),
        (&agent_artifact, &agent_query),
    ] {
        assert!(
            attached
                .iter()
                .any(|line| line.starts_with(&format!("artifact {artifact} query={query} rows="))),
            "no artifact {artifact} in the snapshot"
        );
    }
    let agent_page = a.success(&["artifact", "page", &agent_artifact]);
    assert_eq!(agent_page, CUSTOMER_ORDER_ROWS);
    assert_eq!(agent_page[1..], preview[..]);
    // Client A keeps the sequence number of the last event it applied.
    let a_cursor = latest;

    // Step 13: client A disconnects; attach already detached, and stopping
    // the follower closes its event stream.
    assert_eq!(follower.stop(), Vec::<String>::new());

    // Step 14: a second client, representing a mobile device, enrolls with a
    // token the daemon's operator issues and from then on reaches the daemon
    // only as that device, over TLS pinned to its certificate.
    let payload = daemon.token();
    transcript.secret(
        "enrollment token",
        EnrollmentPayload::parse(&payload).unwrap().token(),
    );
    let credential_file = dir.join("mobile.json");
    let b = Client {
        name: "B",
        target: [
            "--device".to_owned(),
            credential_file.to_str().unwrap().to_owned(),
        ],
        transcript: &transcript,
    };
    let enrolled = b.success(&["enroll", &payload, "--name", "mobile"]);
    let [enrolled] = enrolled.as_slice() else {
        panic!("enroll printed {} lines", enrolled.len());
    };
    let device_id = enrolled
        .strip_prefix("ok ")
        .unwrap_or_else(|| panic!("not an ok line: {}", transcript.redact(enrolled)));
    assert!(device_id.starts_with("dev_"), "{device_id}");
    let credential: Value =
        serde_json::from_str(&fs::read_to_string(&credential_file).unwrap()).unwrap();
    transcript.secret("device secret", credential["secret"].as_str().unwrap());
    assert_eq!(credential["device_id"], device_id);
    assert_eq!(credential["address"], daemon.address.as_str());
    assert_eq!(credential["fingerprint"], daemon.fingerprint.as_str());
    let devices = daemon.admin(&["device", "list"]);
    assert_eq!(devices.len(), 1, "{devices:?}");
    assert!(
        devices[0].starts_with(&format!("device {device_id} enrolled="))
            && devices[0].ends_with(" revoked=- terminal_input=none name=mobile"),
        "{devices:?}"
    );

    // Step 15: client B restores the same workspace and session: it lists
    // the same IDs client A created, attaches to the same session, with the
    // same snapshot client A received, and following from cursor 0 receives
    // the same events, the agent's attribution included.
    let workspaces = b.success(&["workspace", "list"]);
    assert_eq!(workspaces, a.success(&["workspace", "list"]));
    assert_eq!(
        workspaces,
        [format!("workspace {workspace} seq={latest} name=slice")]
    );
    let sessions = b.success(&["session", "list", &workspace]);
    assert_eq!(sessions, [format!("session {session} open")]);
    transcript.assert_same(
        &b.success(&["attach", &session]),
        &attached,
        "the attachments of client B and client A",
    );
    let mut follower = b.follow(&workspace, 0);
    assert_eq!(
        follower.next("subscription"),
        format!("following {workspace} after=0 latest_seq={latest}")
    );
    let b_replayed: Vec<String> = (0..latest)
        .map(|_| follower.next("replayed event"))
        .collect();
    transcript.assert_same(
        &b_replayed,
        &replayed,
        "the events client B and client A followed",
    );
    assert_eq!(follower.stop(), Vec::<String>::new());

    // Step 16: client B inspects the existing results: the same metadata,
    // the agent's provenance included, and the same rows client A read, the
    // agent's those of its preview.
    assert_eq!(
        b.success(&["artifact", "show", &agent_artifact]),
        agent_metadata
    );
    assert_eq!(
        b.success(&["artifact", "page", &agent_artifact]),
        agent_page
    );
    assert_eq!(
        b.success(&["artifact", "show", &customers_artifact]),
        customers_metadata
    );
    assert_eq!(
        b.success(&["artifact", "page", &customers_artifact]),
        customers_page
    );
    assert_eq!(
        b.success(&["artifact", "show", &regions_artifact]),
        regions_metadata
    );
    assert_eq!(
        b.success(&["artifact", "page", &regions_artifact]),
        regions_page
    );

    // Step 17: client B submits an additional analytical request, a native
    // PostgreSQL query, and it completes.
    let (status_block, _) = b.change(&[
        "block",
        "create-sql",
        &session,
        "--source",
        &warehouse,
        "--sql",
        ORDERS_BY_STATUS,
        "--idempotency-key",
        "b3",
    ]);
    let (status_query, queued) =
        b.change(&["query", "run", &status_block, "--idempotency-key", "q3"]);
    assert_eq!(queued, a_cursor + 2);
    let status_line = b.wait_for(&status_query, "completed");
    assert!(
        status_line.starts_with(&format!(
            "query {status_query} completed block={status_block} source={warehouse} \
             engine=postgres artifact=art_"
        )),
        "{}",
        transcript.redact(&status_line)
    );
    let status_artifact = field(&status_line, "artifact").unwrap().to_owned();
    assert_eq!(
        b.success(&["artifact", "page", &status_artifact]),
        STATUS_ROWS
    );

    // Step 18: client A reconnects: its snapshot shows the new result, and
    // following from its last cursor it sees exactly the new query's events,
    // then reads the new artifact's rows.
    let reattached = a.success(&["attach", &session]);
    assert_eq!(reattached[0], format!("attached {session}"));
    assert_eq!(reattached.last().unwrap(), &format!("detached {session}"));
    assert!(
        reattached.contains(&status_line),
        "{}",
        transcript.redact(&status_line)
    );
    let new_events = query_events(&status_block, &status_line);
    let latest = snapshot_seq(&reattached[1]);
    assert_eq!(latest, a_cursor + new_events.len() as u64);
    let mut follower = a.follow(&workspace, a_cursor);
    assert_eq!(
        follower.next("subscription"),
        format!("following {workspace} after={a_cursor} latest_seq={latest}")
    );
    let followed: Vec<String> = (a_cursor..latest)
        .map(|_| follower.next("new event"))
        .collect();
    assert_eq!(followed, event_lines(a_cursor + 1, &new_events));
    assert_eq!(follower.stop(), Vec::<String>::new());
    let status_metadata = a.success(&["artifact", "show", &status_artifact]);
    assert_eq!(
        status_metadata,
        b.success(&["artifact", "show", &status_artifact])
    );
    assert!(
        status_metadata.contains(&format!("query_id {status_query}")),
        "{status_metadata:?}"
    );
    assert_eq!(
        a.success(&["artifact", "page", &status_artifact]),
        STATUS_ROWS
    );

    // No client output, of client A, client B or their followers, held a
    // password of the fixture server, the enrollment token or the device
    // secret.
    transcript.assert_clean();
}
