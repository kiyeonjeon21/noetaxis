//! `noetaxis mcp` as an enrolled device: the built `noetaxis` binary as a
//! stdio MCP server that receives only a device credential file, driven by a
//! scripted rmcp client, against the TLS remote listener of a real
//! `noetaxisd run --remote-listen 127.0.0.1:0` ([ADR 0031], [ADR 0032]).
//!
//! The device enrolls as tests/daemon_remote.rs does: a payload from
//! `noetaxisd device token`, then `noetaxis daemon --device <FILE> enroll`.
//! The server is then launched with `--device <FILE>`, the workspace and the
//! session, and nothing else: no state directory, no token file, and neither
//! `NOETAXIS_STATE_DIR` nor `NOETAXIS_DEVICE` in its environment.
//! A credential file pinned to another fingerprint and a revoked device get
//! no data, only a refusal at startup or a tool error.
//! A device's query is attributed to its device ID, which the local client
//! and the device itself read on the artifact ([ADR 0038]).
//!
//! The sources are the committed fixtures, read in place: the core's SQLite
//! fixture `shop` and the CSV files of fixtures/data `activity`.
//! The support module (tests/mcp_support/mod.rs) starts the daemon and runs
//! the client; see it for the skip rule without the sibling `noetaxisd` and
//! the deadlines.
//!
//! [ADR 0031]: ../../../docs/decisions/0031-mcp-server-placement-and-transport.md
//! [ADR 0032]: ../../../docs/decisions/0032-mcp-agent-identity-and-attribution.md
//! [ADR 0038]: ../../../docs/decisions/0038-mcp-query-tools.md

mod mcp_support;

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use mcp_support::{
    Daemon, Mcp, Scratch, csv_dir, failure, mcp_output, noetaxis, noetaxisd, scratch, sqlite_file,
    success,
};
use noetaxis_protocol::EnrollmentPayload;
use noetaxis_protocol::remote::REMOTE_ADDRESS_FILE;
use serde_json::{Value, json};

/// The tests' name in a skip notice.
const SUITE: &str = "daemon MCP remote";

/// The tools the server declares, in the order it lists them: the nine read
/// tools, then the two query tools, then the correction proposal, which
/// tests/daemon_mcp_correction.rs checks with a device's decision.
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

/// A read of the SQLite fixture with four rows.
const ORDERS: &str = "SELECT id, region FROM Orders ORDER BY id";

/// The declared relationship of the SQLite fixture that the tests accept
/// through the CLI's approval path.
const ACCEPTED: &str = "OrderItems.sku->Products.sku";

/// A source ID no daemon knows.
const UNKNOWN_SOURCE: &str = "src_01jfz8m7r1n5c2h3k4p5q6r7sb";

/// An enrolled device: its credential file and what no output may show.
struct Device {
    /// The credential file, mode 0600.
    path: PathBuf,
    /// The device ID `enroll` printed.
    id: String,
    /// The device secret of the credential file.
    secret: String,
    /// The single-use enrollment token of the payload it enrolled with.
    token: String,
}

/// One running daemon with a remote listener, the workspace `sales`, its
/// open session and the discovered sources `shop` (SQLite) and `activity`
/// (CSV).
struct Fixture {
    daemon: Daemon,
    workspace_id: String,
    session_id: String,
    shop_id: String,
    activity_id: String,
    /// The remote listener's address.
    remote_address: String,
    // Dropped last, so the daemon stops before its directory goes.
    dir: Scratch,
}

impl Fixture {
    /// The fixture of `test`, or `None` when the tests skip.
    fn start(test: &str) -> Option<Self> {
        let binary = noetaxisd(SUITE)?;
        let dir = scratch("noetaxis-cli-daemon-mcp-remote", test);
        let daemon = Daemon::start(
            &binary,
            &dir.join("state"),
            &["--remote-listen", "127.0.0.1:0"],
        );
        let remote_address = fs::read_to_string(daemon.state_dir.join(REMOTE_ADDRESS_FILE))
            .unwrap()
            .trim_end()
            .to_owned();
        // The remote listener is not the local one.
        let local_address = daemon
            .readiness
            .strip_prefix("noetaxisd ready listen=")
            .and_then(|rest| rest.split(' ').next())
            .unwrap();
        assert!(remote_address.starts_with("127.0.0.1:"), "{remote_address}");
        assert_ne!(remote_address, local_address);
        let (workspace_id, session_id) = daemon.workspace("sales");
        let shop_id = daemon.register(&workspace_id, "shop", "sqlite", &sqlite_file());
        daemon.discover(&shop_id);
        let activity_id = daemon.register(&workspace_id, "activity", "csv", &csv_dir());
        daemon.discover(&activity_id);
        Some(Self {
            daemon,
            workspace_id,
            session_id,
            shop_id,
            activity_id,
            remote_address,
            dir,
        })
    }

