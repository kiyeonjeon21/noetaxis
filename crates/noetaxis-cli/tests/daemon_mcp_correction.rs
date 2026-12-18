//! The correction proposal of `noetaxis mcp`, `propose_semantic_correction`,
//! end to end: the built `noetaxis` binary as a stdio MCP server, driven by a
//! scripted rmcp client, against a real `noetaxisd run`, while a person
//! answers the approval with `noetaxis daemon approval` as a second client,
//! locally or as an enrolled device over the TLS remote listener.
//!
//! The proposing call runs on its own thread, as an agent's call waits for
//! the decision, while the test finds the pending approval with `noetaxis
//! daemon approval list --pending`, reads the graph through a second server
//! and answers.
//! The tests check that the graph holds no decision for the key while the
//! approval is pending and after a denial or a timeout, and the verdict with
//! its decider after an approval; that a device's decision unblocks the call
//! at once under a long timeout; that no tool answers an approval; that a
//! refused proposal and a lost daemon are tool errors; and that a call with
//! the same idempotency key reaches the same approval.
//!
//! The source is the core's SQLite fixture `shop`, read in place: the daemon
//! opens it read-only, and a decision is written only to the graph file the
//! daemon keeps in its state directory.
//! The relationship keys come from `list_relationships`, as an agent's would.
//! The support module (tests/mcp_support/mod.rs) starts the daemon and runs
//! the client; see it for the skip rule without the sibling `noetaxisd` and
//! the deadlines.
//! No fixed sleep gates an assertion: every wait is for an answer, an output
//! line or a listed approval, with the deadline [`DEADLINE`]; the only sleep
//! is the pause of the poll loop of [`Fixture::pending`].

mod mcp_support;

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use mcp_support::{
    DEADLINE, Daemon, Mcp, Scratch, csv_dir, failure, mcp_output, noetaxis, noetaxisd, scratch,
    sqlite_file, success,
};
use noetaxis_protocol::remote::REMOTE_ADDRESS_FILE;
use rmcp::model::CallToolResult;
use rmcp::service::ServiceError;
use serde_json::{Value, json};

/// The tests' name in a skip notice.
const SUITE: &str = "daemon MCP correction";

/// The tool under test.
const PROPOSE: &str = "propose_semantic_correction";

/// A source ID no daemon knows.
const UNKNOWN_SOURCE: &str = "src_01jfz8m7r1n5c2h3k4p5q6r7sb";

/// One running daemon with the workspace `sales`, its open session and the
/// discovered SQLite source `shop`.
struct Fixture {
    daemon: Daemon,
    workspace_id: String,
    session_id: String,
    shop_id: String,
    // Dropped last, so the daemon stops before its directory goes.
    dir: Scratch,
}

impl Fixture {
    /// The fixture of `test` with the extra `run` arguments `extra`, or
    /// `None` when the tests skip.
    fn start(test: &str, extra: &[&str]) -> Option<Self> {
        let binary = noetaxisd(SUITE)?;
        let dir = scratch("noetaxis-cli-daemon-mcp-correction", test);
        let daemon = Daemon::start(&binary, &dir.join("state"), extra);
        assert!(
            daemon.readiness.contains(" listen=127.0.0.1:"),
            "{}",
            daemon.readiness
        );
        let (workspace_id, session_id) = daemon.workspace("sales");
        let shop_id = daemon.register(&workspace_id, "shop", "sqlite", &sqlite_file());
        daemon.discover(&shop_id);
        // The graph file a decision is written to, in the state directory.
        assert!(daemon.graph(&shop_id).is_file());
        Some(Self {
            daemon,
            workspace_id,
            session_id,
            shop_id,
            dir,
        })
    }

    /// A server bound to `sales`, as the local owner.
    fn mcp(&self) -> Mcp {
        Mcp::start(&self.daemon.mcp_args(&self.workspace_id, &self.session_id))
    }

    /// The stdout lines of `noetaxis daemon <args>` as the local owner,
    /// which must succeed without writing to stderr.
    fn lines(&self, args: &[&str]) -> Vec<String> {
        lines_of(self.daemon.client(args), args)
    }

