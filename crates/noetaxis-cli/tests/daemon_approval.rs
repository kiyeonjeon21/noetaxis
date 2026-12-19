//! `noetaxis daemon approval` end to end: the built `noetaxis` binary lists,
//! shows, watches, approves and denies the approvals of a real `noetaxisd
//! run`, as a local client over its loopback listener and as an enrolled
//! device over its TLS remote listener.
//!
//! The daemon is the `noetaxisd` binary next to the `noetaxis` binary under
//! test, which `cargo test --workspace` builds with it.
//! When it is absent, as in `cargo test -p noetaxis-cli` alone, these tests
//! skip with a notice, and they fail instead when `CI` is set, as the
//! PostgreSQL tests do.
//!
//! An approval comes from a semantic correction an agent proposes; the tests
//! propose one over the protocol themselves, as one plain HTTP/1.1 request
//! to the local listener with the local token, on a discovered source of the
//! core's SQLite sample database.
//!
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, listening on ports the operating system chose, so
//! copies of this binary run side by side.
//! No fixed sleep gates an assertion: every wait is for the readiness line,
//! an output line or an exit, with a generous deadline.

#[path = "../../noetaxis-daemon/tests/scratch_support/mod.rs"]
mod scratch_support;

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::Once;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use scratch_support::Scratch;
use serde_json::{Value, json};

/// How long a test waits for a line, an answer or an exit before it fails.
const DEADLINE: Duration = Duration::from_secs(120);

/// The inferred relationship of the sample database, which no decision
/// approved.
const INFERRED: &str = "Shipments.order_id->Orders.id";

/// A declared relationship of the sample database, which no decision
/// approved either.
const DECLARED: &str = "OrderItems.sku->Products.sku";