    /// The stdout lines of the administrative command `noetaxisd <args>` on
    /// the daemon's store, which must succeed.
    fn admin(&self, args: &[&str]) -> Vec<String> {
        let output = self.daemon.admin(args);
        assert_eq!(output.status.code(), Some(0), "{args:?}: {output:?}");
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Enrolls the device `name` with a payload of `noetaxisd device token`
    /// into the new credential file `<name>.json`.
    fn enroll(&self, name: &str) -> Device {
        let printed = self.admin(&["device", "token", "--ttl", "10m"]);
        let [payload] = printed.as_slice() else {
            panic!("expected one payload line: {printed:?}");
        };
        let parsed = EnrollmentPayload::parse(payload).unwrap();
        assert_eq!(parsed.address(), Some(self.remote_address.as_str()));
        let path = self.dir.join(format!("{name}.json"));
        let output = Command::new(noetaxis())
            .arg("daemon")
            .arg("--device")
            .arg(&path)
            .args(["enroll", payload, "--name", name])
            .env_remove("NOETAXIS_STATE_DIR")
            .env_remove("NOETAXIS_DEVICE")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let id = String::from_utf8(output.stdout)
            .unwrap()
            .strip_prefix("ok ")
            .and_then(|rest| rest.strip_suffix('\n'))
            .unwrap_or_else(|| panic!("not an ok line"))
            .to_owned();
        assert!(id.starts_with("dev_"), "{id}");
        // The credential file names the remote listener and the fingerprint
        // of the payload, which is the daemon's.
        let credential = credential(&path);
        assert_eq!(credential["device_id"], id.as_str());
        assert_eq!(credential["address"], self.remote_address.as_str());
        assert_eq!(credential["fingerprint"], parsed.fingerprint());
        Device {
            path,
            id,
            secret: credential["secret"].as_str().unwrap().to_owned(),
            token: parsed.token().to_owned(),
        }
    }

    /// The arguments of a server bound to `sales` as the device whose
    /// credential file is `device`, and nothing else.
    fn device_args(&self, device: &Path) -> Vec<OsString> {
        vec![
            "--device".into(),
            device.into(),
            "--workspace".into(),
            self.workspace_id.clone().into(),
            "--session".into(),
            self.session_id.clone().into(),
        ]
    }

    /// The stdout lines of `noetaxis daemon --device <device> <args>`, the
    /// device's own client over the remote listener, which must succeed.
    fn device_client(&self, device: &Device, args: &[&str]) -> Vec<String> {
        let output = Command::new(noetaxis())
            .arg("daemon")
            .arg("--device")
            .arg(&device.path)
            .args(args)
            .env_remove("NOETAXIS_STATE_DIR")
            .env_remove("NOETAXIS_DEVICE")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{args:?}: {output:?}");
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// One call of every read tool, in the order the server lists them, each
    /// with arguments that answer content.
    fn calls(&self) -> Vec<(&'static str, Value)> {
        let shop = self.shop_id.as_str();
        let activity = self.activity_id.as_str();
        vec![
            ("list_sources", json!({})),
            ("describe_schema", json!({"source_id": shop})),
            (
                "describe_table",
                json!({"source_id": shop, "table": "Orders"}),
            ),
            ("list_relationships", json!({"source_id": shop})),
            ("get_semantic_model", json!({"source_id": activity})),
            (
                "resolve_term",
                json!({"source_id": activity, "term": "plan"}),
            ),
            ("list_metrics", json!({"source_id": shop})),
            (
                "validate_sql",
                json!({
                    "source_id": shop,
                    "statements": ["SELECT region, count(*) FROM Orders GROUP BY region", "DELETE FROM Orders"],
                }),
            ),
            ("get_verified_knowledge", json!({"source_id": shop})),
        ]
    }
}

/// The JSON of the credential file at `path`.
fn credential(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

/// `fingerprint` with its last hexadecimal digit changed.
fn other_fingerprint(fingerprint: &str) -> String {
    let (head, last) = fingerprint.split_at(fingerprint.len() - 1);
    format!("{head}{}", if last == "0" { "1" } else { "0" })
}

/// The item of `items` whose `field` is `value`.
fn find<'a>(items: &'a Value, field: &str, value: &str) -> &'a Value {
    items
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item[field] == value)
        .unwrap_or_else(|| panic!("no item with {field} {value}: {items}"))
}