    /// The stdout lines of the administrative command `noetaxisd <args>`,
    /// which must succeed.
    fn admin(&self, args: &[&str]) -> Vec<String> {
        lines_of(self.daemon.admin(args), args)
    }

    /// Sets the workspace's approval timeout to `timeout_ms` with `noetaxisd
    /// workspace approvals set`.
    fn approval_timeout(&self, timeout_ms: u64) {
        let timeout = timeout_ms.to_string();
        let printed = self.admin(&[
            "workspace",
            "approvals",
            "set",
            &self.workspace_id,
            "--timeout-ms",
            &timeout,
        ]);
        assert!(
            printed
                .iter()
                .any(|line| line.contains(&format!(" timeout_ms={timeout} "))),
            "{printed:?}"
        );
    }

    /// The approval lines of `noetaxis daemon approval list`, all of them or
    /// the pending ones.
    fn approvals(&self, pending: bool) -> Vec<String> {
        let mut args = vec!["approval", "list", self.workspace_id.as_str()];
        if pending {
            args.push("--pending");
        }
        self.lines(&args)
    }

    /// The ID and the line of the one pending approval of the workspace,
    /// waiting for it to be listed.
    fn pending(&self) -> (String, String) {
        let start = Instant::now();
        loop {
            let listed = self.approvals(true);
            match listed.as_slice() {
                [] => {}
                [line] => return (field(line, "approval").to_owned(), line.clone()),
                several => panic!("expected one pending approval: {several:?}"),
            }
            assert!(
                start.elapsed() < DEADLINE,
                "no pending approval within {DEADLINE:?}"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// The arguments of a proposal of `verdict` on `key` of `shop` with the
    /// idempotency key `idempotency_key`.
    fn proposal(&self, key: &str, verdict: &str, idempotency_key: &str) -> Value {
        json!({
            "source_id": self.shop_id,
            "relationship_key": key,
            "verdict": verdict,
            "reason": "every value of the column matches a row of the table it names",
            "idempotency_key": idempotency_key,
        })
    }
}

/// The stdout lines of `output`, which must have succeeded without writing
/// to stderr.
fn lines_of(output: Output, args: &[&str]) -> Vec<String> {
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(0), "{args:?}: {stderr}");
    assert!(stderr.is_empty(), "{args:?}: {stderr}");
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// The value of the field `name=<VALUE>` of `line`, or the word after `name`
/// for its first word.
fn field<'a>(line: &'a str, name: &str) -> &'a str {
    let prefix = format!("{name}=");
    let mut words = line.split(' ');
    if line.starts_with(&format!("{name} ")) {
        return words.nth(1).unwrap();
    }
    words
        .find_map(|word| word.strip_prefix(prefix.as_str()))
        .unwrap_or_else(|| panic!("no {name} in {line}"))
}

/// A `propose_semantic_correction` call running on its own thread, as an
/// agent's call waits for the decision.
struct Proposal(JoinHandle<(Mcp, CallToolResult, Instant)>);

impl Proposal {
    /// Calls the tool with `arguments` on `mcp` on a new thread.
    fn start(mcp: Mcp, arguments: Value) -> Self {
        Self(thread::spawn(move || {
            let result = mcp.call(PROPOSE, arguments);
            (mcp, result, Instant::now())
        }))
    }

    /// Whether the call has answered.
    fn answered(&self) -> bool {
        self.0.is_finished()
    }

