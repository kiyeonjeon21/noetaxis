//! The read operations on a discovered source over protocol version 1
//! against a real `noetaxisd run` over real sockets: the schema, the
//! semantic model, term resolution and the verified knowledge of a
//! discovered source; a source not discovered yet and an unknown source;
//! statement validation of a read and of every kind of write, which runs
//! nothing and changes neither the workspace nor the source; the verified
//! knowledge after decisions made through the graph's single approval path;
//! and the same operations reached on the remote listener as an enrolled
//! device and refused without a credential.
//!
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, listening on ports the operating system chose; no
//! fixed sleep gates an assertion (see `daemon_support`).
//! The fixtures are read in place by absolute path, and their bytes are
//! compared before and after.

mod daemon_support;
#[path = "daemon_support/remote.rs"]
mod remote_support;
mod scratch_support;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use noetaxis_core::graph::store::GraphStore;
use noetaxis_core::intelligence::Verdict;
use noetaxis_daemon::id::SourceId;
use noetaxis_daemon::state_dir::GRAPHS_DIR;
use noetaxis_protocol::local::{self, WORKSPACES_PATH, bearer};
use noetaxis_protocol::{
    CreateWorkspaceResponse, DiscoverSourceResponse, ErrorCode, EventType, RegisterSourceResponse,
    ResolveTermsResponse, SemanticModelResponse, ShowSourceResponse, Snapshot,
    SourceSchemaResponse, ValidateStatementResponse, VerifiedKnowledgeResponse,
};
use serde_json::json;

use daemon_support::{Client, Daemon, Reply, websocket_handshake};
use remote_support::{Follower, RemoteDaemon, TlsClient};
use scratch_support::Scratch;

/// A fresh directory for one test; its state directory is `state` inside
/// it, which does not exist yet.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-discovery-reads", test);
    fs::create_dir(&dir).unwrap();
    dir
}

/// The absolute, canonical path of a fixture of the core.
fn core_fixture(name: &str) -> String {
    canonical(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../noetaxis-core/tests/fixtures")
            .join(name),
    )
}

/// The absolute, canonical path of the CSV fixtures of the oracle:
/// `users.csv`, `payments.csv` and `events.csv`.
fn csv_dir() -> String {
    canonical(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/data"))
}

fn canonical(path: &Path) -> String {
    fs::canonicalize(path).unwrap().to_str().unwrap().to_owned()
}

/// The bytes of every file of `paths`, files of directories included, by
/// path.
fn contents(paths: &[&str]) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    for path in paths {
        let path = Path::new(path);
        if path.is_dir() {
            let mut entries: Vec<PathBuf> = fs::read_dir(path)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            entries.sort();
            for entry in entries {
                files.push((entry.clone(), fs::read(&entry).unwrap()));
            }
        } else {
            files.push((path.to_path_buf(), fs::read(path).unwrap()));
        }
    }
    files
}

fn create_workspace(client: &mut Client, name: &str) -> String {
    let created: CreateWorkspaceResponse = client
        .post(
            WORKSPACES_PATH,
            Some(&format!("create-{name}")),
            &json!({ "name": name }).to_string(),
        )
        .json();
    created.workspace.id
}

/// Registers the source `name` of `kind` at `location` in `workspace_id`.
fn register(
    client: &mut Client,
    workspace_id: &str,
    name: &str,
    kind: &str,
    location: &str,
) -> String {
    let registered: RegisterSourceResponse = client
        .post(
            &local::sources_path(workspace_id),
            Some(&format!("register-{name}")),
            &json!({ "name": name, "kind": kind, "location": location }).to_string(),
        )
        .json();
    registered.source.id
}

/// Discovers `source_id`, which records revision 1.
fn discover(client: &mut Client, source_id: &str) {
    let discovered: DiscoverSourceResponse = client
        .post(
            &local::discover_source_path(source_id),
            Some(&format!("discover-{source_id}")),
            "{}",
        )
        .json();
    assert_eq!(discovered.revision, 1);
}

/// What a read must leave unchanged in a workspace: its latest sequence
/// number, its blocks, its queries and its artifacts.
fn workspace_state(client: &mut Client, workspace_id: &str) -> String {
    let snapshot: Snapshot = client.get(&local::snapshot_path(workspace_id)).json();
    json!({
        "seq": snapshot.seq,
        "last_seq": snapshot.workspace.last_seq,
        "blocks": snapshot.blocks,
        "queries": snapshot.queries,
        "artifacts": snapshot.artifacts,
    })
    .to_string()
}