/// The one stderr line of a `noetaxis mcp` that refused to start: status 1,
/// nothing on stdout, so no MCP message and no data.
fn refused_at_startup(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8(output.stderr.clone()).unwrap();
    let [line] = stderr.lines().collect::<Vec<_>>()[..] else {
        panic!("expected one line: {stderr}");
    };
    assert!(line.starts_with("error: "), "{line}");
    line.to_owned()
}

/// Fails when `text`, named `surface`, holds the device's secret or its
/// enrollment token, or `token`, the daemon's local token.
fn assert_no_credential(surface: &str, text: &str, device: &Device, token: &str) {
    assert!(
        !text.contains(&device.secret),
        "the device secret is in {surface}"
    );
    assert!(
        !text.contains(&device.token),
        "the enrollment token is in {surface}"
    );
    assert!(!text.contains(token), "the local token is in {surface}");
}

#[test]
fn an_enrolled_device_answers_every_read_tool_as_a_local_client_over_the_remote_listener() {
    let Some(fixture) = Fixture::start("as-local") else {
        return;
    };
    // A decision through the CLI's approval path, `noetaxis graph accept`,
    // which reaches `GraphStore::decide`, so verified knowledge holds an
    // approved item beside the declared ones.
    let accepted = Command::new(noetaxis())
        .args(["graph", "accept", ACCEPTED, "--graph"])
        .arg(fixture.daemon.graph(&fixture.shop_id))
        .output()
        .unwrap();
    assert_eq!(accepted.status.code(), Some(0), "{accepted:?}");

    // What a server answers as a local client, with the state directory and
    // the local token.
    let calls = fixture.calls();
    let names: Vec<&str> = calls.iter().map(|(name, _)| *name).collect();
    assert_eq!(names, TOOLS[..9]);
    let local = Mcp::start(
        &fixture
            .daemon
            .mcp_args(&fixture.workspace_id, &fixture.session_id),
    );
    let expected: Vec<Value> = calls
        .iter()
        .map(|(name, arguments)| success(&local.call(name, arguments.clone())))
        .collect();
    assert_eq!(local.close().code(), Some(0));

    // The device's server receives only its credential file, and answers the
    // same over the remote listener.
    let device = fixture.enroll("agent");
    let listed = fixture.admin(&["device", "list"]);
    let [line] = listed.as_slice() else {
        panic!("expected one device: {listed:?}");
    };
    assert!(
        line.starts_with(&format!("device {} ", device.id)) && line.ends_with(" name=agent"),
        "{line}"
    );
    let remote = Mcp::start(&fixture.device_args(&device.path));
    let (name, version, tools_capability, _) = remote.server();
    assert_eq!(
        (name.as_str(), version.as_str(), tools_capability),
        ("noetaxis", env!("CARGO_PKG_VERSION"), true)
    );
    let declared: Vec<String> = remote
        .tools()
        .iter()
        .map(|tool| tool.name.to_string())
        .collect();
    assert_eq!(declared, TOOLS);
    let answers: Vec<Value> = calls
        .iter()
        .map(|(name, arguments)| success(&remote.call(name, arguments.clone())))
        .collect();
    for (((name, _), answer), expected) in calls.iter().zip(&answers).zip(&expected) {
        assert_eq!(answer, expected, "{name}");
        assert_eq!(answer["truncated"], false, "{name}: {answer}");
    }

    // The answers are right, not only alike.
    let [
        sources,
        schema,
        table,
        relationships,
        model,
        terms,
        metrics,
        validated,
        knowledge,
    ] = answers.as_slice()
    else {
        panic!("expected nine answers");
    };
    assert_eq!(sources["workspace_id"], fixture.workspace_id.as_str());
    assert_eq!(sources["session_id"], fixture.session_id.as_str());
    let source_ids: Vec<&str> = sources["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|source| source["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        source_ids,
        [fixture.shop_id.as_str(), fixture.activity_id.as_str()]
    );
    assert_eq!(schema["revision"], 1);
    find(&schema["tables"], "name", "Shipments");
    assert_eq!(
        (table["schema"].as_str(), table["table"].as_str()),
        (Some("main"), Some("Orders"))
    );
    assert_eq!(
        find(&table["columns"], "name", "Customer ID")["declared_type"],
        "INTEGER"
    );
    assert_eq!(
        find(&relationships["relationships"], "key", ACCEPTED)["status"],
        "approved"
    );
    let users = find(&model["entities"], "table", "users");
    assert_eq!(
        find(&users["dimensions"], "name", "plan")["values"],
        json!(["paid", "free"])
    );
    assert_eq!(terms["matches"][0]["target"]["column"], "plan");
    assert_eq!(find(&metrics["metrics"], "name", "sum_total")["agg"], "sum");
    assert_eq!(validated["results"][0]["read_only"], true);
    assert_eq!(validated["results"][0]["route"]["engine"], "sqlite");
    assert_eq!(validated["results"][1]["refusal"]["code"], "read_only");
    let approved = find(&knowledge["items"], "label", ACCEPTED);
    assert_eq!(
        (approved["status"].as_str(), approved["decision"].as_str()),
        (Some("approved"), Some("accepted"))
    );

    // A daemon refusal over the remote listener is a tool error too, and a
    // later call answers.
    let (code, message) =
        failure(&remote.call("describe_schema", json!({"source_id": UNKNOWN_SOURCE})));
    assert_eq!(code, "unknown_source", "{message}");
    assert_eq!(success(&remote.call("list_sources", json!({}))), answers[0]);

    // No output shows the device secret, the enrollment token or the local
    // token.
    let token = fixture.daemon.token();
    assert_eq!(remote.stderr(), "");
    assert_no_credential("the server's stdout", &remote.stdout(), &device, &token);
    assert_eq!(remote.close().code(), Some(0));
}