    /// The server, the call's result and when it answered, waiting for it;
    /// the call itself is bounded by [`DEADLINE`].
    fn finish(self) -> (Mcp, CallToolResult, Instant) {
        self.0.join().unwrap()
    }
}

/// The relationships of `source_id` as `list_relationships` answers them.
fn relationships(mcp: &Mcp, source_id: &str) -> Value {
    success(&mcp.call("list_relationships", json!({"source_id": source_id})))
}

/// The verified knowledge of `source_id` as `get_verified_knowledge`
/// answers it.
fn knowledge(mcp: &Mcp, source_id: &str) -> Value {
    success(&mcp.call("get_verified_knowledge", json!({"source_id": source_id})))
}

/// The key of the first relationship of `relationships` of the kind `kind`
/// whose key has no space, so it is one word of an approval line.
fn key_of(relationships: &Value, kind: &str) -> String {
    relationships["relationships"]
        .as_array()
        .unwrap()
        .iter()
        .find(|relationship| {
            relationship["kind"] == kind && !relationship["key"].as_str().unwrap().contains(' ')
        })
        .unwrap_or_else(|| panic!("no {kind} relationship: {relationships}"))["key"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// The relationship `key` of `relationships`.
fn relationship<'a>(relationships: &'a Value, key: &str) -> &'a Value {
    relationships["relationships"]
        .as_array()
        .unwrap()
        .iter()
        .find(|relationship| relationship["key"] == key)
        .unwrap_or_else(|| panic!("no relationship {key}: {relationships}"))
}

/// The item of the verified knowledge `knowledge` labeled `key`, if any.
fn item<'a>(knowledge: &'a Value, key: &str) -> Option<&'a Value> {
    knowledge["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["label"] == key)
}

/// Checks that the successful result of a proposal answers the approval
/// `approval_id` of `verdict` on `key` of `source_id`, settled with
/// `outcome` by `decided_by`, and nothing else.
fn assert_outcome(
    result: &CallToolResult,
    approval_id: &str,
    (source_id, key, verdict): (&str, &str, &str),
    outcome: &str,
    decided_by: Value,
) {
    let answer = success(result);
    assert_eq!(
        answer,
        json!({
            "approval_id": approval_id,
            "outcome": outcome,
            "decided_by": decided_by,
            "source_id": source_id,
            "relationship_key": key,
            "verdict": verdict,
            "truncated": false,
        })
    );
}

#[test]
fn an_approved_correction_is_written_only_after_the_approval() {
    let Some(fixture) = Fixture::start("approved", &[]) else {
        return;
    };
    let shop = fixture.shop_id.as_str();
    let reader = fixture.mcp();
    let before = relationships(&reader, shop);
    let key = key_of(&before, "inferred");
    assert_eq!(relationship(&before, &key)["status"], "inferred");
    assert_eq!(item(&knowledge(&reader, shop), &key), None);

    // The agent proposes; its call waits while the approval is pending, and
    // the graph holds no decision for the key meanwhile.
    let proposal = Proposal::start(
        fixture.mcp(),
        fixture.proposal(&key, "accepted", "approve-inferred"),
    );
    let (approval_id, line) = fixture.pending();
    assert!(approval_id.starts_with("apr_"), "{line}");
    for (name, value) in [
        ("state", "pending"),
        ("action", "semantic_correction"),
        ("source", shop),
        ("key", key.as_str()),
        ("verdict", "accepted"),
        ("requester", "local_owner"),
        ("decided_by", "-"),
    ] {
        assert_eq!(field(&line, name), value, "{line}");
    }
    assert_eq!(relationships(&reader, shop), before);
    assert_eq!(item(&knowledge(&reader, shop), &key), None);
    assert!(!proposal.answered());

    // A second client, the person, approves it; the call then answers
    // approved, and the graph holds the verdict decided by the person
    // through the approval.
    let approved = fixture.lines(&["approval", "approve", &approval_id]);
    assert!(
        approved[0].starts_with(&format!("ok {approval_id} seq=")),
        "{approved:?}"
    );
    let (proposer, result, _) = proposal.finish();
    assert_outcome(
        &result,
        &approval_id,
        (shop, &key, "accepted"),
        "approved",
        json!({"kind": "local_owner"}),
    );
    assert_eq!(
        relationship(&relationships(&reader, shop), &key)["status"],
        "approved"
    );
    let known = knowledge(&reader, shop);
    let decided = item(&known, &key).unwrap_or_else(|| panic!("{key} is not known: {known}"));
    assert_eq!(decided["status"], "approved", "{decided}");
    assert_eq!(decided["decision"], "accepted", "{decided}");
    assert_eq!(
        decided["decided_by"],
        format!("local-owner via {approval_id}"),
        "{decided}"
    );
    assert!(decided["decided_at"].is_i64(), "{decided}");
    let shown = fixture.lines(&["approval", "show", &approval_id]);
    assert_eq!(field(&shown[0], "state"), "approved", "{shown:?}");
    assert_eq!(field(&shown[0], "decided_by"), "local_owner", "{shown:?}");
    assert_eq!(fixture.approvals(true), Vec::<String>::new());
    assert_eq!(proposer.stderr(), "");
    assert_eq!(proposer.close().code(), Some(0));
    assert_eq!(reader.close().code(), Some(0));
}

