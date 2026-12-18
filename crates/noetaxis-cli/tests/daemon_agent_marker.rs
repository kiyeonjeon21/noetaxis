//! The secret marker test of Agent blocks: with the password of a
//! PostgreSQL source registered once by reference and once inline in a
//! workspace, an Agent block of the same workspace runs one turn of the
//! fake Claude Code (crates/noetaxis-daemon/examples/fake_claude.rs) that
//! asks the permission tool of its run-local MCP server about a tool on the
//! workspace's allow list and about one that needs an approval, which the
//! local owner approves with `noetaxis daemon approval approve`, and runs
//! queries on both PostgreSQL sources through that server, one of which the
//! server rejects; no surface of the block shows the password or the local
//! token ([ADR 0021], [ADR 0038], [ADR 0041]).
//!
//! The marker is the real password of the fixture role `noetaxis_reader`,
//! [`READER_PASSWORD`]; every scan looks for it plain and percent-encoded in
//! upper and lower case hexadecimal, as the marker test of `noetaxis mcp`
//! (tests/daemon_mcp_marker.rs) does, and for the wrong password and the
//! superuser's password the same way.
//! The scanned surfaces are:
//!
//! - the Agent block record, as the protocol serves it and as `noetaxis
//!   daemon agent show` prints it;
//! - its transcript pages, as the protocol serves them and as `noetaxis
//!   daemon agent transcript` prints them;
//! - the workspace's events: the lines of a `noetaxis daemon follow` from
//!   the first event, the event lines of `noetaxisd workspace show` and,
//!   with their payloads, the store;
//! - the approval of the permission request, as the protocol serves it and
//!   as `noetaxis daemon approval list`, `show` and `approve` print it;
//! - the daemon's log, once at the default log level and once at the most
//!   verbose one, and its readiness line;
//! - the run-local MCP configuration file of the turn, read while the turn
//!   runs, and every other file of the state directory but the file
//!   backend's items and the token file, which must hold the local token
//!   alone;
//! - every record of the fake: its arguments and environment and the MCP
//!   configuration it read (`.invocations`), its standard input, the calls
//!   and answers of the MCP server (`.mcp`) and that server's standard
//!   error;
//! - the artifacts of the block's queries, through `noetaxis daemon artifact
//!   show` and `page`, a `noetaxis mcp` bound to the block and one that
//!   refuses to start, and every other `noetaxis daemon` output from the
//!   first registration of a PostgreSQL source on.
//!
//! None of them holds the local token either, and the fake's record of its
//! arguments and environment is checked for it on its own.
//! The scan is shown not to be vacuous: it finds each form of the marker in
//! a text that holds it, and the block's queries really connect with the
//! password.
//!
//! `postgres_support` decides when these tests skip or fail: without
//! `NOETAXIS_TEST_POSTGRES_URL` they skip with a notice, and with `CI` set
//! they fail naming it; the support modules (tests/mcp_support/mod.rs and
//! agents.rs) do the same for the sibling `noetaxisd` and the built fake.
//! A failing scan names the surface and the form it found, never the text
//! around it.
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, with the file secret backend; every wait is for an
//! answer, an output line or a recorded call, polled until [`DEADLINE`], and
//! no fixed sleep gates an assertion.
//!
//! [ADR 0021]: ../../../docs/decisions/0021-credentials-and-secret-storage.md
//! [ADR 0038]: ../../../docs/decisions/0038-mcp-query-tools.md
//! [ADR 0041]: ../../../docs/decisions/0041-claude-code-adapter.md

#[path = "../../noetaxis-core/tests/postgres_support/mod.rs"]
mod postgres_support;

mod mcp_support;

#[path = "mcp_support/agents.rs"]
mod agent_support;

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use agent_support::{FakeClaude, create_agent, request};
use mcp_support::{
    DEADLINE, Daemon, Mcp, csv_dir, failure, mcp_output, noetaxis, noetaxisd, scratch, sqlite_file,
    success, text,
};
use noetaxis_protocol::local;
use postgres_support::{READER_PASSWORD, Server, Url, server};
use serde_json::{Value, json};

/// The tests' name in a skip notice.
const SUITE: &str = "Agent block marker";

/// The Claude Code session ID the fake reports.
const SESSION: &str = "2c9e4b1a-7d3f-4a6e-9b8c-1f2e3d4c5b6a";

/// The read of the query tools, on the fixture's ledger.
const TRANSFERS: &str = "SELECT id, payer, cents FROM ledger.transfers ORDER BY id";

