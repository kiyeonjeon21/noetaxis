//! `noetaxis mcp` end to end: the built `noetaxis` binary as a stdio MCP
//! server, driven by a scripted rmcp client over its stdin and stdout,
//! against a real `noetaxisd run` over its loopback listener
//! ([ADR 0031], [ADR 0032], [ADR 0033], [ADR 0038]).
//!
//! The query tools are checked here as members of the tool set, with every
//! other tool; tests/daemon_mcp_query.rs checks what they record and how the
//! query policy bounds them.
//!
//! The sources are the committed fixtures, read in place: the core's SQLite
//! fixture `shop`, with three declared foreign keys and one inferred
//! relationship, and the CSV files of fixtures/data `activity`.
//! The support module (tests/mcp_support/mod.rs) starts the daemon, sets up
//! workspaces and sources with `noetaxis daemon`, and runs the client; see it
//! for the skip rule without the sibling `noetaxisd` and the deadlines.
//!
//! [ADR 0031]: ../../../docs/decisions/0031-mcp-server-placement-and-transport.md
//! [ADR 0032]: ../../../docs/decisions/0032-mcp-agent-identity-and-attribution.md
//! [ADR 0033]: ../../../docs/decisions/0033-mcp-read-tools-and-output-bounds.md
//! [ADR 0038]: ../../../docs/decisions/0038-mcp-query-tools.md

mod mcp_support;

use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use mcp_support::{
    Daemon, Mcp, Scratch, csv_dir, failure, mcp_output, noetaxis, noetaxisd, scratch, sqlite_file,
    success, text,
};
use rmcp::service::ServiceError;
use serde_json::{Value, json};

/// The tests' name in a skip notice and their scratch group.
const SUITE: &str = "daemon MCP";

/// The tools the server declares, in the order it lists them: the nine read
/// tools, then the two query tools, then the correction proposal.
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

/// The tools that record something: an agent query and a correction
/// proposal.
const RECORDING: [&str; 2] = ["execute_query", "propose_semantic_correction"];

/// The tool that waits for a person's decision, which tests/daemon_mcp_correction.rs
/// checks; the tests here call it only where it is refused before it waits.
const PROPOSE: &str = "propose_semantic_correction";

/// A read of the SQLite fixture with four rows.
const ORDERS: &str = "SELECT id, region, order_number FROM Orders ORDER BY id";

/// The declared and inferred relationships of the SQLite fixture.
const DECLARED: [&str; 3] = [
    "Orders.Customer ID->Customers.Customer ID",
    "OrderItems.order_id->Orders.id",
    "OrderItems.sku->Products.sku",
];
const INFERRED: &str = "Shipments.order_id->Orders.id";

/// Write statements, each of which validation refuses as `read_only`.
const WRITES: [&str; 4] = [
    "INSERT INTO Products (sku, name, price) VALUES ('x', 'x', 1)",
    "UPDATE Orders SET region = 'x'",
    "DELETE FROM OrderItems",
    "DROP TABLE Shipments",
];

/// One running daemon with the workspace `sales`, its open session and the
/// discovered sources `shop` (SQLite) and `activity` (CSV).
struct Fixture {
    daemon: Daemon,
    workspace_id: String,
    session_id: String,
    shop_id: String,
    activity_id: String,
    // Dropped last, so the daemon stops before its directory goes.
    dir: Scratch,
}

impl Fixture {
    /// The fixture of `test`, or `None` when the tests skip.
    fn start(test: &str) -> Option<Self> {
        let binary = noetaxisd(SUITE)?;
        let dir = scratch("noetaxis-cli-daemon-mcp", test);
        let daemon = Daemon::start(&binary, &dir.join("state"), &[]);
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
            dir,
        })
    }

    /// The arguments of a server bound to `sales`, followed by `extra`.
    fn args(&self, extra: &[&str]) -> Vec<OsString> {
        let mut args = self.daemon.mcp_args(&self.workspace_id, &self.session_id);
        args.extend(extra.iter().map(OsString::from));
        args
    }

    /// A server bound to `sales`, with `extra` arguments.
    fn mcp(&self, extra: &[&str]) -> Mcp {
        Mcp::start(&self.args(extra))
    }

    /// The snapshot of `sales` as `noetaxis daemon snapshot` prints it: its
    /// sequence number, sessions, blocks, sources, queries and artifacts.
    fn snapshot(&self) -> String {
        let output = self.daemon.client(&["snapshot", &self.workspace_id]);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    /// The query policy of `sales` as `noetaxisd workspace policy show`
    /// prints it.
    fn policy(&self) -> String {
        let output = self
            .daemon
            .admin(&["workspace", "policy", "show", &self.workspace_id]);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }
}