#[test]
fn an_enrolled_device_executes_and_inspects_queries_attributed_to_its_device_id() {
    let Some(fixture) = Fixture::start("queries") else {
        return;
    };
    let device = fixture.enroll("agent");
    let remote = Mcp::start(&fixture.device_args(&device.path));
    let label = {
        let client = rmcp::model::Implementation::from_build_env();
        format!("{}/{}", client.name, client.version)
    };

    // The device runs a query and reads its artifact over the remote
    // listener.
    let query =
        json!({"source_id": fixture.shop_id, "statement": ORDERS, "idempotency_key": "device"});
    let executed = success(&remote.call("execute_query", query.clone()));
    assert_eq!(executed["row_count"], 4);
    assert_eq!(executed["truncated"], false);
    let artifact = executed["artifact_id"].as_str().unwrap().to_owned();
    let page = success(&remote.call(
        "inspect_artifact",
        json!({"artifact_id": artifact, "offset": 2}),
    ));
    assert_eq!(
        page["rows"],
        json!(executed["rows"].as_array().unwrap()[2..])
    );
    assert_eq!(page["next_offset"], Value::Null);

    // The daemon attributed it to the device: the local client and the
    // device itself read the device's ID on the artifact's provenance.
    let attribution = format!(
        "agent agent=device:{} session={} client={label}",
        device.id, fixture.session_id
    );
    let provenance = format!(
        "provenance session={} query={} origin_block=none",
        fixture.session_id,
        executed["query_id"].as_str().unwrap()
    );
    let local = fixture.daemon.client(&["artifact", "show", &artifact]);
    assert_eq!(local.status.code(), Some(0), "{local:?}");
    let local: Vec<String> = String::from_utf8(local.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    let remote_lines = fixture.device_client(&device, &["artifact", "show", &artifact]);
    for lines in [&local, &remote_lines] {
        assert!(lines.contains(&provenance), "{lines:?}");
        assert!(lines.contains(&attribution), "{lines:?}");
    }
    assert_eq!(local, remote_lines);

    // The key the device used is the device's: the local owner sending it
    // is refused, and runs its own query under its own key, which the device
    // reads too.
    let local_mcp = Mcp::start(
        &fixture
            .daemon
            .mcp_args(&fixture.workspace_id, &fixture.session_id),
    );
    let (code, message) = failure(&local_mcp.call("execute_query", query));
    assert_eq!(code, "idempotency_key_reused", "{message}");
    let owned = success(&local_mcp.call(
        "execute_query",
        json!({"source_id": fixture.activity_id, "statement": "SELECT * FROM users", "idempotency_key": "owner"}),
    ));
    assert_eq!(local_mcp.close().code(), Some(0));
    let read = success(&remote.call(
        "inspect_artifact",
        json!({"artifact_id": owned["artifact_id"]}),
    ));
    assert_eq!(read["rows"], owned["rows"]);
    let owner_lines = fixture.device_client(
        &device,
        &["artifact", "show", owned["artifact_id"].as_str().unwrap()],
    );
    assert!(
        owner_lines.contains(&format!(
            "agent agent=local_owner session={} client={label}",
            fixture.session_id
        )),
        "{owner_lines:?}"
    );

    // No output shows the device secret, the enrollment token or the local
    // token.
    let token = fixture.daemon.token();
    assert_eq!(remote.stderr(), "");
    assert_no_credential("the server's stdout", &remote.stdout(), &device, &token);
    assert_no_credential(
        "the device's client",
        &remote_lines.join("\n"),
        &device,
        &token,
    );
    assert_eq!(remote.close().code(), Some(0));
}

#[test]
fn a_credential_pinned_to_another_fingerprint_or_a_revoked_device_gets_no_data() {
    let Some(fixture) = Fixture::start("refused") else {
        return;
    };
    let device = fixture.enroll("agent");
    let other = fixture.enroll("other");
    let token = fixture.daemon.token();
    let original = fs::read_to_string(&device.path).unwrap();
    let mut pinned_elsewhere = credential(&device.path);
    let fingerprint = pinned_elsewhere["fingerprint"].as_str().unwrap().to_owned();
    pinned_elsewhere["fingerprint"] = Value::from(other_fingerprint(&fingerprint));
    let pinned_elsewhere = pinned_elsewhere.to_string();
    let mut printed = Vec::new();

    // A server whose credential file pins another fingerprint refuses to
    // start: the TLS handshake fails before any request.
    let wrong = fixture.dir.join("pinned-elsewhere.json");
    fs::copy(&device.path, &wrong).unwrap();
    fs::write(&wrong, &pinned_elsewhere).unwrap();
    let line = refused_at_startup(&mcp_output(&fixture.device_args(&wrong)));
    assert!(
        line.starts_with("error: certificate fingerprint mismatch: "),
        "{line}"
    );
    printed.push(line);

    // A running server whose credential file comes to pin another
    // fingerprint answers every tool with a tool error and no data, and
    // answers again once the file is right.
    let mcp = Mcp::start(&fixture.device_args(&device.path));
    // Every tool, the query tools included: a query the device ran, repeated
    // with its key, and a page of its artifact.
    let mut calls = fixture.calls();
    let query =
        json!({"source_id": fixture.shop_id, "statement": ORDERS, "idempotency_key": "refused"});
    let executed = success(&mcp.call("execute_query", query.clone()));
    calls.push(("execute_query", query));
    calls.push((
        "inspect_artifact",
        json!({"artifact_id": executed["artifact_id"]}),
    ));
    let names: Vec<&str> = calls.iter().map(|(name, _)| *name).collect();
    assert_eq!(names, TOOLS[..11]);
    for (name, arguments) in &calls {
        success(&mcp.call(name, arguments.clone()));
    }
    // The correction proposal too, which would wait for a person's decision
    // if it were let through, so it is called only to be refused.
    calls.push((
        "propose_semantic_correction",
        json!({
            "source_id": fixture.shop_id,
            "relationship_key": ACCEPTED,
            "verdict": "accepted",
            "idempotency_key": "refused",
        }),
    ));
    let names: Vec<&str> = calls.iter().map(|(name, _)| *name).collect();
    assert_eq!(names, TOOLS);
    fs::write(&device.path, &pinned_elsewhere).unwrap();
    for (name, arguments) in &calls {
        let (code, message) = failure(&mcp.call(name, arguments.clone()));
        assert_eq!(code, "daemon_unreachable", "{name}: {message}");
        assert!(
            message.contains("certificate fingerprint mismatch"),
            "{name}: {message}"
        );
        printed.push(message);
    }
    fs::write(&device.path, &original).unwrap();
    let sources = success(&mcp.call("list_sources", json!({})));
    assert_eq!(sources["sources"].as_array().unwrap().len(), 2);

    // Revoked beside the running daemon, the device gets a tool error from
    // the daemon for every tool, on the same server, and a new server
    // refuses to start.
    assert_eq!(
        fixture.admin(&["device", "revoke", &device.id]),
        [format!("ok {}", device.id)]
    );
    for (name, arguments) in &calls {
        let (code, message) = failure(&mcp.call(name, arguments.clone()));
        assert_eq!(code, "device_revoked", "{name}: {message}");
        printed.push(message);
    }
    let line = refused_at_startup(&mcp_output(&fixture.device_args(&device.path)));
    assert!(line.contains("device_revoked"), "{line}");
    printed.push(line);
    printed.push(mcp.stdout());
    printed.push(mcp.stderr());
    assert_eq!(mcp.close().code(), Some(0));

    // The other device still answers.
    let still = Mcp::start(&fixture.device_args(&other.path));
    let sources = success(&still.call("list_sources", json!({})));
    assert_eq!(sources["workspace_id"], fixture.workspace_id.as_str());
    printed.push(still.stdout());
    assert_eq!(still.close().code(), Some(0));

    for (index, text) in printed.iter().enumerate() {
        let surface = format!("output {index}");
        assert_no_credential(&surface, text, &device, &token);
        assert_no_credential(&surface, text, &other, &token);
    }
}
