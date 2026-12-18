//! The secret marker test of `noetaxis mcp`: with the password of a
//! PostgreSQL source registered once by reference and once inline, every
//! tool is called through the built `noetaxis mcp`, failing calls included,
//! and no surface the tools reach shows the password
//! ([ADR 0021], [ADR 0033], [ADR 0038]).
//! The query tools run on each PostgreSQL source over connections made with
//! the password: `execute_query` for a read that completes, a write the
//! daemon refuses, a statement the server rejects, a statement past the
//! policy's timeout and a source the policy denies, and `inspect_artifact`
//! for a page of each result and for an artifact no one has.
//!
//! The marker is the real password of the fixture role `noetaxis_reader`,
//! [`READER_PASSWORD`], which holds an at sign, a slash, a colon, a percent
//! sign and a space; every scan looks for it plain and percent-encoded in
//! upper and lower case hexadecimal, as the daemon's marker test
//! (crates/noetaxis-daemon/tests/sources_postgres.rs) does, and for the
//! wrong password the test plants and the superuser's password the same way.
//! The scanned surfaces are every tool result, the whole stdout and stderr of
//! the `noetaxis mcp` child, those of a `noetaxis mcp` that refused to start,
//! every `noetaxis daemon` output from the first registration of a
//! PostgreSQL source on, the agent queries' `query show`, `artifact show` and
//! `artifact page` outputs, the outputs of `noetaxisd workspace policy`, the
//! workspace's snapshot, its events (the lines of a `noetaxis daemon follow`
//! from the first event, which carry the agent queries' attribution, the
//! event lines of `noetaxisd workspace show` and, with their payloads, the
//! store), the agent queries' artifact files, every other file of the state
//! directory but the file backend's items, and the daemon's stdout and log,
//! once at the default log level and once at the most verbose one.
//! The scan is shown not to be vacuous: it finds each form of the marker in
//! a text that holds it, and the sources really connect with the password.
//!
//! `postgres_support` decides when these tests skip or fail: without
//! `NOETAXIS_TEST_POSTGRES_URL` they skip with a notice, and with `CI` set
//! they fail naming it; the support module (tests/mcp_support/mod.rs) does
//! the same for the sibling `noetaxisd`.
//! A failing scan names the surface and the form it found, never the text
//! around it.
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, with the file secret backend; no fixed sleep gates
//! an assertion.
//!
//! [ADR 0021]: ../../../docs/decisions/0021-credentials-and-secret-storage.md
//! [ADR 0033]: ../../../docs/decisions/0033-mcp-read-tools-and-output-bounds.md
//! [ADR 0038]: ../../../docs/decisions/0038-mcp-query-tools.md

#[path = "../../noetaxis-core/tests/postgres_support/mod.rs"]
mod postgres_support;

mod mcp_support;

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;

use mcp_support::{
    DEADLINE, Daemon, Mcp, csv_dir, failure, mcp_output, noetaxis, noetaxisd, scratch, sqlite_file,
    success, text,
};
use postgres_support::{READER_PASSWORD, Server, Url, server};
use serde_json::{Value, json};

/// The tests' name in a skip notice.
const SUITE: &str = "daemon MCP marker";

/// The tools the server declares, in the order it lists them.
const TOOLS: [&str; 12] = [
    "list_sources",
    "describe_schema",
    "describe_table",
    "list_relationships",
    "get_semantic_model",
    "resolve_term",
    "list_metrics",
    "validate_sql",
    "get_verified_knowledge",
    "execute_query",
    "inspect_artifact",
    "propose_semantic_correction",
];

/// The read of the query tools, on the fixture's ledger.
const TRANSFERS: &str = "SELECT id, payer, cents FROM ledger.transfers ORDER BY id";

/// A password the reader does not have, which the test writes into the
/// password file to make the source unavailable.
const WRONG_PASSWORD: &str = "wrong@reader/pw:17% unsafe";

/// A source ID no daemon knows.
const UNKNOWN_SOURCE: &str = "src_01jfz8m7r1n5c2h3k4p5q6r7sb";