/// The bytes of every file at or directly under each of `paths`.
fn contents(paths: &[PathBuf]) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    for path in paths {
        if path.is_dir() {
            let mut entries: Vec<PathBuf> = fs::read_dir(path)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            entries.sort();
            files.extend(entries);
        } else {
            files.push(path.clone());
        }
    }
    files
        .into_iter()
        .map(|file| {
            let bytes = fs::read(&file).unwrap();
            (file, bytes)
        })
        .collect()
}

/// The strings of `field` of each item of `items`.
fn strings<'a>(items: &'a Value, field: &str) -> Vec<&'a str> {
    items
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item[field].as_str().unwrap())
        .collect()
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

/// Every line of `stdout` is one JSON-RPC message.
fn assert_only_mcp_messages(stdout: &str) {
    assert!(!stdout.is_empty());
    for line in stdout.lines() {
        let message: Value = serde_json::from_str(line)
            .unwrap_or_else(|error| panic!("not a JSON-RPC message ({error}): {line}"));
        assert_eq!(message["jsonrpc"], "2.0", "{line}");
    }
}

#[test]
fn the_server_completes_the_handshake_lists_its_tools_and_answers_every_tool() {
    let Some(fixture) = Fixture::start("every-tool") else {
        return;
    };
    let before = contents(&[sqlite_file(), csv_dir()]);
    let snapshot = fixture.snapshot();
    let policy = fixture.policy();
    assert!(policy.contains(" origin=default "), "{policy}");
    let mcp = fixture.mcp(&[]);
    let (name, version, tools_capability, revision) = mcp.server();
    assert_eq!(name, "noetaxis");
    assert_eq!(version, env!("CARGO_PKG_VERSION"));
    assert!(tools_capability);
    // rmcp's client asks for the newest revision with an initialize
    // handshake, and the server agrees to it.
    assert_eq!(revision, "2025-11-25");

    // Twelve tools, each with an input schema that is a valid JSON Schema of
    // an object that takes no other property; all but execute_query and
    // propose_semantic_correction only read, and none destroys anything.
    let tools = mcp.tools();
    let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_ref()).collect();
    assert_eq!(names, TOOLS);
    for tool in &tools {
        let schema = Value::Object(tool.input_schema.as_ref().clone());
        assert!(
            jsonschema::meta::is_valid(&schema),
            "{}: {schema}",
            tool.name
        );
        assert_eq!(schema["type"], "object", "{}", tool.name);
        let validator = jsonschema::validator_for(&schema).unwrap();
        assert!(
            !validator.is_valid(&json!({"source_id": "src_x", "unknown": 1})),
            "{}",
            tool.name
        );
        let annotations = tool.annotations.as_ref().unwrap();
        assert_eq!(
            annotations.read_only_hint,
            Some(!RECORDING.contains(&tool.name.as_ref())),
            "{}",
            tool.name
        );
        assert_eq!(annotations.destructive_hint, Some(false), "{}", tool.name);
    }
    let schema_of = |name: &str| {
        let tool = tools.iter().find(|tool| tool.name == name).unwrap();
        jsonschema::validator_for(&Value::Object(tool.input_schema.as_ref().clone())).unwrap()
    };
    let shop = fixture.shop_id.as_str();
    let activity = fixture.activity_id.as_str();
    let call = |name: &str, arguments: Value| {
        assert!(
            schema_of(name).is_valid(&arguments),
            "{name}: {arguments} does not fit its schema"
        );
        let answer = success(&mcp.call(name, arguments));
        assert_eq!(answer["truncated"], false, "{name}: {answer}");
        answer
    };

    let sources = call("list_sources", json!({}));
    assert_eq!(sources["workspace_id"], fixture.workspace_id.as_str());
    assert_eq!(sources["session_id"], fixture.session_id.as_str());
    assert_eq!(strings(&sources["sources"], "name"), ["shop", "activity"]);
    assert_eq!(strings(&sources["sources"], "id"), [shop, activity]);
    assert_eq!(strings(&sources["sources"], "kind"), ["sqlite", "csv"]);
    assert_eq!(
        sources["sources"][0]["location"],
        sqlite_file().to_str().unwrap()
    );

    let schema = call("describe_schema", json!({"source_id": shop}));
    assert_eq!(
        (schema["source_id"].as_str(), schema["revision"].as_u64()),
        (Some(shop), Some(1))
    );
    let tables = strings(&schema["tables"], "name");
    for table in ["Customers", "Orders", "Products", "OrderItems", "Shipments"] {
        assert!(tables.contains(&table), "{tables:?}");
    }
    let orders = find(&schema["tables"], "name", "Orders");
    assert_eq!(orders["schema"], "main");
    assert_eq!(
        orders["columns"],
        json!([
            "id",
            "Customer ID",
            "region",
            "order_number",
            "placed_at",
            "total"
        ])
    );
    assert!(orders["row_count"].is_u64(), "{orders}");

    let table = call(
        "describe_table",
        json!({"source_id": shop, "table": "orders"}),
    );
    assert_eq!(
        (table["schema"].as_str(), table["table"].as_str()),
        (Some("main"), Some("Orders"))
    );
    assert_eq!(
        strings(&table["columns"], "name"),
        [
            "id",
            "Customer ID",
            "region",
            "order_number",
            "placed_at",
            "total"
        ]
    );
    let customer = find(&table["columns"], "name", "Customer ID");
    assert_eq!(customer["declared_type"], "INTEGER");
    assert_eq!(customer["nullable"], false);
    assert_eq!(customer["ordinal"], 1);
    assert_eq!(customer["constraints"][0]["type"], "foreign_key");
    assert_eq!(
        customer["constraints"][0]["references"],
        json!({"schema": "main", "table": "Customers", "column": "Customer ID"})
    );
    assert_eq!(
        find(&table["columns"], "name", "total")["declared_type"],
        "DECIMAL(10,2)"
    );

    let relationships = call("list_relationships", json!({"source_id": shop}));
    assert_eq!(relationships["revision"], 1);
    for key in DECLARED {
        let relationship = find(&relationships["relationships"], "key", key);
        assert_eq!(
            (
                relationship["kind"].as_str(),
                relationship["status"].as_str()
            ),
            (Some("declared"), Some("declared"))
        );
    }
    let inferred = find(&relationships["relationships"], "key", INFERRED);
    assert_eq!(inferred["status"], "inferred");
    assert!(inferred["confidence"].is_u64(), "{inferred}");
    let shipments = call(
        "list_relationships",
        json!({"source_id": shop, "table": "Shipments"}),
    );
    assert_eq!(strings(&shipments["relationships"], "key"), [INFERRED]);

    let model = call("get_semantic_model", json!({"source_id": activity}));
    let users = find(&model["entities"], "table", "users");
    let plan = find(&users["dimensions"], "name", "plan");
    assert_eq!(
        (plan["kind"].as_str(), plan["column"].as_str()),
        (Some("categorical"), Some("plan"))
    );
    assert_eq!(plan["values"], json!(["paid", "free"]));
    let shop_model = call("get_semantic_model", json!({"source_id": shop}));
    let order_entity = find(&shop_model["entities"], "table", "Orders");
    assert_eq!(order_entity["belongs_to"], json!(["Customer"]));

    let terms = call(
        "resolve_term",
        json!({"source_id": activity, "term": "plan", "limit": 1}),
    );
    let [best] = terms["matches"].as_array().unwrap().as_slice() else {
        panic!("expected one match: {terms}");
    };
    assert_eq!(best["kind"], "dimension");
    assert_eq!(best["target"]["column"], "plan");
    assert!(best["score"].as_f64().unwrap() > 0.0);
    let measure = call(
        "resolve_term",
        json!({"source_id": shop, "term": "sum_total"}),
    );
    assert_eq!(measure["matches"][0]["target"]["metric"], "sum_total");
    let nothing = call(
        "resolve_term",
        json!({"source_id": shop, "term": "zzzz qqqq"}),
    );
    assert_eq!(nothing["matches"], json!([]));

    let metrics = call("list_metrics", json!({"source_id": shop}));
    let total = find(&metrics["metrics"], "name", "sum_total");
    assert_eq!(
        (
            total["entity"].as_str(),
            total["table"].as_str(),
            total["agg"].as_str(),
            total["column"].as_str()
        ),
        (
            order_entity["name"].as_str(),
            Some("Orders"),
            Some("sum"),
            Some("total")
        )
    );
    let count = find(&metrics["metrics"], "name", "Orders_count");
    assert_eq!(
        (count["agg"].as_str(), count["column"].is_null()),
        (Some("count"), true)
    );
    let only_orders = call(
        "list_metrics",
        json!({"source_id": shop, "entity": "Orders"}),
    );
    assert!(
        only_orders["metrics"]
            .as_array()
            .unwrap()
            .iter()
            .all(|metric| metric["table"] == "Orders"),
        "{only_orders}"
    );

    let validated = call(
        "validate_sql",
        json!({"source_id": shop, "statements": ["SELECT region, count(*) FROM Orders GROUP BY region"]}),
    );
    let [result] = validated["results"].as_array().unwrap().as_slice() else {
        panic!("expected one result: {validated}");
    };
    assert_eq!(result["index"], 0);
    assert_eq!(result["read_only"], true);
    assert_eq!(result["refusal"], Value::Null);
    assert_eq!(result["route"]["engine"], "sqlite");
    assert_eq!(result["route"]["sources"], json!(["shop"]));
    assert!(!result["route"]["reason"].as_str().unwrap().is_empty());

    let knowledge = call("get_verified_knowledge", json!({"source_id": shop}));
    assert_eq!(knowledge["revision"], 1);
    for item in knowledge["items"].as_array().unwrap() {
        assert_eq!(item["status"], "declared", "{item}");
        assert_eq!(item["decision"], Value::Null, "{item}");
    }
    let labels = strings(&knowledge["items"], "label");
    for key in DECLARED {
        assert!(labels.contains(&key), "{labels:?}");
    }
    assert!(!labels.contains(&INFERRED), "{labels:?}");

    // The nine read tools changed nothing.
    assert_eq!(fixture.snapshot(), snapshot);

    // The query tools: a read-only query, its preview, and a page of its
    // artifact with the same rows.
    let executed = call(
        "execute_query",
        json!({"source_id": shop, "statement": ORDERS, "idempotency_key": "every-tool"}),
    );
    assert_eq!(executed["row_count"], 4);
    assert_eq!(executed["artifact_truncated"], false);
    assert_eq!(executed["rows"].as_array().unwrap().len(), 4);
    assert_eq!(executed["rows"][0][0], 1);
    assert_eq!(
        strings(&executed["columns"], "name"),
        ["id", "region", "order_number"]
    );
    let page = call(
        "inspect_artifact",
        json!({"artifact_id": executed["artifact_id"], "offset": 1, "limit": 2}),
    );
    assert_eq!(
        page["rows"],
        json!(executed["rows"].as_array().unwrap()[1..3])
    );
    assert_eq!(
        (&page["offset"], &page["next_offset"]),
        (&json!(1), &json!(3))
    );

    // stdout held only MCP messages, nothing went to stderr, the server exits
    // with status 0 once its stdin closes, the query is the only change of
    // the workspace, and no source and no query policy changed.
    assert_only_mcp_messages(&mcp.stdout());
    assert_eq!(mcp.stderr(), "");
    assert_eq!(mcp.close().code(), Some(0));
    let changed = fixture.snapshot();
    assert!(
        changed.contains(&format!(
            "artifact {} query={} rows=4 ",
            executed["artifact_id"].as_str().unwrap(),
            executed["query_id"].as_str().unwrap()
        )),
        "{changed}"
    );
    assert_eq!(contents(&[sqlite_file(), csv_dir()]), before);
    assert_eq!(fixture.policy(), policy);
}

