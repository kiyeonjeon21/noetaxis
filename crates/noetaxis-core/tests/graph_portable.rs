//! The portable form of a graph: an export, an import into an empty graph
//! file and a second export give the same bytes and the same graph, an
//! import into a graph that holds anything is refused, and a refused or
//! failing import leaves the graph as it was.
//!
//! The graph under test holds an imported `.datactx` folder (with verdicts
//! and a glossary), a second revision with conflicts, a second decision on one
//! key and ingested items.
//! Every graph file lives under `CARGO_TARGET_TMPDIR`.

#![cfg(feature = "graph-store")]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use noetaxis_core::graph::datactx::{DatactxTexts, build_import, parse_files};
use noetaxis_core::graph::portable::{self, PortableGraph};
use noetaxis_core::graph::store::GraphStore;
use noetaxis_core::graph::{
    Conflict, ConflictCandidate, ConflictReason, DecisionRecord, Edge, EdgeKind, GraphView,
    IngestItem, Node, NodeId, NodeKind, Revision, Status,
};
use noetaxis_core::intelligence::Verdict;
use noetaxis_core::{Error, SchemaId, SourceId};
use serde_json::{Value, json};

const SCHEMA_AT: u64 = 1_797_410_284_216;
const RELATIONSHIPS_AT: u64 = 1_797_410_284_300;
const MODEL_AT: u64 = 1_797_410_284_354;
const GLOSSARY_AT: u64 = 1_797_410_290_000;

const ACCEPTED: &str = "orders.user_id->users.id";
const REJECTED: &str = "orders.amount->users.id";
const UNDECIDED: &str = "refunds.order_id->orders.id";

/// An empty scratch directory named `name`, cleared of any previous run.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("noetaxis-core-graph-portable")
        .join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn at(millis: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(millis)
}

fn source() -> SourceId {
    SourceId::new("shop")
}

fn schema() -> SchemaId {
    SchemaId::new(source(), "main")
}

fn relationship_id(key: &str) -> NodeId {
    let (from, to) = key.split_once("->").unwrap();
    let (from_table, from_column) = from.split_once('.').unwrap();
    let (to_table, to_column) = to.split_once('.').unwrap();
    NodeId::relationship(
        &schema().table(from_table).column(from_column),
        &schema().table(to_table).column(to_column),
    )
}

fn column(name: &str, kind: &str, distinct: u64, avg: Option<f64>) -> Value {
    let numeric = kind == "numeric";
    json!({
        "name": name,
        "type": if numeric { "DOUBLE" } else { "VARCHAR" },
        "kind": kind,
        "nullCount": 1,
        "nullPercent": 100.0 / 3.0,
        "distinctCount": distinct,
        "min": if numeric { json!(0.1) } else { Value::Null },
        "max": if numeric { json!(0.1 + 0.2) } else { Value::Null },
        "avg": avg,
        "topValues": if numeric { json!([]) } else { json!([{"value": "ann", "count": 2}]) },
    })
}

fn table(name: &str, rows: u64, columns: Vec<Value>) -> Value {
    json!({"tableName": name, "rowCount": rows, "columnCount": columns.len(), "columns": columns})
}

fn relationship(from: (&str, &str), to: (&str, &str), confidence: u32) -> Value {
    json!({
        "from": {"table": from.0, "column": from.1},
        "to": {"table": to.0, "column": to.1},
        "confidence": confidence,
        "cardinality": "many-to-one",
        "signals": {"valueOverlap": 0.97, "nameSimilarity": 2.0 / 3.0, "typeMatch": 1,
                    "cardinalityShape": 0.85}
    })
}

fn entity(name: &str, table: &str, belongs_to: &[&str], has_many: &[&str]) -> Value {
    json!({
        "name": name,
        "table": table,
        "synonyms": [table],
        "dimensions": [],
        "measures": [{"name": format!("{table}_count"), "agg": "count", "grain": table}],
        "belongsTo": belongs_to,
        "hasMany": has_many,
        "hasOne": [],
    })
}