#[test]
fn a_denied_correction_returns_denied_and_leaves_the_graph_unchanged() {
    let Some(fixture) = Fixture::start("denied", &[]) else {
        return;
    };
    let shop = fixture.shop_id.as_str();
    let reader = fixture.mcp();
    let relationships_before = relationships(&reader, shop);
    let knowledge_before = knowledge(&reader, shop);
    let key = key_of(&relationships_before, "declared");
    assert_eq!(item(&knowledge_before, &key).unwrap()["status"], "declared");

    let proposal = Proposal::start(
        fixture.mcp(),
        fixture.proposal(&key, "rejected", "reject-declared"),
    );
    let (approval_id, _) = fixture.pending();
    let denied = fixture.lines(&["approval", "deny", &approval_id]);
    assert!(
        denied[0].starts_with(&format!("ok {approval_id} seq=")),
        "{denied:?}"
    );
    // A denial is a readable answer, not a protocol failure.
    let (proposer, result, _) = proposal.finish();
    assert_outcome(
        &result,
        &approval_id,
        (shop, &key, "rejected"),
        "denied",
        json!({"kind": "local_owner"}),
    );
    // The graph's relationships and verified knowledge are what they were.
    assert_eq!(relationships(&reader, shop), relationships_before);
    assert_eq!(knowledge(&reader, shop), knowledge_before);
    let shown = fixture.lines(&["approval", "show", &approval_id]);
    assert_eq!(field(&shown[0], "state"), "denied", "{shown:?}");
    assert_eq!(proposer.close().code(), Some(0));
    assert_eq!(reader.close().code(), Some(0));
}

#[test]
fn an_unanswered_correction_is_denied_by_timeout() {
    let Some(fixture) = Fixture::start("timeout", &[]) else {
        return;
    };
    fixture.approval_timeout(500);
    let shop = fixture.shop_id.as_str();
    let mcp = fixture.mcp();
    let relationships_before = relationships(&mcp, shop);
    let knowledge_before = knowledge(&mcp, shop);
    let key = key_of(&relationships_before, "inferred");

    // No one answers: the call waits for the timeout, which denies.
    let start = Instant::now();
    let result = mcp.call(PROPOSE, fixture.proposal(&key, "accepted", "unanswered"));
    let waited = start.elapsed();
    let listed = fixture.approvals(false);
    let [line] = listed.as_slice() else {
        panic!("expected one approval: {listed:?}");
    };
    let approval_id = field(line, "approval");
    assert_outcome(
        &result,
        approval_id,
        (shop, &key, "accepted"),
        "timed_out",
        json!({"kind": "timeout"}),
    );
    assert!(waited >= Duration::from_millis(500), "{waited:?}");
    assert_eq!(field(line, "state"), "denied", "{line}");
    assert_eq!(field(line, "decided_by"), "timeout", "{line}");
    let requested: i64 = field(line, "requested").parse().unwrap();
    let expires: i64 = field(line, "expires").parse().unwrap();
    let decided: i64 = field(line, "decided").parse().unwrap();
    assert_eq!(expires - requested, 500, "{line}");
    assert!(decided >= expires, "{line}");
    // Nothing changed in the graph.
    assert_eq!(relationships(&mcp, shop), relationships_before);
    assert_eq!(knowledge(&mcp, shop), knowledge_before);
    assert_eq!(mcp.close().code(), Some(0));
}