fn validate(client: &mut Client, source_id: &str, sql: &str) -> Reply {
    client.post(
        &local::validate_statement_path(source_id),
        None,
        &json!({ "sql": sql }).to_string(),
    )
}

fn resolve(client: &mut Client, source_id: &str, query: &str, limit: Option<u64>) -> Reply {
    let body = match limit {
        Some(limit) => json!({ "query": query, "limit": limit }),
        None => json!({ "query": query }),
    };
    client.post(
        &local::resolve_terms_path(source_id),
        None,
        &body.to_string(),
    )
}

/// The writes every validation test refuses.
const WRITES: [&str; 4] = [
    "INSERT INTO Customers (email) VALUES ('new@example.com')",
    "UPDATE Orders SET region = 'north'",
    "DELETE FROM OrderItems",
    "DROP TABLE Shipments",
];

#[test]
fn a_discovered_source_answers_its_schema_model_terms_and_knowledge_and_changes_nothing() {
    let dir = scratch("reads-of-a-discovered-source");
    let shop = core_fixture("sample.db");
    let before = contents(&[&shop, &csv_dir()]);
    let daemon = Daemon::start(&dir.join("state"));
    let mut client = daemon.client();
    let workspace_id = create_workspace(&mut client, "sales");
    let source_id = register(&mut client, &workspace_id, "shop", "sqlite", &shop);
    discover(&mut client, &source_id);
    let activity_id = register(&mut client, &workspace_id, "activity", "csv", &csv_dir());
    discover(&mut client, &activity_id);
    let state = workspace_state(&mut client, &workspace_id);
    let schema: SourceSchemaResponse = client.get(&local::source_schema_path(&source_id)).json();
    assert_eq!(
        (schema.source_id.as_str(), schema.revision),
        (source_id.as_str(), 1)
    );
    let names: Vec<&str> = schema
        .tables
        .iter()
        .map(|table| table.name.as_str())
        .collect();
    for table in ["Customers", "Orders", "Products", "OrderItems", "Shipments"] {
        assert!(names.contains(&table), "{names:?}");
    }
    let orders = schema
        .tables
        .iter()
        .find(|table| table.name == "Orders")
        .unwrap();
    assert_eq!(orders.schema, "main");
    assert!(orders.row_count.is_some(), "{orders:?}");
    let columns: Vec<&str> = orders
        .columns
        .iter()
        .map(|column| column.name.as_str())
        .collect();
    assert_eq!(
        columns,
        [
            "id",
            "Customer ID",
            "region",
            "order_number",
            "placed_at",
            "total"
        ]
    );
    let customer = &orders.columns[1];
    assert_eq!(customer.declared_type.as_deref(), Some("INTEGER"));
    assert_eq!(customer.nullable, Some(false));
    assert_eq!(customer.ordinal, Some(1));
    let [foreign_key] = customer.constraints.as_slice() else {
        panic!("expected one constraint on Orders.\"Customer ID\": {customer:?}");
    };
    assert_eq!(foreign_key.constraint_type, "foreign_key");
    assert_eq!(
        (
            foreign_key.references.table.as_str(),
            foreign_key.references.column.as_str()
        ),
        ("Customers", "Customer ID")
    );
    assert_eq!(
        orders.columns[5].declared_type.as_deref(),
        Some("DECIMAL(10,2)")
    );
    assert_eq!(orders.columns[5].nullable, Some(true));
    assert!(orders.columns[5].constraints.is_empty());
    // Shipments' inferred relationship is no constraint of the source.
    let shipments = schema
        .tables
        .iter()
        .find(|table| table.name == "Shipments")
        .unwrap();
    assert!(
        shipments
            .columns
            .iter()
            .all(|column| column.constraints.is_empty()),
        "{shipments:?}"
    );

    let model: SemanticModelResponse = client.get(&local::semantic_model_path(&source_id)).json();
    assert_eq!(
        (model.source_id.as_str(), model.revision),
        (source_id.as_str(), 1)
    );
    let order_entity = model
        .entities
        .iter()
        .find(|entity| entity.table == "Orders")
        .unwrap_or_else(|| panic!("no entity of Orders: {model:?}"));
    assert!(!order_entity.measures.is_empty(), "{order_entity:?}");
    assert!(
        order_entity
            .measures
            .iter()
            .any(|measure| measure.agg == "count" && measure.column.is_none()),
        "{order_entity:?}"
    );
    assert_eq!(order_entity.belongs_to, ["Customer"]);
    // The tables of the SQLite fixture have no dimension; the CSV fixture's
    // users have their plan.
    let activity: SemanticModelResponse =
        client.get(&local::semantic_model_path(&activity_id)).json();
    let users = activity
        .entities
        .iter()
        .find(|entity| entity.table == "users")
        .unwrap_or_else(|| panic!("no entity of users: {activity:?}"));
    let plan = users
        .dimensions
        .iter()
        .find(|dimension| dimension.name == "plan")
        .unwrap_or_else(|| panic!("no plan dimension: {users:?}"));
    assert_eq!(
        (plan.column.as_str(), plan.kind.as_str()),
        ("plan", "categorical")
    );
    assert_eq!(
        plan.values.as_deref(),
        Some(&["paid".to_owned(), "free".to_owned()][..])
    );
    let plans: ResolveTermsResponse = resolve(&mut client, &activity_id, "plan", Some(1)).json();
    assert_eq!(plans.matches.len(), 1, "{plans:?}");
    assert_eq!(plans.matches[0].kind, "dimension");
    assert_eq!(plans.matches[0].target.column.as_deref(), Some("plan"));

    let terms: ResolveTermsResponse =
        resolve(&mut client, &source_id, &order_entity.name, None).json();
    assert_eq!(
        (terms.source_id.as_str(), terms.revision),
        (source_id.as_str(), 1)
    );
    let best = terms.matches.first().unwrap();
    assert_eq!(best.kind, "entity");
    assert_eq!(best.target.table, "Orders");
    assert!(best.score > 0.0);
    assert!(terms.matches.len() <= 5, "{terms:?}");
    let one: ResolveTermsResponse = resolve(&mut client, &source_id, "sum_total", Some(1)).json();
    assert_eq!(one.matches.len(), 1, "{one:?}");
    assert_eq!(one.matches[0].kind, "measure");
    assert_eq!(one.matches[0].target.metric.as_deref(), Some("sum_total"));
    let none: ResolveTermsResponse = resolve(&mut client, &source_id, "zzzz qqqq", Some(3)).json();
    assert!(none.matches.is_empty(), "{none:?}");
    for (query, limit) in [("  ", None), ("orders", Some(0))] {
        let refused = resolve(&mut client, &source_id, query, limit).error(400);
        assert_eq!(
            refused.code,
            ErrorCode::InvalidRequest,
            "{query:?} {limit:?}"
        );
    }

    let knowledge: VerifiedKnowledgeResponse = client
        .get(&local::verified_knowledge_path(&source_id))
        .json();
    assert_eq!(
        (knowledge.source_id.as_str(), knowledge.revision),
        (source_id.as_str(), 1)
    );
    assert!(
        knowledge
            .items
            .iter()
            .all(|item| item.status == "declared" && item.decision.is_none()),
        "{knowledge:?}"
    );
    assert!(
        knowledge
            .items
            .iter()
            .any(|item| item.kind == "relationship"
                && item.label == "Orders.Customer ID->Customers.Customer ID"),
        "{knowledge:?}"
    );

    // Reading changed nothing: no event, block, query or artifact, and the
    // source's bytes are the same.
    assert_eq!(workspace_state(&mut client, &workspace_id), state);
    assert_eq!(contents(&[&shop, &csv_dir()]), before);
}