/// The texts of a `.datactx` folder with three tables, two inferred
/// relationships, a verdict accepting one of them and one rejecting a
/// relationship relationships.json no longer lists, and a glossary.
fn folder() -> [String; 5] {
    let schema = json!({
        "generatedAt": SCHEMA_AT,
        "tables": [
            table("users", 3, vec![column("id", "numeric", 3, Some(2.0)),
                                   column("name", "text", 2, None)]),
            table("orders", 4, vec![column("id", "numeric", 4, Some(2.5)),
                                    column("user_id", "numeric", 3, Some(1.0 / 3.0)),
                                    column("amount", "numeric", 4, Some(9.125))]),
            table("refunds", 2, vec![column("id", "numeric", 2, Some(1.5)),
                                     column("order_id", "numeric", 2, Some(2.0))]),
        ]
    });
    let relationships = json!({
        "generatedAt": RELATIONSHIPS_AT,
        "relationships": [
            relationship(("orders", "user_id"), ("users", "id"), 92),
            relationship(("refunds", "order_id"), ("orders", "id"), 85),
        ]
    });
    let mut orders = entity("Orders", "orders", &["Users"], &["Refunds"]);
    orders["measures"].as_array_mut().unwrap().push(
        json!({"name": "orders_sum_amount", "agg": "sum", "column": "amount", "grain": "orders"}),
    );
    let model = json!({
        "generatedAt": MODEL_AT,
        "entities": [
            entity("Users", "users", &[], &["Orders"]),
            orders,
            entity("Refunds", "refunds", &["Orders"], &[]),
        ]
    });
    let verdicts = json!({"verdicts": {ACCEPTED: "accepted", REJECTED: "rejected"}});
    let glossary = json!({
        "generatedAt": GLOSSARY_AT,
        "entries": [
            {"term": "Revenue", "definition": "Money in", "synonyms": ["sales"],
             "mapsTo": {"table": "orders", "column": "amount"}, "confidence": 0.7,
             "source": "finance-glossary.md"},
            {"term": "Customer", "definition": "Who buys", "confidence": 0.55}
        ]
    });
    [schema, relationships, model, verdicts, glossary].map(|value| value.to_string())
}

/// A graph file at `path` holding two revisions (an imported `.datactx`
/// folder, then a run with conflicts on both decided relationships), three
/// decisions (the two imported verdicts and a later rejection of the
/// accepted key), two glossary terms and an ingested node and edge.
fn rich_graph(path: &Path) -> GraphStore {
    let [schema_text, relationships, model, verdicts, glossary] = folder();
    let files = parse_files(&DatactxTexts {
        schema: &schema_text,
        relationships: &relationships,
        semantic_model: &model,
        verdicts: Some(&verdicts),
        glossary: Some(&glossary),
    })
    .unwrap();
    let import = build_import(&source(), &files).unwrap();
    let mut store = GraphStore::create_or_open(path).unwrap();
    store.import_datactx(&import).unwrap();

    // A second run: the same content without the undecided relationship,
    // finding conflicts for both decided relationships.
    let mut snapshot = import.snapshot.clone();
    snapshot.observed_at = at(SCHEMA_AT + 60_000);
    let undecided = relationship_id(UNDECIDED);
    snapshot.nodes.retain(|node| node.id != undecided);
    snapshot.edges.retain(|edge| edge.from != undecided);
    snapshot.conflict_candidates = vec![
        ConflictCandidate {
            relationship: relationship_id(ACCEPTED),
            key: ACCEPTED.to_owned(),
            reason: ConflictReason::OverlapBelowFloor { overlap: 0.1 + 0.2 },
        },
        ConflictCandidate {
            relationship: relationship_id(REJECTED),
            key: REJECTED.to_owned(),
            reason: ConflictReason::EndpointMissing,
        },
    ];
    let outcome = store.record_run(&snapshot).unwrap();
    assert_eq!(outcome.conflicts.len(), 2);

    store
        .decide(ACCEPTED, Verdict::Rejected, "cli", at(SCHEMA_AT + 120_000))
        .unwrap();

    let note = NodeId::observation(&schema().table("orders"), Some("amount"), "note");
    let amount = NodeId::column(&schema().table("orders").column("amount"));
    store
        .ingest(&[
            IngestItem::Node(
                Node::new(note.clone(), Status::Observed)
                    .with_confidence(1.0 / 3.0)
                    .with_properties(json!({"note": "refunds are negative", "ratio": 0.1 + 0.2})),
            ),
            IngestItem::Edge(
                Edge::new(EdgeKind::About, note, amount, Status::Observed)
                    .with_properties(json!({"weight": 2.0 / 3.0})),
            ),
        ])
        .unwrap();
    store
}