#[test]
fn every_tool_is_cut_at_the_items_cap_and_at_the_bytes_cap_and_says_so() {
    let Some(fixture) = Fixture::start("caps") else {
        return;
    };
    let shop = fixture.shop_id.as_str();
    let whole = fixture.mcp(&[]);
    // An artifact for inspect_artifact, from the same query execute_query
    // repeats below with the same key.
    let query = json!({"source_id": shop, "statement": ORDERS, "idempotency_key": "caps"});
    let executed = success(&whole.call("execute_query", query.clone()));
    let artifact = executed["artifact_id"].clone();
    // Every call answers at least two items under the default caps.
    let calls: [(&str, Value, &str); 11] = [
        ("list_sources", json!({}), "sources"),
        ("describe_schema", json!({"source_id": shop}), "tables"),
        (
            "describe_table",
            json!({"source_id": shop, "table": "Orders"}),
            "columns",
        ),
        (
            "list_relationships",
            json!({"source_id": shop}),
            "relationships",
        ),
        ("get_semantic_model", json!({"source_id": shop}), "entities"),
        (
            "resolve_term",
            json!({"source_id": shop, "term": "orders", "limit": 5}),
            "matches",
        ),
        ("list_metrics", json!({"source_id": shop}), "metrics"),
        (
            "validate_sql",
            json!({"source_id": shop, "statements": ["SELECT 1", "SELECT 2", "DELETE FROM Orders"]}),
            "results",
        ),
        (
            "get_verified_knowledge",
            json!({"source_id": shop}),
            "items",
        ),
        ("execute_query", query, "rows"),
        ("inspect_artifact", json!({"artifact_id": artifact}), "rows"),
    ];
    // Every tool but the correction proposal, whose result has no items to
    // cut.
    let names: Vec<&str> = calls.iter().map(|(name, _, _)| *name).collect();
    assert_eq!(names, TOOLS[..TOOLS.len() - 1]);
    assert_eq!(TOOLS[TOOLS.len() - 1], PROPOSE);

    let full: Vec<(Value, usize)> = calls
        .iter()
        .map(|(name, arguments, field)| {
            let result = whole.call(name, arguments.clone());
            let answer = success(&result);
            assert_eq!(answer["truncated"], false, "{name}: {answer}");
            let items = answer[*field].as_array().unwrap().len();
            assert!(items >= 2, "{name} answered {items} items: {answer}");
            (answer, text(&result).len())
        })
        .collect();
    assert_eq!(whole.close().code(), Some(0));

    // The items cap: one item, the first, and truncated.
    let one = fixture.mcp(&["--max-items", "1"]);
    for ((name, arguments, field), (answer, _)) in calls.iter().zip(&full) {
        let cut = success(&one.call(name, arguments.clone()));
        assert_eq!(cut["truncated"], true, "{name}: {cut}");
        assert_eq!(cut[*field], json!([answer[*field][0]]), "{name}");
    }
    assert_eq!(one.close().code(), Some(0));

    // The bytes cap, one byte under the whole answer: a shorter prefix of the
    // items within the cap, and truncated.
    for ((name, arguments, field), (answer, size)) in calls.iter().zip(&full) {
        let cap = size - 1;
        assert!(cap >= 256, "{name}: the whole answer is only {size} bytes");
        let capped = fixture.mcp(&["--max-bytes", &cap.to_string()]);
        let result = capped.call(name, arguments.clone());
        let cut = success(&result);
        assert_eq!(cut["truncated"], true, "{name}: {cut}");
        assert!(
            text(&result).len() <= cap,
            "{name}: {} > {cap}",
            text(&result).len()
        );
        let kept = cut[*field].as_array().unwrap();
        let all = answer[*field].as_array().unwrap();
        assert!(kept.len() < all.len(), "{name}");
        assert_eq!(kept.as_slice(), &all[..kept.len()], "{name}");
        assert_eq!(capped.close().code(), Some(0));
    }
}