#[test]
fn a_source_without_discovery_and_an_unknown_source_are_refused_with_their_codes() {
    let dir = scratch("undiscovered-and-unknown");
    let daemon = Daemon::start(&dir.join("state"));
    let mut client = daemon.client();
    let workspace_id = create_workspace(&mut client, "sales");
    let source_id = register(
        &mut client,
        &workspace_id,
        "shop",
        "sqlite",
        &core_fixture("sample.db"),
    );
    let state = workspace_state(&mut client, &workspace_id);

    let reads = |client: &mut Client, source_id: &str| -> Vec<Reply> {
        vec![
            client.get(&local::source_schema_path(source_id)),
            client.get(&local::semantic_model_path(source_id)),
            resolve(client, source_id, "orders", None),
            client.get(&local::verified_knowledge_path(source_id)),
        ]
    };
    for reply in reads(&mut client, &source_id) {
        let refused = reply.error(409);
        assert_eq!(refused.code, ErrorCode::SourceNotDiscovered, "{refused:?}");
        assert!(refused.message.contains("shop"), "{refused:?}");
    }
    // Validation needs the source, not its discovery.
    let validated: ValidateStatementResponse = validate(&mut client, &source_id, "SELECT 1").json();
    assert!(validated.read_only, "{validated:?}");

    let unknown = SourceId::mint().unwrap().as_str().to_owned();
    for id in [unknown.as_str(), "src_nope", &workspace_id] {
        let mut replies = reads(&mut client, id);
        replies.push(validate(&mut client, id, "SELECT 1"));
        for reply in replies {
            let refused = reply.error(404);
            assert_eq!(refused.code, ErrorCode::UnknownSource, "{id}: {refused:?}");
        }
    }

    // A removed source is unknown, and its discovery went with it.
    discover(&mut client, &source_id);
    let schema: SourceSchemaResponse = client.get(&local::source_schema_path(&source_id)).json();
    assert!(!schema.tables.is_empty());
    client
        .post(
            &local::remove_source_path(&source_id),
            Some("remove-shop"),
            "",
        )
        .json::<serde_json::Value>();
    let refused = client
        .get(&local::source_schema_path(&source_id))
        .error(404);
    assert_eq!(refused.code, ErrorCode::UnknownSource);

    // Two events since: the discovery and the removal, none of the reads.
    let snapshot: Snapshot = client.get(&local::snapshot_path(&workspace_id)).json();
    let before: serde_json::Value = serde_json::from_str(&state).unwrap();
    assert_eq!(snapshot.seq, before["seq"].as_u64().unwrap() + 2);
}