/// Everything a reader of the graph sees.
#[derive(Debug, PartialEq)]
struct State {
    source: Option<SourceId>,
    schema_version: u32,
    revisions: Vec<Revision>,
    contents: Vec<(Vec<Node>, Vec<Edge>)>,
    decisions: Vec<DecisionRecord>,
    conflicts: Vec<Conflict>,
    view: GraphView,
}

fn state(store: &GraphStore) -> State {
    let revisions = store.revisions().unwrap();
    State {
        source: store.source().unwrap(),
        schema_version: store.schema_version().unwrap(),
        contents: revisions
            .iter()
            .map(|revision| {
                (
                    store.nodes_at(revision.number).unwrap(),
                    store.edges_at(revision.number).unwrap(),
                )
            })
            .collect(),
        revisions,
        decisions: store.decisions().unwrap(),
        conflicts: store.conflicts().unwrap(),
        view: store.view().unwrap(),
    }
}

/// Every row count of the graph file, by table.
fn row_counts(path: &Path) -> Vec<(&'static str, i64)> {
    let db = rusqlite::Connection::open(path).unwrap();
    [
        "meta",
        "revisions",
        "nodes",
        "edges",
        "decisions",
        "conflicts",
        "items",
    ]
    .into_iter()
    .map(|table| {
        let count = db
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        (table, count)
    })
    .collect()
}

fn empty_counts() -> Vec<(&'static str, i64)> {
    [
        "meta",
        "revisions",
        "nodes",
        "edges",
        "decisions",
        "conflicts",
        "items",
    ]
    .into_iter()
    .map(|table| (table, 0))
    .collect()
}

/// How many rows hold status approved in the nodes, edges, items and
/// decisions tables.
fn approved_rows(path: &Path) -> [i64; 4] {
    let db = rusqlite::Connection::open(path).unwrap();
    ["nodes", "edges", "items", "decisions"].map(|table| {
        db.query_row(
            &format!("SELECT COUNT(*) FROM {table} WHERE status = 'approved'"),
            [],
            |row| row.get(0),
        )
        .unwrap()
    })
}