/// The `noetaxisd` binary next to the `noetaxis` binary under test, or `None`
/// when it is absent outside CI.
fn noetaxisd() -> Option<PathBuf> {
    let path = Path::new(env!("CARGO_BIN_EXE_noetaxis")).with_file_name("noetaxisd");
    if path.is_file() {
        return Some(path);
    }
    if std::env::var_os("CI").is_some_and(|value| !value.is_empty()) {
        panic!(
            "{} is not built, and CI is set, so the approval client tests cannot be skipped; run \
             them with `cargo test --workspace`, which builds noetaxisd",
            path.display()
        );
    }
    // Written to the stderr handle rather than with eprintln!, which the test
    // harness captures, so the notice shows in a normal `cargo test` run.
    static NOTICE: Once = Once::new();
    NOTICE.call_once(|| {
        let notice = format!(
            "notice: {} is not built, so the approval client tests are skipped; run them with \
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
    let dir = scratch_support::scratch("noetaxis-cli-daemon-approval", test);
    fs::create_dir(&dir).unwrap();
    dir
}

/// The core's SQLite sample database.
fn sample_db() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../noetaxis-core/tests/fixtures/sample.db")
        .canonicalize()
        .unwrap()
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
    /// The local listener's address.
    address: String,
}

impl Daemon {
    /// Starts `noetaxisd run` on `state_dir` with an ephemeral loopback port
    /// and the extra `run` arguments `args`, and waits for its readiness
    /// line; with `--remote-listen`, the remote line before it is skipped.
    fn start(binary: &Path, state_dir: &Path, args: &[&str]) -> Self {
        let mut child = Command::new(binary)
            .arg("--state-dir")
            .arg(state_dir)
            .args(["run", "--listen", "127.0.0.1:0"])
            .args(args)
            .env_remove("NOETAXIS_STATE_DIR")
            .env_remove("NOETAXIS_EVENT_RETENTION")
            .env_remove("NOETAXIS_EVENT_BUFFER")
            .env("NOETAXIS_SECRET_BACKEND", "file")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let lines = lines_of(&mut child);
        let mut readiness = next_line(&lines, "readiness");
        if readiness.starts_with("noetaxisd remote listen=") {
            readiness = next_line(&lines, "readiness");
        }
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

    /// The local token the daemon minted, which no output may show.
    fn token(&self) -> String {
        fs::read_to_string(self.state_dir.join("local-token"))
            .unwrap()
            .trim_end()
            .to_owned()
    }

    /// Sends `POST path` with the idempotency key `key` and the JSON body
    /// `body` to the local listener with the local token, as one HTTP/1.1
    /// request on its own connection, and returns the status and the JSON
    /// body of the answer.
    fn post(&self, path: &str, key: &str, body: &Value) -> (u16, Value) {
        let body = body.to_string();
        let mut stream = TcpStream::connect(&self.address).unwrap();
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        write!(
            stream,
            "POST {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n\
             Idempotency-Key: {key}\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.address,
            self.token(),
            body.len()
        )
        .unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        let (head, body) = answer
            .split_once("\r\n\r\n")
            .unwrap_or_else(|| panic!("not an HTTP answer: {answer}"));
        assert!(
            !head.to_ascii_lowercase().contains("transfer-encoding"),
            "{head}"
        );
        let status = head
            .split(' ')
            .nth(1)
            .and_then(|status| status.parse().ok())
            .unwrap_or_else(|| panic!("no status in {head}"));
        (status, serde_json::from_str(body).unwrap())
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `noetaxis daemon <target> <args>`, with neither `NOETAXIS_STATE_DIR` nor
/// `NOETAXIS_DEVICE` set, run to its end; `target` is `--state-dir` or
/// `--device` and its value.
fn noetaxis(target: &[&str], args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .arg("daemon")
        .args(target)
        .args(args)
        .env_remove("NOETAXIS_STATE_DIR")
        .env_remove("NOETAXIS_DEVICE")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// The target arguments of the local daemon on `state_dir`.
fn local(state_dir: &Path) -> [&str; 2] {
    ["--state-dir", state_dir.to_str().unwrap()]
}

/// The target arguments of the device of the credential file `device`.
fn device(device: &Path) -> [&str; 2] {
    ["--device", device.to_str().unwrap()]
}

/// The stdout lines of a client command that must succeed without writing
/// to stderr.
fn success(target: &[&str], args: &[&str]) -> Vec<String> {
    let output = noetaxis(target, args);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{args:?}: {stderr}");
    assert!(stderr.is_empty(), "{args:?}: {stderr}");
    lines(&output.stdout)
}

/// The one stderr line of a client command that must fail with status 1 and
/// print nothing on stdout.
fn failure(target: &[&str], args: &[&str]) -> String {
    let output = noetaxis(target, args);
    assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
    assert_eq!(text(&output.stdout), "", "{args:?}");
    let stderr = lines(&output.stderr);
    assert_eq!(stderr.len(), 1, "{args:?}: {stderr:?}");
    stderr.into_iter().next().unwrap()
}

/// The ID of the `ok <ID> ...` line among `printed`.
fn ok_id(printed: &[String]) -> String {
    printed
        .iter()
        .find_map(|line| line.strip_prefix("ok "))
        .and_then(|rest| rest.split(' ').next())
        .unwrap_or_else(|| panic!("no ok line in {printed:?}"))
        .to_owned()
}

/// The value of the field `name=<VALUE>` of `line`.
fn field<'a>(line: &'a str, name: &str) -> &'a str {
    let prefix = format!("{name}=");
    line.split(' ')
        .find_map(|part| part.strip_prefix(prefix.as_str()))
        .unwrap_or_else(|| panic!("no {name} in {line}"))
}

/// A workspace with an open session and a discovered source of the sample
/// database, made with the client on `state_dir`.
struct Desk {
    workspace_id: String,
    session_id: String,
    source_id: String,
}

impl Desk {
    fn open(state_dir: &Path) -> Self {
        let target = local(state_dir);
        let workspace_id = ok_id(&success(&target, &["workspace", "create", "approvals"]));
        let session_id = ok_id(&success(&target, &["session", "create", &workspace_id]));
        let database = sample_db();
        let source_id = ok_id(&success(
            &target,
            &[
                "source",
                "register",
                &workspace_id,
                "sample",
                database.to_str().unwrap(),
                "--kind",
                "sqlite",
            ],
        ));
        success(&target, &["source", "discover", &source_id]);
        Self {
            workspace_id,
            session_id,
            source_id,
        }
    }

    /// Proposes the verdict `verdict` on the relationship `key` of the
    /// desk's source over the protocol, as an agent of the local owner
    /// would, and returns the ID of its pending approval.
    fn propose(&self, daemon: &Daemon, key: &str, verdict: &str, reason: Option<&str>) -> String {
        let mut body = json!({
            "source_id": self.source_id,
            "relationship_key": key,
            "verdict": verdict,
        });
        if let Some(reason) = reason {
            body["reason"] = json!(reason);
        }
        let (status, answer) = daemon.post(
            &format!("/v1/sessions/{}/correction-proposals", self.session_id),
            &format!("propose-{key}-{verdict}"),
            &body,
        );
        assert_eq!(status, 200, "{answer}");
        assert_eq!(answer["approval"]["state"], "pending", "{answer}");
        let id = answer["approval"]["id"].as_str().unwrap().to_owned();
        assert!(id.starts_with("apr_"), "{id}");
        id
    }

    /// The `relationship <KEY> ...` line of `source show` for `key`.
    fn relationship(&self, target: &[&str], key: &str) -> String {
        success(target, &["source", "show", &self.source_id])
            .into_iter()
            .find(|line| line.starts_with(&format!("relationship {key} ")))
            .unwrap_or_else(|| panic!("no relationship {key}"))
    }
}

/// Checks that `line` is the approval line of the correction `approval_id`
/// of `desk` on `key` with `verdict`, in `state`, requested by the local
/// owner and decided by `decided_by`, `-` while it is pending.
fn assert_approval(
    line: &str,
    approval_id: &str,
    desk: &Desk,
    key: &str,
    verdict: &str,
    state: &str,
    decided_by: &str,
) {
    let head = format!(
        "approval {approval_id} state={state} action=semantic_correction source={} key={key} \
         verdict={verdict} requester=local_owner requested=",
        desk.source_id
    );
    assert!(line.starts_with(&head), "{line}\nexpected {head}...");
    let requested: i64 = field(line, "requested").parse().unwrap();
    let expires: i64 = field(line, "expires").parse().unwrap();
    assert!(requested > 0 && expires > requested, "{line}");
    assert_eq!(field(line, "decided_by"), decided_by, "{line}");
    let decided = field(line, "decided");
    if state == "pending" {
        assert_eq!(decided, "-", "{line}");
    } else {
        let decided: i64 = decided.parse().unwrap();
        assert!(decided >= requested, "{line}");
    }
}

/// A running `noetaxis daemon approval watch`, killed and waited for when
/// dropped.
struct Watcher {
    child: Child,
    lines: Receiver<String>,
}

impl Watcher {
    /// Watches the approvals of `workspace_id` after `after` with the target
    /// arguments `target`.
    fn start(target: &[&str], workspace_id: &str, after: u64) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_noetaxis"))
            .arg("daemon")
            .args(target)
            .args(["approval", "watch", workspace_id, "--after"])
            .arg(after.to_string())
            .env_remove("NOETAXIS_STATE_DIR")
            .env_remove("NOETAXIS_DEVICE")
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

    /// Kills the watcher and returns every line it printed after those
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
                    panic!("the watcher's stdout did not end within {DEADLINE:?}")
                }
            }
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The sequence number and the subject of an `event <SEQ> <TYPE>
/// <SUBJECT_ID>` line of the type `event_type`.
fn event(line: &str, event_type: &str) -> (u64, String) {
    let parts: Vec<&str> = line.split(' ').collect();
    match parts.as_slice() {
        ["event", seq, kind, subject] if *kind == event_type => {
            (seq.parse().unwrap(), (*subject).to_owned())
        }
        _ => panic!("not an {event_type} event line: {line}"),
    }
}

#[test]
fn the_help_lists_the_approval_commands_and_their_line() {
    let help = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_noetaxis"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        text(&output.stdout)
    };
    let group = help(&["daemon", "--help"]);
    assert!(group.contains("approval"), "{group}");
    assert!(group.contains("approve and deny approvals"), "{group}");

    let approval = help(&["daemon", "approval", "--help"]);
    for command in ["list", "show", "approve", "deny", "watch"] {
        assert!(approval.contains(command), "{command}: {approval}");
    }
    for part in [
        "approval <ID> state=<pending|approved|denied> action=semantic_correction",
        "source=<SOURCE_ID> key=<RELATIONSHIP_KEY> verdict=<accepted|rejected>",
        "requester=<local_owner|device:DEVICE_ID>",
        "decided_by=<local_owner|device:DEVICE_ID|timeout|->",
    ] {
        assert!(approval.contains(part), "{part}: {approval}");
    }
    assert!(help(&["daemon", "approval", "list", "--help"]).contains("--pending"));
    assert!(help(&["daemon", "approval", "watch", "--help"]).contains("--after"));
    for decision in ["approve", "deny"] {
        let text = help(&["daemon", "approval", decision, "--help"]);
        assert!(text.contains("approval_settled"), "{decision}: {text}");
        assert!(text.contains("unchanged"), "{decision}: {text}");
        assert!(!text.contains("--idempotency-key"), "{decision}: {text}");
    }
}

#[test]
fn the_approval_commands_list_show_and_answer_a_pending_approval() {
    let Some(binary) = noetaxisd() else { return };
    let dir = scratch("answer");
    let state = dir.join("state");
    let daemon = Daemon::start(&binary, &state, &[]);
    let target = local(&state);
    let desk = Desk::open(&state);
    let before = desk.relationship(&target, INFERRED);
    assert!(!before.contains(" approved"), "{before}");

    let approval_id = desk.propose(
        &daemon,
        INFERRED,
        "accepted",
        Some("every shipment's order_id matches an order"),
    );
    let mut printed = Vec::new();

    // Pending: listed, listed as pending, shown, and the graph unchanged.
    let listed = success(&target, &["approval", "list", &desk.workspace_id]);
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_approval(
        &listed[0],
        &approval_id,
        &desk,
        INFERRED,
        "accepted",
        "pending",
        "-",
    );
    assert!(
        listed[0].ends_with(" reason=every shipment's order_id matches an order"),
        "{}",
        listed[0]
    );
    let pending = success(
        &target,
        &["approval", "list", &desk.workspace_id, "--pending"],
    );
    assert_eq!(pending, listed);
    let shown = success(&target, &["approval", "show", &approval_id]);
    assert_eq!(shown, listed);
    assert_eq!(desk.relationship(&target, INFERRED), before);
    printed.extend(listed.iter().cloned());

    // Approved by the local owner: one new event, the settled state, and the
    // relationship approved in the graph.
    let approved = success(&target, &["approval", "approve", &approval_id]);
    assert_eq!(approved.len(), 2, "{approved:?}");
    assert!(
        approved[0].starts_with(&format!("ok {approval_id} seq=")),
        "{}",
        approved[0]
    );
    assert_approval(
        &approved[1],
        &approval_id,
        &desk,
        INFERRED,
        "accepted",
        "approved",
        "local_owner",
    );
    let after = desk.relationship(&target, INFERRED);
    assert!(after.contains(" approved"), "{after}");
    let listed = success(&target, &["approval", "list", &desk.workspace_id]);
    assert_eq!(listed, [approved[1].clone()]);
    assert!(
        success(
            &target,
            &["approval", "list", &desk.workspace_id, "--pending"]
        )
        .is_empty()
    );
    assert_eq!(
        success(&target, &["approval", "show", &approval_id]),
        [approved[1].clone()]
    );
    printed.extend(approved.iter().cloned());

    // The same decision again changes nothing and says so quietly.
    let again = success(&target, &["approval", "approve", &approval_id]);
    assert_eq!(
        again,
        [format!("ok {approval_id} unchanged"), approved[1].clone()]
    );
    printed.extend(again);

    // Another decision is refused with its code, and changes nothing.
    let refused = failure(&target, &["approval", "deny", &approval_id]);
    assert!(
        refused.starts_with("error: approval_settled: "),
        "{refused}"
    );
    assert_eq!(
        success(&target, &["approval", "show", &approval_id]),
        [approved[1].clone()]
    );
    assert_eq!(desk.relationship(&target, INFERRED), after);
    printed.push(refused);

    // A second proposal, denied: the graph keeps what it had.
    let declared = desk.relationship(&target, DECLARED);
    let denied_id = desk.propose(&daemon, DECLARED, "rejected", None);
    let denied = success(&target, &["approval", "deny", &denied_id]);
    assert!(
        denied[0].starts_with(&format!("ok {denied_id} seq=")),
        "{denied:?}"
    );
    assert_approval(
        &denied[1],
        &denied_id,
        &desk,
        DECLARED,
        "rejected",
        "denied",
        "local_owner",
    );
    assert!(!denied[1].contains(" reason="), "{}", denied[1]);
    assert_eq!(desk.relationship(&target, DECLARED), declared);
    let listed = success(&target, &["approval", "list", &desk.workspace_id]);
    assert_eq!(listed, [approved[1].clone(), denied[1].clone()]);
    printed.extend(denied);

    // Unknown IDs are refused with their codes.
    let unknown = failure(&target, &["approval", "show", "apr_missing"]);
    assert!(
        unknown.starts_with("error: unknown_approval: "),
        "{unknown}"
    );
    let unknown = failure(&target, &["approval", "approve", "apr_missing"]);
    assert!(
        unknown.starts_with("error: unknown_approval: "),
        "{unknown}"
    );
    let unknown = failure(&target, &["approval", "list", "ws_missing"]);
    assert!(
        unknown.starts_with("error: unknown_workspace: "),
        "{unknown}"
    );

    let token = daemon.token();
    for line in &printed {
        assert!(!line.contains(&token), "{line}");
    }
}

#[test]
fn a_device_lists_and_answers_an_approval_with_its_credential_file() {
    let Some(binary) = noetaxisd() else { return };
    let dir = scratch("device");
    let state = dir.join("state");
    let daemon = Daemon::start(&binary, &state, &["--remote-listen", "127.0.0.1:0"]);
    let target = local(&state);
    let desk = Desk::open(&state);

    let payload = daemon.admin(&["device", "token", "--ttl", "10m"]);
    let file = dir.join("phone.json");
    let phone = device(&file);
    let enrolled = success(&phone, &["enroll", &payload[0], "--name", "phone"]);
    let device_id = enrolled[0].strip_prefix("ok ").unwrap().to_owned();
    assert!(device_id.starts_with("dev_"), "{enrolled:?}");
    let credential: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    let secret = credential["secret"].as_str().unwrap().to_owned();
    let decider = format!("device:{device_id}");

    let approve_id = desk.propose(&daemon, INFERRED, "accepted", None);
    let deny_id = desk.propose(&daemon, DECLARED, "rejected", None);
    let mut printed = Vec::new();

    // The device sees what the local owner sees.
    let on_phone = success(
        &phone,
        &["approval", "list", &desk.workspace_id, "--pending"],
    );
    assert_eq!(on_phone.len(), 2, "{on_phone:?}");
    assert_eq!(
        on_phone,
        success(
            &target,
            &["approval", "list", &desk.workspace_id, "--pending"]
        )
    );
    assert_approval(
        &on_phone[0],
        &approve_id,
        &desk,
        INFERRED,
        "accepted",
        "pending",
        "-",
    );
    assert_approval(
        &on_phone[1],
        &deny_id,
        &desk,
        DECLARED,
        "rejected",
        "pending",
        "-",
    );
    printed.extend(on_phone);

    // The device answers both, and is recorded as their decider.
    let approved = success(&phone, &["approval", "approve", &approve_id]);
    assert!(
        approved[0].starts_with(&format!("ok {approve_id} seq=")),
        "{approved:?}"
    );
    assert_approval(
        &approved[1],
        &approve_id,
        &desk,
        INFERRED,
        "accepted",
        "approved",
        &decider,
    );
    let denied = success(&phone, &["approval", "deny", &deny_id]);
    assert!(
        denied[0].starts_with(&format!("ok {deny_id} seq=")),
        "{denied:?}"
    );
    assert_approval(
        &denied[1], &deny_id, &desk, DECLARED, "rejected", "denied", &decider,
    );
    assert!(desk.relationship(&target, INFERRED).contains(" approved"));

    // The local owner sees the settled approvals as the device left them,
    // and the device's repeat and its other decision behave as locally.
    let listed = success(&target, &["approval", "list", &desk.workspace_id]);
    assert_eq!(listed, [approved[1].clone(), denied[1].clone()]);
    assert_eq!(
        success(&phone, &["approval", "show", &deny_id]),
        [denied[1].clone()]
    );
    assert_eq!(
        success(&phone, &["approval", "deny", &deny_id]),
        [format!("ok {deny_id} unchanged"), denied[1].clone()]
    );
    let refused = failure(&phone, &["approval", "approve", &deny_id]);
    assert!(
        refused.starts_with("error: approval_settled: "),
        "{refused}"
    );
    printed.extend(approved);
    printed.extend(denied);
    printed.push(refused);

    // A revoked device is refused before it answers anything.
    let pending_id = desk.propose(&daemon, INFERRED, "rejected", None);
    daemon.admin(&["device", "revoke", &device_id]);
    let revoked = failure(&phone, &["approval", "deny", &pending_id]);
    assert!(revoked.starts_with("error: device_revoked: "), "{revoked}");
    let shown = success(&target, &["approval", "show", &pending_id]);
    assert_eq!(field(&shown[0], "state"), "pending", "{shown:?}");
    printed.push(revoked);

    for line in &printed {
        assert!(!line.contains(&secret), "{line}");
    }
}

#[test]
fn watch_prints_approval_events_as_they_happen() {
    let Some(binary) = noetaxisd() else { return };
    let dir = scratch("watch");
    let state = dir.join("state");
    let daemon = Daemon::start(&binary, &state, &[]);
    let target = local(&state);
    let desk = Desk::open(&state);

    // Every event so far is replayed and skipped: none is an approval event.
    let watcher = Watcher::start(&target, &desk.workspace_id, 0);
    let following = watcher.next("following");
    assert!(
        following.starts_with(&format!(
            "following {} after=0 latest_seq=",
            desk.workspace_id
        )),
        "{following}"
    );
    let latest: u64 = field(&following, "latest_seq").parse().unwrap();
    assert!(latest > 0, "{following}");

    // A proposal prints its requested event and its pending approval.
    let approval_id = desk.propose(&daemon, INFERRED, "accepted", None);
    let (requested_seq, subject) = event(&watcher.next("requested"), "approval.requested");
    assert_eq!(subject, approval_id);
    assert!(requested_seq > latest);
    assert_approval(
        &watcher.next("pending approval"),
        &approval_id,
        &desk,
        INFERRED,
        "accepted",
        "pending",
        "-",
    );

    // The decision prints its event and the settled approval.
    let denied = success(&target, &["approval", "deny", &approval_id]);
    let (denied_seq, subject) = event(&watcher.next("denied"), "approval.denied");
    assert_eq!(subject, approval_id);
    assert_eq!(
        denied[0],
        format!("ok {approval_id} seq={denied_seq}"),
        "{denied:?}"
    );
    let line = watcher.next("denied approval");
    assert_eq!(line, denied[1]);
    assert_approval(
        &line,
        &approval_id,
        &desk,
        INFERRED,
        "accepted",
        "denied",
        "local_owner",
    );

    // A timeout denies an unanswered approval, which the watcher shows with
    // the timeout as its decider.
    daemon.admin(&[
        "workspace",
        "approvals",
        "set",
        &desk.workspace_id,
        "--timeout-ms",
        "100",
    ]);
    let expiring = desk.propose(&daemon, DECLARED, "rejected", None);
    let (_, subject) = event(&watcher.next("requested"), "approval.requested");
    assert_eq!(subject, expiring);
    watcher.next("pending approval");
    let (_, subject) = event(&watcher.next("timeout"), "approval.denied");
    assert_eq!(subject, expiring);
    assert_approval(
        &watcher.next("timed out approval"),
        &expiring,
        &desk,
        DECLARED,
        "rejected",
        "denied",
        "timeout",
    );

    // Nothing but approval events was printed, and a new watcher from the
    // requested event's predecessor replays the same lines.
    assert!(watcher.stop().is_empty());
    let replay = Watcher::start(&target, &desk.workspace_id, requested_seq - 1);
    replay.next("following");
    assert!(
        replay
            .next("requested")
            .starts_with(&format!("event {requested_seq} approval.requested ")),
    );
}