#[test]
fn validation_routes_a_read_and_refuses_every_write_without_running_anything() {
    let dir = scratch("validation");
    let shop = core_fixture("sample.db");
    let activity = csv_dir();
    let before = contents(&[&shop, &activity]);
    let daemon = Daemon::start(&dir.join("state"));
    let mut client = daemon.client();
    let workspace_id = create_workspace(&mut client, "sales");
    let shop_id = register(&mut client, &workspace_id, "shop", "sqlite", &shop);
    let activity_id = register(&mut client, &workspace_id, "activity", "csv", &activity);
    let state = workspace_state(&mut client, &workspace_id);

    let read: ValidateStatementResponse = validate(
        &mut client,
        &shop_id,
        "SELECT region, count(*) FROM Orders GROUP BY region",
    )
    .json();
    assert_eq!(read.source_id, shop_id);
    assert_eq!(read.route.engine, "sqlite");
    assert_eq!(read.route.sources, ["shop"]);
    assert!(!read.route.reason.is_empty(), "{read:?}");
    assert!(read.read_only);
    assert_eq!(read.refusal, None);

    for statement in WRITES.iter().copied().chain(["SELECT 1; SELECT 2"]) {
        let refused: ValidateStatementResponse = validate(&mut client, &shop_id, statement).json();
        assert!(!refused.read_only, "{statement}: {refused:?}");
        assert_eq!(refused.route.engine, "sqlite", "{statement}");
        let refusal = refused
            .refusal
            .unwrap_or_else(|| panic!("{statement} was not refused"));
        assert_eq!(
            refusal.code,
            ErrorCode::ReadOnly,
            "{statement}: {refusal:?}"
        );
        assert!(!refusal.message.is_empty());
    }
    let broken: ValidateStatementResponse =
        validate(&mut client, &shop_id, "SELEC region FROM Orders").json();
    assert!(!broken.read_only);
    assert_eq!(broken.refusal.unwrap().code, ErrorCode::QueryFailed);

    // A directory of CSV files routes to embedded DuckDB, once per source.
    let csv: ValidateStatementResponse =
        validate(&mut client, &activity_id, "SELECT * FROM users").json();
    assert_eq!(csv.route.engine, "duckdb");
    assert_eq!(csv.route.sources, ["activity"]);
    assert!(csv.read_only, "{csv:?}");
    for statement in ["DROP TABLE users", "DELETE FROM payments"] {
        let refused: ValidateStatementResponse =
            validate(&mut client, &activity_id, statement).json();
        assert!(!refused.read_only, "{statement}: {refused:?}");
        assert_eq!(
            refused.refusal.unwrap().code,
            ErrorCode::ReadOnly,
            "{statement}"
        );
    }

    let empty = validate(&mut client, &shop_id, " ").error(400);
    assert_eq!(empty.code, ErrorCode::InvalidRequest);
    let malformed = client
        .post(
            &local::validate_statement_path(&shop_id),
            None,
            "{\"statement\": 1}",
        )
        .error(400);
    assert_eq!(malformed.code, ErrorCode::InvalidRequest);

    assert_eq!(workspace_state(&mut client, &workspace_id), state);
    assert_eq!(contents(&[&shop, &activity]), before);
    // The daemon logged no statement it validated.
    let stopped = daemon.stop();
    for statement in WRITES {
        assert!(!stopped.stderr.contains(statement), "{}", stopped.stderr);
        assert!(!stopped.stdout.contains(statement), "{}", stopped.stdout);
    }
}