/// A password the reader does not have, which no surface may show either.
const WRONG_PASSWORD: &str = "wrong@reader/pw:17% unsafe";

/// An Agent block ID no daemon knows.
const UNKNOWN_BLOCK: &str = "blk_01jfz8m7r1n5c2h3k4p5q6r7sa";

/// An artifact ID no daemon knows.
const UNKNOWN_ARTIFACT: &str = "art_01jfz8m7r1n5c2h3k4p5q6r7sd";

/// How long a poll pauses between two reads.
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// The hexadecimal digits of a percent-encoding, in upper and lower case.
const UPPER: &[u8; 16] = b"0123456789ABCDEF";
const LOWER: &[u8; 16] = b"0123456789abcdef";

/// `value` with every byte other than an ASCII letter, digit, `-`, `.`, `_`
/// or `~` written as `%` and two digits of `hex`.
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

/// The texts no surface may hold, each with a name a failure shows instead
/// of the text.
struct Secrets {
    needles: Vec<(String, Vec<u8>)>,
}

impl Secrets {
    /// The marker, the wrong password and the superuser's password of
    /// `server`, each plain and percent-encoded in either case, and the
    /// local token `token`.
    fn of(server: &Server, token: &str) -> Self {
        let mut secrets = Self {
            needles: Vec::new(),
        };
        secrets.add_secret("the marker", READER_PASSWORD);
        secrets.add_secret("the wrong password", WRONG_PASSWORD);
        if !server.password.is_empty() {
            secrets.add_secret("the superuser's password", &server.password);
        }
        secrets.add_text("the local token", token);
        secrets
    }

    fn add_secret(&mut self, name: &str, value: &str) {
        self.add_text(&format!("{name}, plain"), value);
        self.add_text(
            &format!("{name}, percent-encoded"),
            &percent_encoded(value, UPPER),
        );
        self.add_text(
            &format!("{name}, percent-encoded in lower case"),
            &percent_encoded(value, LOWER),
        );
    }

    fn add_text(&mut self, name: &str, text: &str) {
        self.needles
            .push((name.to_owned(), text.as_bytes().to_vec()));
    }

    /// The name of the first text `bytes` holds, if any.
    fn find(&self, bytes: &[u8]) -> Option<&str> {
        self.needles
            .iter()
            .find(|(_, needle)| bytes.windows(needle.len()).any(|window| window == needle))
            .map(|(name, _)| name.as_str())
    }

    /// Fails, naming `surface` and the form found, when `bytes` holds one of
    /// the texts.
    fn assert_absent(&self, surface: &str, bytes: impl AsRef<[u8]>) {
        if let Some(found) = self.find(bytes.as_ref()) {
            panic!("{found} is in {surface}");
        }
    }

    /// Shows that the scan is not vacuous: it finds the marker in a text
    /// that holds it, in each of its forms, and the token, and nothing in a
    /// text that holds neither.
    fn prove_not_vacuous(&self, token: &str) {
        for (form, marker) in [
            ("plain", READER_PASSWORD.to_owned()),
            ("percent-encoded", percent_encoded(READER_PASSWORD, UPPER)),
            (
                "percent-encoded in lower case",
                percent_encoded(READER_PASSWORD, LOWER),
            ),
        ] {
            let holding = format!("{{\"item\":{{\"text\":\"before {marker} after\"}}}}");
            assert_eq!(
                self.find(holding.as_bytes()),
                Some(format!("the marker, {form}").as_str()),
                "the scan misses the {form} marker"
            );
        }
        let holding = format!("{{\"env\":{{\"X\":\"{token}\"}}}}");
        assert_eq!(self.find(holding.as_bytes()), Some("the local token"));
        assert_eq!(self.find(b"nothing secret here"), None);
    }
}

/// Every surface the test collected, with its name.
#[derive(Default)]
struct Surfaces {
    texts: Vec<(String, Vec<u8>)>,
}

impl Surfaces {
    fn add(&mut self, surface: impl Into<String>, bytes: impl Into<Vec<u8>>) {
        self.texts.push((surface.into(), bytes.into()));
    }