#[test]
fn a_remote_device_approval_unblocks_the_waiting_call_at_once() {
    let Some(fixture) = Fixture::start("device", &["--remote-listen", "127.0.0.1:0"]) else {
        return;
    };
    // Ten minutes, far longer than the bound the call must answer within
    // once the device decided.
    const TIMEOUT_MS: u64 = 600_000;
    const PROMPTLY: Duration = Duration::from_secs(20);
    fixture.approval_timeout(TIMEOUT_MS);
    let remote_address = fs::read_to_string(fixture.daemon.state_dir.join(REMOTE_ADDRESS_FILE))
        .unwrap()
        .trim_end()
        .to_owned();
    assert!(remote_address.starts_with("127.0.0.1:"), "{remote_address}");

    // A phone enrolls as a device, with its own credential file.
    let printed = fixture.admin(&["device", "token", "--ttl", "10m"]);
    let [payload] = printed.as_slice() else {
        panic!("expected one payload line: {printed:?}");
    };
    let phone: PathBuf = fixture.dir.join("phone.json");
    let device = |args: &[&str]| {
        let output = Command::new(noetaxis())
            .arg("daemon")
            .arg("--device")
            .arg(&phone)
            .args(args)
            .env_remove("NOETAXIS_STATE_DIR")
            .env_remove("NOETAXIS_DEVICE")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        lines_of(output, args)
    };
    let enrolled = device(&["enroll", payload, "--name", "phone"]);
    let device_id = enrolled[0].strip_prefix("ok ").unwrap().to_owned();
    assert!(device_id.starts_with("dev_"), "{enrolled:?}");

    let shop = fixture.shop_id.as_str();
    let reader = fixture.mcp();
    let key = key_of(&relationships(&reader, shop), "inferred");
    let proposed_at = Instant::now();
    let proposal = Proposal::start(
        fixture.mcp(),
        fixture.proposal(&key, "accepted", "device-approves"),
    );
    // The device sees the pending approval over the remote listener and
    // approves it.
    let (approval_id, _) = fixture.pending();
    let on_phone = device(&["approval", "list", &fixture.workspace_id, "--pending"]);
    assert_eq!(on_phone.len(), 1, "{on_phone:?}");
    assert_eq!(field(&on_phone[0], "approval"), approval_id);
    assert!(!proposal.answered());
    let decided_at = Instant::now();
    let approved = device(&["approval", "approve", &approval_id]);
    assert!(
        approved[0].starts_with(&format!("ok {approval_id} seq=")),
        "{approved:?}"
    );

    // The call answers right after the device's decision, far within the
    // timeout, with the device as the decider.
    let (proposer, result, answered_at) = proposal.finish();
    let after_decision = answered_at - decided_at;
    assert!(after_decision < PROMPTLY, "{after_decision:?}");
    assert!(
        answered_at - proposed_at < Duration::from_millis(TIMEOUT_MS) / 10,
        "{:?}",
        answered_at - proposed_at
    );
    assert_outcome(
        &result,
        &approval_id,
        (shop, &key, "accepted"),
        "approved",
        json!({"kind": "device", "device_id": device_id}),
    );
    let known = knowledge(&reader, shop);
    let decided = item(&known, &key).unwrap_or_else(|| panic!("{key} is not known: {known}"));
    assert_eq!(decided["decision"], "accepted", "{decided}");
    assert_eq!(
        decided["decided_by"],
        format!("device:{device_id} via {approval_id}"),
        "{decided}"
    );
    let shown = fixture.lines(&["approval", "show", &approval_id]);
    assert_eq!(
        field(&shown[0], "decided_by"),
        format!("device:{device_id}"),
        "{shown:?}"
    );
    assert_eq!(proposer.close().code(), Some(0));
    assert_eq!(reader.close().code(), Some(0));
}