#[test]
fn verified_knowledge_holds_the_declared_and_approved_items_and_nothing_else() {
    let dir = scratch("verified-knowledge");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut client = daemon.client();
    let workspace_id = create_workspace(&mut client, "sales");
    let source_id = register(
        &mut client,
        &workspace_id,
        "shop",
        "sqlite",
        &core_fixture("sample.db"),
    );
    discover(&mut client, &source_id);

    // Two decisions through the graph's single approval path, on the
    // daemon's own graph file: one accepted, one rejected.
    let graph_path = state_dir
        .join(GRAPHS_DIR)
        .join(format!("{source_id}.sqlite3"));
    let mut graph = GraphStore::open_existing(&graph_path).unwrap();
    let accepted = "OrderItems.sku->Products.sku";
    let rejected = "Orders.Customer ID->Customers.Customer ID";
    graph
        .decide(accepted, Verdict::Accepted, "cli", SystemTime::now())
        .unwrap();
    graph
        .decide(rejected, Verdict::Rejected, "cli", SystemTime::now())
        .unwrap();
    drop(graph);

    // The graph still holds an item of another status: the inferred
    // relationship of Shipments, and the inferred entities of the model.
    let shown: ShowSourceResponse = client.get(&local::source_path(&source_id)).json();
    let statuses: Vec<(&str, &str)> = shown
        .graph
        .as_ref()
        .unwrap()
        .relationships
        .iter()
        .map(|relationship| (relationship.key.as_str(), relationship.status.as_str()))
        .collect();
    let inferred = "Shipments.order_id->Orders.id";
    assert!(statuses.contains(&(inferred, "inferred")), "{statuses:?}");
    assert!(statuses.contains(&(accepted, "approved")), "{statuses:?}");
    assert!(statuses.contains(&(rejected, "approved")), "{statuses:?}");
    assert!(
        statuses.contains(&("OrderItems.order_id->Orders.id", "declared")),
        "{statuses:?}"
    );
    let model: SemanticModelResponse = client.get(&local::semantic_model_path(&source_id)).json();
    assert!(!model.entities.is_empty());

    let knowledge: VerifiedKnowledgeResponse = client
        .get(&local::verified_knowledge_path(&source_id))
        .json();
    for item in &knowledge.items {
        assert!(
            item.status == "declared" || item.status == "approved",
            "{item:?}"
        );
        assert_eq!(
            item.decision.is_some(),
            item.status == "approved",
            "{item:?}"
        );
        assert_eq!(
            item.decided_by.is_some(),
            item.status == "approved",
            "{item:?}"
        );
        assert_eq!(
            item.decided_at.is_some(),
            item.status == "approved",
            "{item:?}"
        );
        assert!(
            !matches!(item.kind.as_str(), "entity" | "dimension" | "measure"),
            "{item:?}"
        );
    }
    let item = |label: &str| {
        knowledge
            .items
            .iter()
            .find(|item| item.label == label)
            .unwrap_or_else(|| panic!("no item {label}: {knowledge:?}"))
    };
    let approved = item(accepted);
    assert_eq!(
        (
            approved.kind.as_str(),
            approved.status.as_str(),
            approved.decision.as_deref(),
            approved.decided_by.as_deref()
        ),
        ("relationship", "approved", Some("accepted"), Some("cli"))
    );
    assert_eq!(approved.confidence, Some(100));
    let refused = item(rejected);
    assert_eq!(
        (refused.status.as_str(), refused.decision.as_deref()),
        ("approved", Some("rejected"))
    );
    let declared = item("OrderItems.order_id->Orders.id");
    assert_eq!(
        (declared.status.as_str(), declared.decision.as_deref()),
        ("declared", None)
    );
    assert!(
        knowledge.items.iter().all(|item| item.label != inferred),
        "{knowledge:?}"
    );
    assert!(
        knowledge.items.iter().any(|item| item.kind == "source"),
        "{knowledge:?}"
    );
}