    /// `noetaxis daemon <args>`, which must succeed, with its stdout and
    /// stderr kept; returns the stdout lines.
    fn daemon(&mut self, daemon: &Daemon, args: &[&str]) -> Vec<String> {
        let output = daemon.client(args);
        let command = format!("noetaxis daemon {} {}", args[0], args[1]);
        self.add(format!("the stdout of {command}"), output.stdout.clone());
        self.add(format!("the stderr of {command}"), output.stderr.clone());
        assert_eq!(output.status.code(), Some(0), "{command}");
        assert!(output.stderr.is_empty(), "{command}");
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// `noetaxisd <args>` on the daemon's store, which must succeed, with its
    /// stdout and stderr kept; returns the stdout.
    fn admin(&mut self, daemon: &Daemon, args: &[&str]) -> String {
        let output = daemon.admin(args);
        let command = format!("noetaxisd {} {}", args[0], args[1]);
        self.add(format!("the stdout of {command}"), output.stdout.clone());
        self.add(format!("the stderr of {command}"), output.stderr.clone());
        assert_eq!(output.status.code(), Some(0), "{command}");
        String::from_utf8(output.stdout).unwrap()
    }

    /// `GET path` on the local listener, which must succeed, with its body
    /// kept; returns the body.
    fn get(&mut self, address: &str, token: &str, path: &str) -> Value {
        let (status, body) = request(address, token, "GET", path, None, None);
        self.add(format!("the body of GET {path}"), body.to_string());
        assert_eq!(status, 200, "{path}: {body}");
        body
    }
}

/// The ID of the `ok <ID> ...` line of `lines`, which a written key's
/// `idempotency-key <KEY>` line may come before.
fn ok_id(lines: &[String]) -> String {
    lines
        .iter()
        .find_map(|line| line.strip_prefix("ok "))
        .and_then(|rest| rest.split(' ').next())
        .unwrap_or_else(|| panic!("no ok line: {lines:?}"))
        .to_owned()
}

/// Writes `content` to the new owner-only (0600) file `path`.
fn owner_only_file(path: &Path, content: &str) {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    file.write_all(content.as_bytes()).unwrap();
}

/// Every file under `dir`, recursively, except under `skipped`.
fn files_under(dir: &Path, skipped: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            if path.starts_with(skipped) {
                continue;
            }
            if path.is_dir() {
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// Polls `reached` every [`POLL_INTERVAL`] until it answers a value, at most
/// until [`DEADLINE`]; `what` names the wait when it ends without one.
fn poll<T>(what: &str, mut reached: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(value) = reached() {
            return value;
        }
        assert!(start.elapsed() < DEADLINE, "no {what} within {DEADLINE:?}");
        thread::sleep(POLL_INTERVAL);
    }
}

/// The JSON lines of `path`, none when it does not exist.
fn json_lines(path: &Path) -> Vec<Value> {
    match fs::read_to_string(path) {
        Ok(text) => text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("cannot read {}: {error}", path.display()),
    }
}

/// The stdout and the stderr of `noetaxis daemon follow` on the workspace
/// `workspace_id` of `daemon` from its first event, read through the event
/// `latest`, each line within [`DEADLINE`], after which it is killed.
fn follow(daemon: &Daemon, workspace_id: &str, latest: u64) -> (String, String) {
    let mut child = Command::new(noetaxis())
        .arg("daemon")
        .arg("--state-dir")
        .arg(&daemon.state_dir)
        .args(["follow", workspace_id, "--after", "0"])
        .env_remove("NOETAXIS_STATE_DIR")
        .env_remove("NOETAXIS_DEVICE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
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
    let mut stderr = child.stderr.take().unwrap();
    let stderr = thread::spawn(move || {
        let mut text = Vec::new();
        let _ = stderr.read_to_end(&mut text);
        String::from_utf8_lossy(&text).into_owned()
    });
    let last = format!("event {latest} ");
    let mut followed = Vec::new();
    loop {
        let line = lines
            .recv_timeout(DEADLINE)
            .unwrap_or_else(|_| panic!("no event {latest} within {DEADLINE:?}"));
        let done = line.starts_with(&last);
        followed.push(line);
        if done {
            break;
        }
    }
    child.kill().unwrap();
    child.wait().unwrap();
    (followed.join("\n"), stderr.join().unwrap())
}

/// The messages of the log `log`, each line parsed as one record.
fn messages(log: &str) -> Vec<String> {
    log.lines()
        .map(|line| {
            let record: Value = serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("a log line is not a record: {error}"));
            record["message"].as_str().unwrap().to_owned()
        })
        .collect()
}

/// The marker test at the log level `log_level`, the default one when
/// `None`; see the module documentation.
fn marker_reaches_no_agent_block_surface(test: &str, log_level: Option<&str>) {
    let Some(server) = server() else { return };
    let Some(binary) = noetaxisd(SUITE) else {
        return;
    };
    let dir = scratch("noetaxis-cli-daemon-agent-marker", test);
    let Some(fake) = FakeClaude::install(&dir.join("fake"), SUITE) else {
        return;
    };
    let password_file = dir.join("reader-password");
    owner_only_file(&password_file, &format!("{READER_PASSWORD}\n"));
    let mut extra = vec!["--claude-code", fake.path()];
    if let Some(level) = log_level {
        extra.extend(["--log-level", level]);
    }
    let mut daemon = Daemon::start(&binary, &dir.join("state"), &extra);
    let token = daemon.token();
    let secrets = Secrets::of(server, &token);
    secrets.prove_not_vacuous(&token);
    let address = daemon
        .readiness
        .split(' ')
        .find_map(|field| field.strip_prefix("listen="))
        .unwrap()
        .to_owned();
    let mut surfaces = Surfaces::default();
    surfaces.add("the daemon's readiness line", daemon.readiness.clone());

    // The sources beside the PostgreSQL ones, then the marker, by reference
    // in an owner-only file and inline in the URL, which the daemon moves to
    // its file backend; each PostgreSQL source connects with it.
    let (workspace_id, session_id) = daemon.workspace("marker");
    let shop = daemon.register(&workspace_id, "shop", "sqlite", &sqlite_file());
    daemon.discover(&shop);
    let activity = daemon.register(&workspace_id, "activity", "csv", &csv_dir());
    daemon.discover(&activity);
    let bare = Url {
        password: None,
        ..server.reader()
    }
    .build();
    let by_reference = ok_id(&surfaces.daemon(
        &daemon,
        &[
            "source",
            "register",
            &workspace_id,
            "ledger-file",
            &bare,
            "--kind",
            "postgres",
            "--password-file",
            password_file.to_str().unwrap(),
        ],
    ));
    let inline = ok_id(&surfaces.daemon(
        &daemon,
        &[
            "source",
            "register",
            &workspace_id,
            "ledger-inline",
            &server.reader().build(),
            "--kind",
            "postgres",
        ],
    ));
    let postgres = [by_reference.as_str(), inline.as_str()];
    for source in postgres {
        surfaces.daemon(&daemon, &["source", "discover", source]);
    }
    let allowed = surfaces.admin(
        &daemon,
        &[
            "workspace",
            "approvals",
            "set",
            "--allow-tool",
            "Read",
            &workspace_id,
        ],
    );
    assert!(allowed.contains("claude_code_tools=Read"), "{allowed}");

    // The turn: a permission request the allow list answers, one that
    // needs an approval, a read on each PostgreSQL source and a statement
    // the server rejects, all through the block's MCP server, then a wait
    // while the test reads the turn's MCP configuration.
    let query = |source: &str, statement: &str, key: &str| {
        json!({ "mcp_call": {
            "name": "execute_query",
            "arguments": {"source_id": source, "statement": statement, "idempotency_key": key},
        }})
    };
    fake.play(&[json!({ "steps": [
        { "emit": {"type": "system", "subtype": "init", "session_id": SESSION,
                   "mcp_servers": [{"name": "noetaxis", "status": "connected"}]} },
        { "permission": {"tool_name": "Read", "input": {"file_path": "notes.txt"},
                         "tool_use_id": "toolu_read"} },
        { "permission": {"tool_name": "Bash", "input": {"command": "wc -l notes.txt"},
                         "tool_use_id": "toolu_bash"} },
        query(&by_reference, TRANSFERS, "agent-read-file"),
        query(&inline, TRANSFERS, "agent-read-inline"),
        query(&by_reference, "SELECT nope FROM ledger.transfers", "agent-rejected"),
        { "wait": "scanned" },
        { "emit": {"type": "assistant", "session_id": SESSION, "message": {"role": "assistant",
                   "content": [{"type": "text", "text": "There are five transfers."}]}} },
        { "emit": {"type": "result", "subtype": "success", "is_error": false, "duration_ms": 10,
                   "result": "There are five transfers.", "session_id": SESSION} },
    ]})]);
    let block_id = create_agent(
        &address,
        &token,
        &session_id,
        "How many transfers are there?",
    );

    // The local owner approves the permission request that needs it.
    let approval_id = poll("pending approval", || {
        let (status, body) = request(
            &address,
            &token,
            "GET",
            &local::approvals_path(&workspace_id),
            None,
            None,
        );
        assert_eq!(status, 200, "{body}");
        body["approvals"]
            .as_array()
            .unwrap()
            .iter()
            .find(|approval| approval["state"] == "pending")
            .map(|approval| approval["id"].as_str().unwrap().to_owned())
    });
    let approved = surfaces.daemon(&daemon, &["approval", "approve", &approval_id]);
    assert!(
        approved[0].starts_with(&format!("ok {approval_id} seq=")),
        "{approved:?}"
    );

    // Every call reached the daemon through the block's MCP server: both
    // permissions allowed, both reads connected with the marker, and the
    // rejected statement failed.
    let calls = poll("five MCP calls", || {
        let calls = json_lines(&fake.file(".mcp"));
        (calls.len() >= 5).then_some(calls)
    });
    assert_eq!(calls.len(), 5, "{calls:?}");
    for call in &calls[..2] {
        assert_eq!(call["tool"], "permission_prompt", "{call}");
        assert_eq!(call["answer"]["behavior"], "allow", "{call}");
    }
    let mut artifacts = Vec::new();
    for call in &calls[2..4] {
        let answer = &call["response"]["structuredContent"];
        assert_eq!(answer["row_count"], 5, "{call}");
        artifacts.push(answer["artifact_id"].as_str().unwrap().to_owned());
    }
    assert_eq!(
        calls[4]["response"]["structuredContent"]["error"]["code"], "query_failed",
        "{:?}",
        calls[4]
    );

    // The run-local MCP configuration of the turn, while the turn runs.
    let runs: Vec<PathBuf> = fs::read_dir(daemon.state_dir.join("agent-runs"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(runs.len(), 1, "{runs:?}");
    surfaces.add(
        "the run-local MCP configuration",
        fs::read(&runs[0]).unwrap(),
    );
    fake.tell("scanned");
    let block = poll("the end of the turn", || {
        let (status, body) = request(
            &address,
            &token,
            "GET",
            &local::agent_block_path(&block_id),
            None,
            None,
        );
        assert_eq!(status, 200, "{body}");
        (body["agent"]["state"] != "running").then_some(body)
    });
    assert_eq!(block["agent"]["state"], "idle", "{block}");

    // The block, its transcript and its approval, through the protocol and
    // the client.
    surfaces.get(&address, &token, &local::agent_block_path(&block_id));
    let page = surfaces.get(
        &address,
        &token,
        &local::agent_transcript_uri(&block_id, 0, 500),
    );
    let kinds: Vec<&str> = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["entry"]["kind"].as_str().unwrap())
        .collect();
    for kind in ["permission_request", "permission_outcome", "turn_result"] {
        assert!(kinds.contains(&kind), "{kinds:?}");
    }
    surfaces.get(&address, &token, &local::approvals_path(&workspace_id));
    surfaces.get(&address, &token, &local::approval_path(&approval_id));
    surfaces.daemon(&daemon, &["agent", "show", &block_id]);
    let printed = surfaces.daemon(&daemon, &["agent", "transcript", &block_id]);
    assert_eq!(printed.len(), kinds.len(), "{printed:?}");
    surfaces.daemon(&daemon, &["approval", "list", &workspace_id]);
    surfaces.daemon(&daemon, &["approval", "show", &approval_id]);

    // The artifacts of the block's queries, which name the block, through
    // the client and through a `noetaxis mcp` bound to the block; a server
    // bound to a block no daemon knows refuses to start.
    for artifact in &artifacts {
        let shown = surfaces.daemon(&daemon, &["artifact", "show", artifact]);
        assert!(
            shown
                .iter()
                .any(|line| line.contains(&format!("origin_block={block_id}"))),
            "{shown:?}"
        );
        let rows = surfaces.daemon(&daemon, &["artifact", "page", artifact]);
        assert_eq!(rows.len(), 6, "{rows:?}");
    }
    let mut bound_args = daemon.mcp_args(&workspace_id, &session_id);
    bound_args.extend([OsString::from("--agent-block"), block_id.clone().into()]);
    let bound = Mcp::start(&bound_args);
    let (name, _, tools_capability, _) = bound.server();
    assert_eq!((name.as_str(), tools_capability), ("noetaxis", true));
    assert_eq!(
        bound.tools().last().map(|tool| tool.name.to_string()),
        Some("permission_prompt".to_owned())
    );
    let page = bound.call(
        "inspect_artifact",
        json!({"artifact_id": artifacts[0], "offset": 1, "limit": 2}),
    );
    surfaces.add("the result of inspect_artifact", text(&page));
    assert_eq!(success(&page)["rows"], json!([[2, 20, 250], [3, 10, 9900]]));
    let unknown = bound.call("inspect_artifact", json!({"artifact_id": UNKNOWN_ARTIFACT}));
    surfaces.add("the result of an unknown inspect_artifact", text(&unknown));
    assert_eq!(failure(&unknown).0, "unknown_artifact");
    assert_eq!(bound.stderr(), "");
    surfaces.add("the stdout of the bound noetaxis mcp", bound.stdout());
    surfaces.add("the stderr of the bound noetaxis mcp", bound.stderr());
    assert_eq!(bound.close().code(), Some(0));
    let mut refused_args = daemon.mcp_args(&workspace_id, &session_id);
    refused_args.extend([OsString::from("--agent-block"), UNKNOWN_BLOCK.into()]);
    let refused = mcp_output(&refused_args);
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    surfaces.add("the stdout of a refused noetaxis mcp", refused.stdout);
    surfaces.add("the stderr of a refused noetaxis mcp", refused.stderr);

    // The workspace's events from the first one, as the client follows them
    // and as `noetaxisd workspace show` lists them.
    let snapshot = surfaces.daemon(&daemon, &["snapshot", &workspace_id]);
    let latest: u64 = snapshot[0]
        .strip_prefix(&format!("snapshot {workspace_id} seq="))
        .unwrap_or_else(|| panic!("not a snapshot line: {snapshot:?}"))
        .parse()
        .unwrap();
    let (followed, stderr) = follow(&daemon, &workspace_id, latest);
    assert!(
        followed.contains(&format!("agent.turn_ended {block_id}")),
        "no agent.turn_ended event"
    );
    surfaces.add("the stdout of noetaxis daemon follow", followed);
    surfaces.add("the stderr of noetaxis daemon follow", stderr);
    let events = surfaces.admin(&daemon, &["workspace", "show", &workspace_id]);
    assert!(
        events.contains(&format!("agent.item_appended {block_id}")),
        "{events}"
    );

    // Every record of the fake: its arguments and environment, which must
    // not hold the local token, the MCP configuration it read, its standard
    // input, the MCP calls with their answers and the server's stderr.
    let invocations = fs::read(fake.file(".invocations")).unwrap();
    assert!(
        !invocations
            .windows(token.len())
            .any(|window| window == token.as_bytes()),
        "the local token is in the arguments or the environment of Claude Code"
    );
    let recorded = json_lines(&fake.file(".invocations"));
    assert_eq!(recorded.len(), 1);
    assert!(recorded[0]["mcp_config"].is_object(), "{:?}", recorded[0]);
    surfaces.add("the fake's arguments and environment", invocations);
    for suffix in [".stdin", ".mcp", ".mcp-stderr"] {
        surfaces.add(
            format!("the fake's {suffix} record"),
            fs::read(fake.file(suffix)).unwrap(),
        );
    }

    // The log, empty at the default level and holding the turn at the most
    // verbose one.
    let log = daemon.stop();
    match log_level {
        None => assert_eq!(log, ""),
        Some(_) => {
            let logged = messages(&log);
            for message in [
                "source registered",
                "agent turn started",
                "agent turn ended",
                "query ended",
            ] {
                assert!(
                    logged.iter().any(|logged| logged == message),
                    "no {message} record"
                );
            }
        }
    }
    surfaces.add("the daemon's log", log);

    // The store, which holds every event with its payload, the block, its
    // transcript and the approval, and every other file of the state
    // directory but the file backend's own items and the token file, which
    // holds the local token and nothing else.
    let files = files_under(&daemon.state_dir, &daemon.state_dir.join("secrets"));
    for source in postgres {
        assert!(files.contains(&daemon.graph(source)), "{files:?}");
    }
    let token_file = daemon.state_dir.join("local-token");
    for file in &files {
        if *file == token_file {
            assert_eq!(fs::read_to_string(file).unwrap().trim_end(), token);
            continue;
        }
        secrets.assert_absent(&file.display().to_string(), fs::read(file).unwrap());
    }
    for (surface, bytes) in &surfaces.texts {
        secrets.assert_absent(surface, bytes);
    }
}

#[test]
fn the_marker_reaches_no_agent_block_surface_at_the_default_log_level() {
    marker_reaches_no_agent_block_surface("default-level", None);
}

#[test]
fn the_marker_reaches_no_agent_block_surface_at_the_most_verbose_log_level() {
    marker_reaches_no_agent_block_surface("trace-level", Some("trace"));
}