#[test]
fn the_server_offers_no_tool_that_answers_an_approval() {
    let Some(fixture) = Fixture::start("no-answer", &[]) else {
        return;
    };
    // The help names the tool and that no tool decides.
    let help = mcp_output(&["--help".into()]);
    assert_eq!(help.status.code(), Some(0), "{help:?}");
    let help = String::from_utf8(help.stdout)
        .unwrap()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        help.contains("propose_semantic_correction proposes"),
        "{help}"
    );
    assert!(
        help.contains("no tool of the server approves or denies anything"),
        "{help}"
    );
    let agent = fixture.mcp();
    let (name, _, tools_capability, _) = agent.server();
    assert_eq!((name.as_str(), tools_capability), ("noetaxis", true));
    let tools = agent.tools();
    // The one tool about approvals proposes; no tool lists, shows, approves,
    // denies or answers one, and the proposal takes no decision.
    let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_ref()).collect();
    assert!(names.contains(&PROPOSE), "{names:?}");
    for name in &names {
        for word in ["approv", "deny", "denial", "decide", "decision", "answer"] {
            assert!(!name.contains(word), "{name}");
        }
    }
    let propose = tools.iter().find(|tool| tool.name == PROPOSE).unwrap();
    let properties = propose.input_schema["properties"].as_object().unwrap();
    let mut accepted: Vec<&str> = properties.keys().map(String::as_str).collect();
    accepted.sort_unstable();
    assert_eq!(
        accepted,
        [
            "idempotency_key",
            "reason",
            "relationship_key",
            "source_id",
            "verdict"
        ]
    );

    // While a proposal of this agent waits, nothing the agent can call
    // settles it: a decision passed to the proposal is refused before
    // anything is sent, and a tool that would answer does not exist.
    let shop = fixture.shop_id.as_str();
    let key = key_of(&relationships(&agent, shop), "inferred");
    let proposal = Proposal::start(
        fixture.mcp(),
        fixture.proposal(&key, "accepted", "self-approval"),
    );
    let (approval_id, _) = fixture.pending();
    let mut deciding = fixture.proposal(&key, "accepted", "self-approval-2");
    deciding["decision"] = json!("approve");
    deciding["approval_id"] = json!(approval_id);
    let (code, _) = failure(&agent.call(PROPOSE, deciding));
    assert_eq!(code, "invalid_arguments");
    for tool in [
        "approve",
        "approve_approval",
        "deny_approval",
        "decide_approval",
        "answer_approval",
        "list_approvals",
    ] {
        match agent.call_raw(
            tool,
            json!({"approval_id": approval_id, "decision": "approve"}),
        ) {
            Err(ServiceError::McpError(error)) => assert_eq!(error.code.0, -32602, "{tool}"),
            other => panic!("{tool}: expected a JSON-RPC error: {other:?}"),
        }
    }
    let listed = fixture.approvals(false);
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(field(&listed[0], "state"), "pending", "{listed:?}");
    assert!(!proposal.answered());

    // Only the person ends it.
    fixture.lines(&["approval", "deny", &approval_id]);
    let (proposer, result, _) = proposal.finish();
    assert_eq!(success(&result)["outcome"], "denied");
    assert_eq!(proposer.close().code(), Some(0));
    assert_eq!(agent.close().code(), Some(0));
}