/// An artifact ID no daemon knows.
const UNKNOWN_ARTIFACT: &str = "art_01jfz8m7r1n5c2h3k4p5q6r7sd";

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
    /// `server`, each plain and percent-encoded in either case.
    fn of(server: &Server) -> Self {
        let mut secrets = Self {
            needles: Vec::new(),
        };
        secrets.add_secret("the marker", READER_PASSWORD);
        secrets.add_secret("the wrong password", WRONG_PASSWORD);
        if !server.password.is_empty() {
            secrets.add_secret("the superuser's password", &server.password);
        }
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
    /// that holds it, in each of its forms, and nothing in a text that does
    /// not.
    fn prove_not_vacuous(&self) {
        for (form, marker) in [
            ("plain", READER_PASSWORD.to_owned()),
            ("percent-encoded", percent_encoded(READER_PASSWORD, UPPER)),
            (
                "percent-encoded in lower case",
                percent_encoded(READER_PASSWORD, LOWER),
            ),
        ] {
            let holding = format!("{{\"error\":{{\"message\":\"before {marker} after\"}}}}");
            assert_eq!(
                self.find(holding.as_bytes()),
                Some(format!("the marker, {form}").as_str()),
                "the scan misses the {form} marker"
            );
        }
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

    /// Calls the tool `name` of `mcp` with `arguments`, keeps its result's
    /// text and returns the result.
    fn call(&mut self, mcp: &Mcp, name: &str, arguments: Value) -> rmcp::model::CallToolResult {
        let result = mcp.call(name, arguments);
        self.add(format!("the result of {name}"), text(&result));
        result
    }

    /// The code of the tool error the call of `name` answers.
    fn failed(&mut self, mcp: &Mcp, name: &str, arguments: Value) -> String {
        let (code, message) = failure(&self.call(mcp, name, arguments));
        assert!(!message.is_empty(), "{name}");
        code
    }
}

/// The `ok <ID> ...` line of `lines`, which a written key's
/// `idempotency-key <KEY>` line may come before.
fn ok_line(lines: &[String]) -> &str {
    lines
        .iter()
        .find(|line| line.starts_with("ok "))
        .unwrap_or_else(|| panic!("no ok line: {lines:?}"))
}

/// The ID of the `ok <ID> ...` line of `lines`.
fn ok_id(lines: &[String]) -> String {
    ok_line(lines)
        .strip_prefix("ok ")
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
fn marker_reaches_no_mcp_surface(test: &str, log_level: Option<&str>) {
    let Some(server) = server() else { return };
    let Some(binary) = noetaxisd(SUITE) else {
        return;
    };
    let dir = scratch("noetaxis-cli-daemon-mcp-marker", test);
    let password_file = dir.join("reader-password");
    owner_only_file(&password_file, &format!("{READER_PASSWORD}\n"));
    let shop_file = dir.join("shop.db");
    fs::copy(sqlite_file(), &shop_file).unwrap();
    let extra: Vec<&str> = log_level
        .map(|level| vec!["--log-level", level])
        .unwrap_or_default();
    let mut daemon = Daemon::start(&binary, &dir.join("state"), &extra);
    let secrets = Secrets::of(server);
    secrets.prove_not_vacuous();
    let token = daemon.token();
    let mut surfaces = Surfaces::default();
    surfaces.add("the daemon's readiness line", daemon.readiness.clone());

    // Before the daemon is given any password: the workspaces and the
    // sources beside the PostgreSQL ones, a SQLite copy of the core's
    // fixture and the CSV fixtures.
    let (workspace_id, session_id) = daemon.workspace("marker");
    let (other_workspace, _) = daemon.workspace("other");
    let shop = daemon.register(&workspace_id, "shop", "sqlite", &shop_file);
    daemon.discover(&shop);
    let activity = daemon.register(&workspace_id, "activity", "csv", &csv_dir());
    daemon.discover(&activity);

    // The marker, by reference in an owner-only file and inline in the URL,
    // which the daemon moves to its file backend.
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
    // Each connects with the marker: discovery reads the fixture's tables.
    let postgres = [by_reference.as_str(), inline.as_str()];
    for (source, credential) in postgres.iter().zip([
        format!("credential file {}", password_file.display()),
        "credential stored file".to_owned(),
    ]) {
        let discovered = surfaces.daemon(&daemon, &["source", "discover", source]);
        assert!(
            ok_line(&discovered).contains(" revision=1 tables="),
            "{discovered:?}"
        );
        let shown = surfaces.daemon(&daemon, &["source", "show", source]);
        assert_eq!(shown.get(1), Some(&credential), "{shown:?}");
        assert!(
            shown.contains(&"table ledger.transfers".to_owned()),
            "{shown:?}"
        );
    }
    surfaces.daemon(&daemon, &["source", "list", &workspace_id]);

    // Every read tool on each PostgreSQL source, through `noetaxis mcp`.
    let mcp = Mcp::start(&daemon.mcp_args(&workspace_id, &session_id));
    let (name, _, tools_capability, _) = mcp.server();
    assert_eq!((name.as_str(), tools_capability), ("noetaxis", true));
    let declared: Vec<String> = mcp
        .tools()
        .iter()
        .map(|tool| tool.name.to_string())
        .collect();
    assert_eq!(declared, TOOLS);
    let sources = success(&surfaces.call(&mcp, "list_sources", json!({})));
    assert_eq!(sources["sources"].as_array().unwrap().len(), 4);
    for source in postgres {
        let schema = success(&surfaces.call(&mcp, "describe_schema", json!({"source_id": source})));
        assert!(
            schema["tables"]
                .as_array()
                .unwrap()
                .iter()
                .any(|table| table["schema"] == "ledger" && table["name"] == "transfers"),
            "{schema}"
        );
        let table = success(&surfaces.call(
            &mcp,
            "describe_table",
            json!({"source_id": source, "table": "transfers", "schema": "ledger"}),
        ));
        assert_eq!(table["table"], "transfers");
        for (name, arguments) in [
            ("list_relationships", json!({"source_id": source})),
            ("get_semantic_model", json!({"source_id": source})),
            (
                "resolve_term",
                json!({"source_id": source, "term": "transfers"}),
            ),
            ("list_metrics", json!({"source_id": source})),
            ("get_verified_knowledge", json!({"source_id": source})),
        ] {
            success(&surfaces.call(&mcp, name, arguments));
        }
        // A read is routed to PostgreSQL over a connection made with the
        // marker; each write is refused, and nothing runs.
        let validated = success(&surfaces.call(
            &mcp,
            "validate_sql",
            json!({
                "source_id": source,
                "statements": [
                    "SELECT id FROM ledger.transfers",
                    "DELETE FROM ledger.transfers",
                    "DROP TABLE ledger.transfers",
                ],
            }),
        ));
        let results = validated["results"].as_array().unwrap();
        assert_eq!(results[0]["read_only"], true, "{validated}");
        assert_eq!(results[0]["route"]["engine"], "postgres", "{validated}");
        for write in &results[1..] {
            assert_eq!(write["refusal"]["code"], "read_only", "{validated}");
        }
    }

    // The query tools on each PostgreSQL source, over connections made with
    // the marker: a read that completes and a page of its artifact, then the
    // calls that fail, a write the daemon refuses, a statement the server
    // rejects, a statement past the policy's timeout and a source the policy
    // denies, each set and reset with `noetaxisd workspace policy`.
    let mut completed = Vec::new();
    for (index, source) in postgres.iter().enumerate() {
        let execute = |statement: &str, key: &str| {
            json!({
                "source_id": source,
                "statement": statement,
                "idempotency_key": format!("{key}-{index}"),
            })
        };
        let executed = success(&surfaces.call(&mcp, "execute_query", execute(TRANSFERS, "read")));
        assert_eq!(
            (&executed["row_count"], &executed["truncated"]),
            (&json!(5), &json!(false)),
            "{executed}"
        );
        let artifact = executed["artifact_id"].as_str().unwrap().to_owned();
        let page = success(&surfaces.call(
            &mcp,
            "inspect_artifact",
            json!({"artifact_id": artifact, "offset": 1, "limit": 2}),
        ));
        assert_eq!(page["rows"], json!([[2, 20, 250], [3, 10, 9900]]));
        let query = executed["query_id"].as_str().unwrap().to_owned();
        completed.push((query, artifact));
        for (statement, key, code) in [
            ("DELETE FROM ledger.transfers", "write", "read_only"),
            (
                "SELECT nope FROM ledger.transfers",
                "rejected",
                "query_failed",
            ),
        ] {
            assert_eq!(
                surfaces.failed(&mcp, "execute_query", execute(statement, key)),
                code
            );
        }
        let policy = |surfaces: &mut Surfaces, args: &[&str]| {
            let mut command = vec!["workspace", "policy"];
            command.extend(args);
            command.push(&workspace_id);
            let output = daemon.admin(&command);
            surfaces.add("the stdout of noetaxisd workspace policy", output.stdout);
            surfaces.add("the stderr of noetaxisd workspace policy", output.stderr);
            assert_eq!(output.status.code(), Some(0), "{command:?}");
        };
        policy(&mut surfaces, &["set", "--statement-timeout-ms", "100"]);
        assert_eq!(
            surfaces.failed(
                &mcp,
                "execute_query",
                execute("SELECT 1 AS slept FROM pg_sleep(30)", "timeout"),
            ),
            "statement_timeout"
        );
        policy(&mut surfaces, &["set", "--allow-source", &shop]);
        assert_eq!(
            surfaces.failed(&mcp, "execute_query", execute(TRANSFERS, "denied")),
            "policy_denied"
        );
        policy(&mut surfaces, &["reset"]);
    }
    assert_eq!(
        surfaces.failed(
            &mcp,
            "inspect_artifact",
            json!({"artifact_id": UNKNOWN_ARTIFACT}),
        ),
        "unknown_artifact"
    );

    // Calls that fail: an unknown source for every tool that names one, an
    // unknown table, and sources made unavailable.
    for name in TOOLS
        .iter()
        .filter(|name| !matches!(**name, "list_sources" | "inspect_artifact"))
    {
        let arguments = match *name {
            "describe_table" => json!({"source_id": UNKNOWN_SOURCE, "table": "transfers"}),
            "resolve_term" => json!({"source_id": UNKNOWN_SOURCE, "term": "transfers"}),
            "validate_sql" => json!({"source_id": UNKNOWN_SOURCE, "statements": ["SELECT 1"]}),
            "execute_query" => json!({
                "source_id": UNKNOWN_SOURCE,
                "statement": "SELECT 1",
                "idempotency_key": "unknown-source",
            }),
            "propose_semantic_correction" => json!({
                "source_id": UNKNOWN_SOURCE,
                "relationship_key": "ledger.transfers.payer->ledger.accounts.id",
                "verdict": "accepted",
                "idempotency_key": "unknown-source",
            }),
            _ => json!({"source_id": UNKNOWN_SOURCE}),
        };
        assert_eq!(surfaces.failed(&mcp, name, arguments), "unknown_source");
    }
    assert_eq!(
        surfaces.failed(
            &mcp,
            "describe_table",
            json!({"source_id": inline, "table": "nope", "schema": "ledger"}),
        ),
        "unknown_table"
    );
    let validate = |source: &str| json!({"source_id": source, "statements": ["SELECT 1"]});
    fs::remove_file(&shop_file).unwrap();
    assert_eq!(
        surfaces.failed(&mcp, "validate_sql", validate(&shop)),
        "source_unavailable"
    );
    // The password file comes to hold a wrong password, then goes: the
    // source that read the marker from it is unavailable, and the inline one
    // still connects.
    let execute = |key: &str| {
        json!({
            "source_id": by_reference,
            "statement": TRANSFERS,
            "idempotency_key": key,
        })
    };
    fs::write(&password_file, format!("{WRONG_PASSWORD}\n")).unwrap();
    assert_eq!(
        surfaces.failed(&mcp, "validate_sql", validate(&by_reference)),
        "source_unavailable"
    );
    assert_eq!(
        surfaces.failed(&mcp, "execute_query", execute("wrong-password")),
        "source_unavailable"
    );
    fs::remove_file(&password_file).unwrap();
    assert_eq!(
        surfaces.failed(&mcp, "validate_sql", validate(&by_reference)),
        "secret_unavailable"
    );
    assert_eq!(
        surfaces.failed(&mcp, "execute_query", execute("no-password")),
        "secret_unavailable"
    );
    success(&surfaces.call(&mcp, "validate_sql", validate(&inline)));
    assert_eq!(mcp.stderr(), "");
    surfaces.add("the stdout of noetaxis mcp", mcp.stdout());
    surfaces.add("the stderr of noetaxis mcp", mcp.stderr());
    assert_eq!(mcp.close().code(), Some(0));

    // A server that refuses to start: the session is not of the workspace.
    let refused = mcp_output(&daemon.mcp_args(&other_workspace, &session_id));
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    surfaces.add("the stdout of a refused noetaxis mcp", refused.stdout);
    surfaces.add("the stderr of a refused noetaxis mcp", refused.stderr);

    // The workspace's snapshot, every query of it and every artifact of the
    // agent queries that completed, and its events from the first one, those
    // of the agent queries with their attribution.
    let snapshot = surfaces.daemon(&daemon, &["snapshot", &workspace_id]);
    let latest: u64 = snapshot[0]
        .strip_prefix(&format!("snapshot {workspace_id} seq="))
        .unwrap_or_else(|| panic!("not a snapshot line: {snapshot:?}"))
        .parse()
        .unwrap();
    let query_lines: Vec<&String> = snapshot
        .iter()
        .filter(|line| line.starts_with("query "))
        .collect();
    // A read, a write, a rejected statement and a timeout on each source,
    // and the two calls of the source whose password went: a denied call
    // records no query.
    assert_eq!(query_lines.len(), 10, "{snapshot:?}");
    for line in query_lines {
        let query = line.split(' ').nth(1).unwrap();
        surfaces.daemon(&daemon, &["query", "show", query]);
    }
    for (query, artifact) in &completed {
        let shown = surfaces.daemon(&daemon, &["artifact", "show", artifact]);
        assert!(
            shown.contains(&format!(
                "provenance session={session_id} query={query} origin_block=none"
            )),
            "{shown:?}"
        );
        let page = surfaces.daemon(&daemon, &["artifact", "page", artifact]);
        assert_eq!(page.len(), 6, "{page:?}");
    }
    let (followed, stderr) = follow(&daemon, &workspace_id, latest);
    let attribution = format!(" agent=local_owner session={session_id} ");
    assert!(
        followed
            .lines()
            .any(|line| line.contains(" query.failed ") && line.contains(&attribution)),
        "no attributed query.failed event"
    );
    surfaces.add("the stdout of noetaxis daemon follow", followed);
    surfaces.add("the stderr of noetaxis daemon follow", stderr);
    let shown = daemon.admin(&["workspace", "show", &workspace_id]);
    assert_eq!(shown.status.code(), Some(0), "{shown:?}");
    let events = String::from_utf8(shown.stdout.clone()).unwrap();
    assert!(
        events.contains(&format!("source.registered {by_reference}"))
            && events.contains(&format!("source.discovered {inline}")),
        "{events}"
    );
    surfaces.add("the event lines of noetaxisd workspace show", shown.stdout);
    surfaces.add("the stderr of noetaxisd workspace show", shown.stderr);

    // The log, empty at the default level and holding the registrations and
    // discoveries at the most verbose one.
    let log = daemon.stop();
    let logged = messages(&log);
    match log_level {
        None => assert_eq!(log, ""),
        Some(_) => {
            for message in [
                "source registered",
                "source discovered",
                "query queued",
                "query ended",
                "agent query denied by the query policy",
            ] {
                assert!(
                    logged.iter().any(|logged| logged == message),
                    "no {message} record"
                );
            }
        }
    }
    surfaces.add("the daemon's log", log);

    // The store, which holds every event with its payload, its -wal file,
    // the graph files of the PostgreSQL sources and every other file of the
    // state directory but the file backend's own items.
    let files = files_under(&daemon.state_dir, &daemon.state_dir.join("secrets"));
    for source in postgres {
        assert!(files.contains(&daemon.graph(source)), "{files:?}");
    }
    for (query, _) in &completed {
        let artifact_file = daemon
            .state_dir
            .join("artifacts")
            .join(format!("{query}.arrow"));
        assert!(files.contains(&artifact_file), "{files:?}");
    }
    let store: Vec<u8> = files
        .iter()
        .filter(|file| {
            file.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("store.sqlite3"))
        })
        .flat_map(|file| fs::read(file).unwrap())
        .collect();
    assert!(
        store
            .windows(by_reference.len())
            .any(|window| window == by_reference.as_bytes()),
        "the store files hold no event of the source"
    );
    for file in &files {
        secrets.assert_absent(&file.display().to_string(), fs::read(file).unwrap());
    }

    // Every output; none holds the local token either.
    for (surface, bytes) in &surfaces.texts {
        secrets.assert_absent(surface, bytes);
        assert!(
            !bytes
                .windows(token.len())
                .any(|window| window == token.as_bytes()),
            "the local token is in {surface}"
        );
    }
}

#[test]
fn the_marker_reaches_no_mcp_surface_at_the_default_log_level() {
    marker_reaches_no_mcp_surface("default-level", None);
}

#[test]
fn the_marker_reaches_no_mcp_surface_at_the_most_verbose_log_level() {
    marker_reaches_no_mcp_surface("trace-level", Some("trace"));
}