#[test]
fn a_graph_round_trips_through_its_portable_form() {
    let dir = scratch("round-trip");
    let original = rich_graph(&dir.join("original.db"));
    let exported = original.export_portable().unwrap();
    let text = portable::to_json(&exported).unwrap();

    // The document holds everything the graph holds.
    assert_eq!(exported.source, Some(source()));
    assert_eq!(exported.revisions.len(), 2);
    assert_eq!(exported.revisions[1].conflicts.len(), 2);
    assert_eq!(
        exported
            .decisions
            .iter()
            .map(|decision| (
                decision.record.key.as_str(),
                decision.record.decision.verdict,
                decision.record.decision.recorded_by.as_str()
            ))
            .collect::<Vec<_>>(),
        [
            (REJECTED, Verdict::Rejected, "import:verdicts.json"),
            (ACCEPTED, Verdict::Accepted, "import:verdicts.json"),
            (ACCEPTED, Verdict::Rejected, "cli"),
        ]
    );
    assert_eq!(exported.decisions[0].record.decision.facts, None);
    assert!(exported.decisions[1].record.decision.facts.is_some());
    assert_eq!(exported.items.len(), 4);
    let document: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(document["format"], json!("noetaxis-graph"));
    assert_eq!(document["formatVersion"], json!(1));
    assert_eq!(document["graphSchemaVersion"], json!(3));
    assert_eq!(
        document["revisions"][0]["nodes"][0]["properties"]["importedFrom"],
        json!({"file": "schema.json", "generatedAt": SCHEMA_AT})
    );
    assert_eq!(
        document["decisions"][0]["node"]["properties"]["importedFrom"],
        json!({"file": "verdicts.json", "generatedAt": null})
    );
    assert_eq!(
        document["items"][0]["properties"]["importedFrom"],
        json!({"file": "glossary.json", "generatedAt": GLOSSARY_AT})
    );
    assert_eq!(document["items"][0]["status"], json!("generated"));
    assert_eq!(document["items"][3]["element"], json!("edge"));
    assert!(
        text.contains("{\n      \"element\": \"edge\",\n      \"id\": "),
        "{text}"
    );

    // Imported into an empty graph file, then exported again: the same
    // bytes and the same graph, also after the file is reopened.
    let path = dir.join("copy.db");
    let mut copy = GraphStore::create_or_open(&path).unwrap();
    copy.import_portable(&portable::parse(&text).unwrap())
        .unwrap();
    assert_eq!(
        portable::to_json(&copy.export_portable().unwrap()).unwrap(),
        text
    );
    assert_eq!(state(&copy), state(&original));
    assert_eq!(copy.verdicts().unwrap(), original.verdicts().unwrap());
    drop(copy);
    let reopened = GraphStore::open_existing(&path).unwrap();
    assert_eq!(state(&reopened), state(&original));
    assert_eq!(
        portable::to_json(&reopened.export_portable().unwrap()).unwrap(),
        text
    );

    // Approved only in the decisions table, as in the original.
    assert_eq!(approved_rows(&path), [0, 0, 0, 3]);
    assert_eq!(approved_rows(&dir.join("original.db")), [0, 0, 0, 3]);
    let view = reopened.view().unwrap();
    let accepted = view.node(&relationship_id(ACCEPTED)).unwrap();
    assert_eq!(accepted.status, Status::Approved);
    assert_eq!(
        accepted.decision.as_ref().map(|decision| decision.verdict),
        Some(Verdict::Rejected)
    );
    assert!(view.is_stale(&relationship_id(ACCEPTED)));
    assert!(
        view.nodes
            .iter()
            .filter(|node| node.kind == NodeKind::GlossaryTerm)
            .all(|node| node.status == Status::Generated)
    );
}

#[test]
fn an_empty_graph_round_trips() {
    let dir = scratch("empty");
    let original = GraphStore::create_or_open(dir.join("original.db")).unwrap();
    let exported = original.export_portable().unwrap();
    assert_eq!(exported, PortableGraph::default());
    let mut copy = GraphStore::create_or_open(dir.join("copy.db")).unwrap();
    copy.import_portable(&exported).unwrap();
    assert_eq!(state(&copy), state(&original));
    assert_eq!(row_counts(&dir.join("copy.db")), empty_counts());
}