#[test]
fn the_reads_are_served_on_the_remote_listener_to_an_enrolled_device_only() {
    let dir = scratch("remote-reads");
    let state_dir = dir.join("state");
    let remote = RemoteDaemon::start_with(&state_dir, |_| {});
    let mut client = remote.daemon.client();
    let workspace_id = create_workspace(&mut client, "sales");
    let source_id = register(
        &mut client,
        &workspace_id,
        "shop",
        "sqlite",
        &core_fixture("sample.db"),
    );
    discover(&mut client, &source_id);
    let state = workspace_state(&mut client, &workspace_id);
    let local_schema: SourceSchemaResponse =
        client.get(&local::source_schema_path(&source_id)).json();

    let device = remote.enrolled("laptop");
    let mut as_device = remote.connect(Some(&device.authorization()));
    let schema: SourceSchemaResponse = as_device.get(&local::source_schema_path(&source_id)).json();
    assert_eq!(schema, local_schema);
    let knowledge: VerifiedKnowledgeResponse = as_device
        .get(&local::verified_knowledge_path(&source_id))
        .json();
    assert!(!knowledge.items.is_empty());
    let read: ValidateStatementResponse = as_device
        .post(
            &local::validate_statement_path(&source_id),
            None,
            &json!({ "sql": "SELECT * FROM Orders" }).to_string(),
        )
        .json();
    assert!(read.read_only, "{read:?}");
    let write: ValidateStatementResponse = as_device
        .post(
            &local::validate_statement_path(&source_id),
            None,
            &json!({ "sql": WRITES[2] }).to_string(),
        )
        .json();
    assert_eq!(write.refusal.unwrap().code, ErrorCode::ReadOnly);

    // Without a credential, or with the local token, the remote listener
    // answers nothing of the source; nor does the local one without a token.
    let local_token = bearer(remote.daemon.token());
    for authorization in [None, Some(local_token.as_str())] {
        let mut stranger = TlsClient::connect(remote.address, &remote.fingerprint, authorization);
        let refused = stranger
            .get(&local::source_schema_path(&source_id))
            .error(401);
        assert_eq!(refused.code, ErrorCode::Unauthenticated);
        assert!(!refused.message.contains("Orders"), "{refused:?}");
        let refused = stranger
            .post(
                &local::validate_statement_path(&source_id),
                None,
                &json!({ "sql": "SELECT 1" }).to_string(),
            )
            .error(401);
        assert_eq!(refused.code, ErrorCode::Unauthenticated);
    }
    let mut tokenless = Client::connect(remote.daemon.address(), None);
    let refused = tokenless
        .get(&local::semantic_model_path(&source_id))
        .error(401);
    assert_eq!(refused.code, ErrorCode::Unauthenticated);
    let events = local::events_path(&workspace_id);
    assert_eq!(tokenless.upgrade(&events).status, 401);
    assert_eq!(remote.handshake(&events, None).status, 401);

    // The reads recorded no event: both listeners' streams replay exactly
    // the events up to the discovery, the last one.
    assert_eq!(workspace_state(&mut client, &workspace_id), state);
    assert_eq!(
        websocket_handshake(remote.daemon.address(), &events, Some(&local_token)).status,
        101
    );
    assert_eq!(
        remote
            .handshake(&events, Some(&device.authorization()))
            .status,
        101
    );
    let (mut remote_follower, subscribed) = remote.follow(&device, &workspace_id, 0);
    let (mut local_follower, local_subscribed) = Follower::local(&remote.daemon, &workspace_id, 0);
    assert_eq!(subscribed.latest_seq, local_subscribed.latest_seq);
    let mut last = None;
    for _ in 0..subscribed.latest_seq {
        let event = remote_follower.event();
        assert_eq!(local_follower.event(), event);
        last = Some(event.event_type);
    }
    assert_eq!(last, Some(EventType::SourceDiscovered));

    let readiness = remote.daemon.readiness().to_owned();
    let stopped = remote.daemon.stop();
    assert!(stopped.stdout.contains(&readiness), "{}", stopped.stdout);
    assert!(!stopped.stderr.contains(&device.secret));
}