#[test]
fn validate_sql_routes_a_read_and_refuses_every_write_without_running_anything() {
    let Some(fixture) = Fixture::start("validate-sql") else {
        return;
    };
    let before = contents(&[sqlite_file(), csv_dir()]);
    let snapshot = fixture.snapshot();
    assert!(snapshot.starts_with(&format!("snapshot {} seq=", fixture.workspace_id)));
    let mcp = fixture.mcp(&[]);

    let mut statements = vec!["SELECT region, count(*) FROM Orders GROUP BY region"];
    statements.extend(WRITES);
    let validated = success(&mcp.call(
        "validate_sql",
        json!({"source_id": fixture.shop_id, "statements": statements}),
    ));
    let results = validated["results"].as_array().unwrap();
    assert_eq!(results.len(), statements.len(), "{validated}");
    let read = &results[0];
    assert_eq!(read["read_only"], true);
    assert_eq!(read["refusal"], Value::Null);
    assert_eq!(read["route"]["engine"], "sqlite");
    assert_eq!(read["route"]["sources"], json!(["shop"]));
    assert!(!read["route"]["reason"].as_str().unwrap().is_empty());
    for (index, (statement, result)) in statements.iter().zip(results).enumerate().skip(1) {
        assert_eq!(result["index"], index, "{statement}");
        assert_eq!(result["read_only"], false, "{statement}: {result}");
        assert_eq!(
            result["refusal"]["code"], "read_only",
            "{statement}: {result}"
        );
        assert!(!result["refusal"]["message"].as_str().unwrap().is_empty());
        assert_eq!(result["route"]["engine"], "sqlite", "{statement}");
    }

    // A directory of CSV files routes to embedded DuckDB and refuses writes
    // too.
    let csv = success(&mcp.call(
        "validate_sql",
        json!({
            "source_id": fixture.activity_id,
            "statements": ["SELECT * FROM users", "DROP TABLE users", "DELETE FROM payments"],
        }),
    ));
    let results = csv["results"].as_array().unwrap();
    assert_eq!(results[0]["route"]["engine"], "duckdb");
    assert_eq!(results[0]["route"]["sources"], json!(["activity"]));
    assert_eq!(results[0]["read_only"], true);
    for result in &results[1..] {
        assert_eq!(result["read_only"], false, "{result}");
        assert_eq!(result["refusal"]["code"], "read_only", "{result}");
    }

    // No statement at all is invalid arguments, not a validation.
    let (code, _) = failure(&mcp.call(
        "validate_sql",
        json!({"source_id": fixture.shop_id, "statements": []}),
    ));
    assert_eq!(code, "invalid_arguments");

    // Nothing ran: the workspace's sequence number, blocks, queries and
    // artifacts, and every byte of the sources, are as they were.
    assert_eq!(fixture.snapshot(), snapshot);
    assert_eq!(contents(&[sqlite_file(), csv_dir()]), before);
    assert_eq!(mcp.close().code(), Some(0));
}