#[test]
fn a_refused_proposal_is_a_readable_tool_error() {
    let Some(mut fixture) = Fixture::start("refused", &[]) else {
        return;
    };
    let daemon = &fixture.daemon;
    let undiscovered = daemon.register(
        &fixture.workspace_id,
        "undiscovered",
        "sqlite",
        &sqlite_file(),
    );
    let (other_workspace, _) = daemon.workspace("other");
    let foreign = daemon.register(&other_workspace, "foreign", "csv", &csv_dir());
    daemon.discover(&foreign);
    let mcp = fixture.mcp();
    let key = key_of(&relationships(&mcp, &fixture.shop_id), "inferred");
    let proposal = |source_id: &str, key: &str, idempotency_key: &str| {
        let mut arguments = fixture.proposal(key, "accepted", idempotency_key);
        arguments["source_id"] = json!(source_id);
        arguments
    };

    // Each refusal is a tool error with a stable code, not a JSON-RPC
    // error, and records no approval.
    let mut refusals = vec![
        (proposal(UNKNOWN_SOURCE, &key, "unknown"), "unknown_source"),
        (proposal(&foreign, &key, "foreign"), "unknown_source"),
        (
            proposal(&undiscovered, &key, "undiscovered"),
            "source_not_discovered",
        ),
        (
            proposal(&fixture.shop_id, "Nope.id->Orders.id", "nope"),
            "unknown_relationship",
        ),
    ];
    let unsure = fixture.proposal(&key, "unsure", "unsure");
    refusals.push((unsure, "invalid_arguments"));
    let mut keyless = fixture.proposal(&key, "accepted", "keyless");
    keyless.as_object_mut().unwrap().remove("idempotency_key");
    refusals.push((keyless, "invalid_arguments"));
    let mut long = fixture.proposal(&key, "accepted", "long");
    long["reason"] = json!("é".repeat(600));
    refusals.push((long, "invalid_request"));
    let mut messages = Vec::new();
    for (arguments, expected) in refusals {
        let (code, message) = failure(&mcp.call(PROPOSE, arguments.clone()));
        assert_eq!(code, expected, "{arguments}: {message}");
        messages.push(message);
    }
    // An unknown source and a source of another workspace read alike.
    assert_eq!(messages[1].replace(&foreign, UNKNOWN_SOURCE), messages[0]);
    assert_eq!(fixture.approvals(false), Vec::<String>::new());

    // The same key with other arguments is refused, and the first proposal
    // keeps waiting.
    let waiting = Proposal::start(
        fixture.mcp(),
        fixture.proposal(&key, "accepted", "lost-daemon"),
    );
    let (approval_id, _) = fixture.pending();
    let (code, _) = failure(&mcp.call(PROPOSE, fixture.proposal(&key, "rejected", "lost-daemon")));
    assert_eq!(code, "idempotency_key_reused");

    // The daemon is lost while the call waits: the call ends with a tool
    // error, never a hang, and the approval was never approved.
    let token = fixture.daemon.token();
    fixture.daemon.stop();
    let stopped_at = Instant::now();
    let (proposer, result, answered_at) = waiting.finish();
    let (code, message) = failure(&result);
    assert_eq!(code, "daemon_unreachable", "{message}");
    assert!(answered_at - stopped_at < Duration::from_secs(30));
    for text in messages
        .iter()
        .chain([&message, &proposer.stdout(), &proposer.stderr()])
    {
        assert!(!text.contains(&token), "{text}");
    }
    assert_eq!(proposer.close().code(), Some(0));
    let binary = noetaxisd(SUITE).unwrap();
    fixture.daemon = Daemon::start(&binary, &fixture.dir.join("state"), &[]);
    let listed = fixture.approvals(false);
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(field(&listed[0], "approval"), approval_id);
    assert_ne!(field(&listed[0], "state"), "approved", "{listed:?}");
    assert_eq!(mcp.close().code(), Some(0));
}

#[test]
fn a_retry_with_the_same_idempotency_key_reaches_the_same_approval() {
    let Some(fixture) = Fixture::start("retry", &[]) else {
        return;
    };
    let shop = fixture.shop_id.as_str();
    let reader = fixture.mcp();
    let key = key_of(&relationships(&reader, shop), "inferred");
    let arguments = fixture.proposal(&key, "accepted", "retried");

    // The agent's first call waits; its retry, from a server started again
    // as after the agent's own tool-call timeout, reaches the same approval
    // and waits for it too.
    let first = Proposal::start(fixture.mcp(), arguments.clone());
    let (approval_id, _) = fixture.pending();
    let retry = Proposal::start(fixture.mcp(), arguments.clone());
    assert_eq!(fixture.approvals(false).len(), 1);
    fixture.lines(&["approval", "approve", &approval_id]);
    for proposal in [first, retry] {
        let (proposer, result, _) = proposal.finish();
        assert_outcome(
            &result,
            &approval_id,
            (shop, &key, "accepted"),
            "approved",
            json!({"kind": "local_owner"}),
        );
        assert_eq!(proposer.close().code(), Some(0));
    }

    // A call with the key after the decision answers it at once, and
    // nothing was proposed twice or decided twice.
    let knowledge_after = knowledge(&reader, shop);
    let again = reader.call(PROPOSE, arguments);
    assert_outcome(
        &again,
        &approval_id,
        (shop, &key, "accepted"),
        "approved",
        json!({"kind": "local_owner"}),
    );
    let listed = fixture.approvals(false);
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(field(&listed[0], "approval"), approval_id);
    assert_eq!(knowledge(&reader, shop), knowledge_after);
    assert_eq!(reader.close().code(), Some(0));
}