#[test]
fn an_import_into_a_graph_that_holds_anything_is_refused_unchanged() {
    let dir = scratch("non-empty");
    let document = rich_graph(&dir.join("source.db"))
        .export_portable()
        .unwrap();

    // A graph with revisions and decisions.
    let path = dir.join("target.db");
    let mut target = rich_graph(&path);
    let before = state(&target);
    let rows = row_counts(&path);
    let error = target.import_portable(&document).unwrap_err();
    assert!(matches!(error, Error::GraphStore { .. }), "{error:?}");
    let message = error.to_string();
    assert!(
        message.contains(
            "the graph is not empty: it holds source \"shop\", 2 revisions, 3 decisions and 4 items"
        ),
        "{message}"
    );
    assert!(message.contains("never merged"), "{message}");
    assert_eq!(state(&target), before);
    assert_eq!(row_counts(&path), rows);

    // A graph holding only an ingested item, bound to no source.
    let path = dir.join("items.db");
    let mut target = GraphStore::create_or_open(&path).unwrap();
    let note = NodeId::observation(&schema().table("orders"), None, "note");
    target
        .ingest(&[IngestItem::Node(Node::new(note, Status::Observed))])
        .unwrap();
    let rows = row_counts(&path);
    let error = target.import_portable(&document).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("no source, 0 revisions, 0 decisions and 1 items"),
        "{error}"
    );
    assert_eq!(row_counts(&path), rows);
}

#[test]
fn a_document_claiming_approved_outside_the_decision_history_is_refused() {
    let dir = scratch("approved");
    let text = portable::to_json(
        &rich_graph(&dir.join("source.db"))
            .export_portable()
            .unwrap(),
    )
    .unwrap();

    // As text: refused by the parser with its JSON path.
    let mut document: Value = serde_json::from_str(&text).unwrap();
    document["revisions"][0]["nodes"][1]["status"] = json!("approved");
    let error = portable::parse(&document.to_string()).unwrap_err();
    assert!(
        matches!(&error, Error::Config { field, message }
            if field == "$.revisions[0].nodes[1].status" && message.contains("approved")),
        "{error:?}"
    );

    // As a typed graph: refused by the store before anything is written.
    let path = dir.join("target.db");
    let mut target = GraphStore::create_or_open(&path).unwrap();
    for claim in 0..3 {
        let mut graph = portable::parse(&text).unwrap();
        match claim {
            0 => graph.revisions[1].nodes[2].status = Status::Approved,
            1 => graph.revisions[0].edges[0].status = Status::Approved,
            _ => match &mut graph.items[0] {
                IngestItem::Node(node) => node.status = Status::Approved,
                IngestItem::Edge(edge) => edge.status = Status::Approved,
            },
        }
        let error = target.import_portable(&graph).unwrap_err();
        assert!(matches!(error, Error::Config { .. }), "{error:?}");
        assert!(error.to_string().contains("approved"), "{error}");
        assert_eq!(target.source().unwrap(), None);
        assert_eq!(row_counts(&path), empty_counts());
    }
}

#[test]
fn a_failing_write_leaves_the_graph_empty() {
    let dir = scratch("failing-write");
    let mut graph = rich_graph(&dir.join("source.db"))
        .export_portable()
        .unwrap();
    // A node twice in the last revision: the source, the first revision and
    // part of the second are written before the write fails.
    let duplicate = graph.revisions[1].nodes[3].clone();
    graph.revisions[1].nodes.push(duplicate.clone());

    let path = dir.join("target.db");
    let mut target = GraphStore::create_or_open(&path).unwrap();
    let error = target.import_portable(&graph).unwrap_err();
    assert!(matches!(error, Error::GraphStore { .. }), "{error:?}");
    assert!(
        error
            .to_string()
            .contains(&format!("cannot write node {}", duplicate.id)),
        "{error}"
    );
    assert_eq!(target.source().unwrap(), None);
    assert!(target.revisions().unwrap().is_empty());
    assert!(target.decisions().unwrap().is_empty());
    assert_eq!(row_counts(&path), empty_counts());
    drop(target);

    // The empty graph still takes the document once it is valid.
    graph.revisions[1].nodes.pop();
    let mut target = GraphStore::open_existing(&path).unwrap();
    target.import_portable(&graph).unwrap();
    assert_eq!(target.export_portable().unwrap(), graph);
}