#[test]
fn verified_knowledge_holds_the_declared_and_approved_items_and_nothing_inferred() {
    let Some(fixture) = Fixture::start("verified-knowledge") else {
        return;
    };
    // Two decisions through the CLI's approval path, `noetaxis graph accept`
    // and `graph reject`, which reach `GraphStore::decide`, on the daemon's
    // own graph file.
    let graph = fixture.daemon.graph(&fixture.shop_id);
    let accepted = DECLARED[2];
    let rejected = DECLARED[0];
    for (action, key) in [("accept", accepted), ("reject", rejected)] {
        let output = Command::new(noetaxis())
            .args(["graph", action, key, "--graph"])
            .arg(&graph)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let line: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(line["status"], "approved");
    }

    let mcp = fixture.mcp(&[]);
    let shop = fixture.shop_id.as_str();
    // The graph holds a relationship of another status, inferred, as the
    // relationships tool shows, beside the approved and declared ones.
    let relationships = success(&mcp.call("list_relationships", json!({"source_id": shop})));
    let status = |key: &str| {
        find(&relationships["relationships"], "key", key)["status"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(status(INFERRED), "inferred");
    assert_eq!(status(accepted), "approved");
    assert_eq!(status(rejected), "approved");
    assert_eq!(status(DECLARED[1]), "declared");

    let knowledge = success(&mcp.call("get_verified_knowledge", json!({"source_id": shop})));
    assert_eq!(knowledge["truncated"], false);
    let items = knowledge["items"].as_array().unwrap();
    for item in items {
        let status = item["status"].as_str().unwrap();
        assert!(status == "declared" || status == "approved", "{item}");
        assert_eq!(item["decision"].is_string(), status == "approved", "{item}");
        assert_eq!(
            item["decided_by"].is_string(),
            status == "approved",
            "{item}"
        );
    }
    let item = |label: &str| find(&knowledge["items"], "label", label);
    let approved = item(accepted);
    assert_eq!(
        (
            approved["kind"].as_str(),
            approved["status"].as_str(),
            approved["decision"].as_str(),
            approved["decided_by"].as_str()
        ),
        (
            Some("relationship"),
            Some("approved"),
            Some("accepted"),
            Some("cli")
        )
    );
    let refused = item(rejected);
    assert_eq!(
        (refused["status"].as_str(), refused["decision"].as_str()),
        (Some("approved"), Some("rejected"))
    );
    let declared = item(DECLARED[1]);
    assert_eq!(
        (declared["status"].as_str(), declared["decision"].as_str()),
        (Some("declared"), None)
    );
    assert!(
        items.iter().all(|item| item["label"] != INFERRED),
        "{knowledge}"
    );
    // The semantic model's entities are inferred, and none is verified.
    assert!(
        items.iter().all(|item| !matches!(
            item["kind"].as_str(),
            Some("entity" | "dimension" | "measure")
        )),
        "{knowledge}"
    );
    assert_eq!(mcp.close().code(), Some(0));
}

#[test]
fn daemon_errors_are_tool_errors_and_a_later_call_succeeds() {
    let Some(mut fixture) = Fixture::start("errors") else {
        return;
    };
    let daemon = &fixture.daemon;
    // A source registered but never discovered, a source whose file is gone,
    // and a source of another workspace.
    let pending = daemon.register(&fixture.workspace_id, "pending", "sqlite", &sqlite_file());
    let copy = fixture.dir.join("gone.db");
    fs::copy(sqlite_file(), &copy).unwrap();
    let gone = daemon.register(&fixture.workspace_id, "gone", "sqlite", &copy);
    fs::remove_file(&copy).unwrap();
    let (other_workspace, other_session) = daemon.workspace("other");
    let foreign = daemon.register(&other_workspace, "foreign", "csv", &csv_dir());
    daemon.discover(&foreign);
    let unknown = "src_01jfz8m7r1n5c2h3k4p5q6r7sb";
    let token = daemon.token();
    // An artifact of the other workspace, from a server bound to it.
    let other = Mcp::start(&daemon.mcp_args(&other_workspace, &other_session));
    let foreign_artifact = success(&other.call(
        "execute_query",
        json!({"source_id": foreign, "statement": "SELECT * FROM users", "idempotency_key": "foreign"}),
    ))["artifact_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(other.close().code(), Some(0));

    let mcp = fixture.mcp(&[]);
    let mut answers = Vec::new();
    let mut expect = |name: &str, arguments: Value, code: &str| -> String {
        let result = mcp.call(name, arguments);
        let (found, message) = failure(&result);
        assert_eq!(found, code, "{name}: {message}");
        answers.push(text(&result));
        // A later valid call on the same server succeeds.
        let sources = success(&mcp.call("list_sources", json!({})));
        assert_eq!(sources["sources"].as_array().unwrap().len(), 4);
        message
    };

    let unknown_message = expect(
        "describe_schema",
        json!({"source_id": unknown}),
        "unknown_source",
    );
    let foreign_message = expect(
        "describe_schema",
        json!({"source_id": foreign}),
        "unknown_source",
    );
    // The source of another workspace is answered exactly as an unknown one.
    assert_eq!(foreign_message.replace(&foreign, unknown), unknown_message);
    for tool in &TOOLS[1..] {
        let (arguments, code) = match *tool {
            "describe_table" => (
                json!({"source_id": foreign, "table": "users"}),
                "unknown_source",
            ),
            "resolve_term" => (
                json!({"source_id": foreign, "term": "users"}),
                "unknown_source",
            ),
            "validate_sql" => (
                json!({"source_id": foreign, "statements": ["SELECT 1"]}),
                "unknown_source",
            ),
            "execute_query" => (
                json!({"source_id": foreign, "statement": "SELECT 1", "idempotency_key": "x"}),
                "unknown_source",
            ),
            // An artifact of another workspace is answered as an unknown one.
            "inspect_artifact" => (json!({"artifact_id": foreign_artifact}), "unknown_artifact"),
            // Refused before anything is proposed, so nothing waits.
            PROPOSE => (
                json!({
                    "source_id": foreign,
                    "relationship_key": "payments.user_id->users.id",
                    "verdict": "accepted",
                    "idempotency_key": "foreign",
                }),
                "unknown_source",
            ),
            _ => (json!({"source_id": foreign}), "unknown_source"),
        };
        expect(tool, arguments, code);
    }
    expect(
        "describe_schema",
        json!({"source_id": pending}),
        "source_not_discovered",
    );
    expect(
        "list_relationships",
        json!({"source_id": pending}),
        "source_not_discovered",
    );
    expect(
        PROPOSE,
        json!({
            "source_id": pending,
            "relationship_key": INFERRED,
            "verdict": "accepted",
            "idempotency_key": "pending",
        }),
        "source_not_discovered",
    );
    expect(
        "validate_sql",
        json!({"source_id": gone, "statements": ["SELECT 1"]}),
        "source_unavailable",
    );
    expect(
        "describe_table",
        json!({"source_id": fixture.shop_id, "table": "Nope"}),
        "unknown_table",
    );
    expect(
        "describe_table",
        json!({"source_id": fixture.shop_id}),
        "invalid_arguments",
    );
    expect(
        "resolve_term",
        json!({"source_id": fixture.shop_id, "term": "orders", "limit": 0}),
        "invalid_request",
    );
    // A failed query is a tool error with the query's own code.
    expect(
        "execute_query",
        json!({"source_id": fixture.shop_id, "statement": "DROP TABLE Orders", "idempotency_key": "drop"}),
        "read_only",
    );
    expect(
        "execute_query",
        json!({"source_id": fixture.shop_id, "statement": "SELECT", "idempotency_key": "bad"}),
        "query_failed",
    );
    expect(
        "execute_query",
        json!({"source_id": gone, "statement": "SELECT 1", "idempotency_key": "gone"}),
        "source_unavailable",
    );

    // A tool the server does not declare stays a JSON-RPC error.
    match mcp.call_raw("drop_everything", json!({})) {
        Err(ServiceError::McpError(error)) => assert_eq!(error.code.0, -32602),
        other => panic!("expected a JSON-RPC error: {other:?}"),
    }

    // The daemon stops while the server runs: a tool error, then the same
    // call succeeds once a daemon runs again on the state directory.
    let state_dir = fixture.daemon.state_dir.clone();
    fixture.daemon.stop();
    let stopped = mcp.call("list_sources", json!({}));
    let (code, message) = failure(&stopped);
    assert_eq!(code, "daemon_unreachable", "{message}");
    answers.push(text(&stopped));
    let binary = noetaxisd(SUITE).unwrap();
    fixture.daemon = Daemon::start(&binary, &state_dir, &[]);
    let sources = success(&mcp.call("list_sources", json!({})));
    assert_eq!(sources["sources"].as_array().unwrap().len(), 4);

    // No answer and nothing on stderr holds either daemon's local token.
    let tokens = [token, fixture.daemon.token()];
    for answer in answers.iter().chain([&mcp.stdout(), &mcp.stderr()]) {
        for token in &tokens {
            assert!(!answer.contains(token.as_str()), "{answer}");
        }
    }
    assert_only_mcp_messages(&mcp.stdout());
    assert_eq!(mcp.close().code(), Some(0));
}

#[test]
fn a_server_whose_stdin_closes_before_the_handshake_exits_with_status_0_and_writes_nothing() {
    let Some(binary) = noetaxisd(SUITE) else {
        return;
    };
    let dir = scratch("noetaxis-cli-daemon-mcp", "closed-stdin");
    let daemon = Daemon::start(&binary, &dir.join("state"), &[]);
    let (workspace_id, session_id) = daemon.workspace("sales");

    // The operator guide's check by hand, `noetaxis mcp ... </dev/null`: a
    // binding the startup check accepts, then a stdin that ends before any
    // MCP message, is a clean end of input.
    let output = mcp_output(&daemon.mcp_args(&workspace_id, &session_id));
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn a_workspace_or_session_that_is_not_open_is_refused_at_startup() {
    let Some(binary) = noetaxisd(SUITE) else {
        return;
    };
    let dir = scratch("noetaxis-cli-daemon-mcp", "startup");
    let daemon = Daemon::start(&binary, &dir.join("state"), &[]);
    assert!(
        daemon.readiness.contains(" listen=127.0.0.1:"),
        "{}",
        daemon.readiness
    );
    let (workspace_id, session_id) = daemon.workspace("sales");
    let (other_workspace, other_session) = daemon.workspace("other");
    let closed = daemon.create(&["session", "create", &workspace_id]);
    daemon.create(&["session", "close", &closed]);

    let refused = |args: Vec<OsString>, expected: &str| {
        let output = mcp_output(&args);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        let [line] = stderr.lines().collect::<Vec<_>>()[..] else {
            panic!("expected one line: {stderr}");
        };
        assert!(line.starts_with("error: "), "{line}");
        assert!(line.contains(expected), "{line} lacks {expected}");
        assert!(!line.contains(&daemon.token()), "{line}");
    };
    refused(
        daemon.mcp_args("ws_01jfz8m7r1n5c2h3k4p5q6r7sb", &session_id),
        "unknown_workspace",
    );
    refused(
        daemon.mcp_args(&workspace_id, "ses_01jfz8m7r1n5c2h3k4p5q6r7sb"),
        "has no session",
    );
    refused(
        daemon.mcp_args(&workspace_id, &other_session),
        "has no session",
    );
    refused(daemon.mcp_args(&workspace_id, &closed), "is closed");
    // No daemon on a state directory: nothing to reach.
    let empty = dir.join("empty");
    fs::create_dir(&empty).unwrap();
    let mut unreachable = daemon.mcp_args(&workspace_id, &session_id);
    unreachable[1] = empty.into_os_string();
    refused(unreachable, "listen-address");

    // The caps can only be lowered, and the bytes cap not below 256.
    for (flag, value) in [
        ("--max-items", "0"),
        ("--max-items", "201"),
        ("--max-bytes", "255"),
        ("--max-bytes", "65537"),
    ] {
        let mut args = daemon.mcp_args(&other_workspace, &other_session);
        args.extend([OsString::from(flag), OsString::from(value)]);
        let output = mcp_output(&args);
        assert_eq!(output.status.code(), Some(2), "{flag} {value}: {output:?}");
    }

    // The help names the binding, the connection and the cap flags.
    let help = Command::new(noetaxis())
        .args(["mcp", "--help"])
        .output()
        .unwrap();
    assert_eq!(help.status.code(), Some(0));
    let help = String::from_utf8(help.stdout).unwrap();
    for flag in [
        "--workspace",
        "--session",
        "--state-dir",
        "--address",
        "--token-file",
        "--device",
        "--max-items",
        "--max-bytes",
    ] {
        assert!(help.contains(flag), "{flag}: {help}");
    }
}
