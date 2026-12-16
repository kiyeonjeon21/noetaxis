//! The import of a `.datactx` folder into a graph file: the status of each
//! kind, verdicts recorded as decisions through the single approval path,
//! glossary terms generated, one transaction, and approval claims refused.
//!
//! The folder's files are written here as JSON text in the shape the oracle's
//! `inspect` writes for `evals/dataset-hard`, with `inv_staging.acct_id->acct.id`
//! missing from relationships.json as `inspect` drops a rejected relationship;
//! the glossary is the committed `evals/glossary-hard.json`, read as it is.
//! Every graph file lives under `CARGO_TARGET_TMPDIR`.

#![cfg(feature = "graph-store")]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use noetaxis_core::graph::datactx::{
    self, DatactxImport, DatactxTexts, GLOSSARY, RELATIONSHIPS, SEMANTIC_MODEL, build_import,
    parse_files,
};
use noetaxis_core::graph::store::GraphStore;
use noetaxis_core::graph::{
    Conflict, DecisionRecord, GraphView, Node, NodeId, NodeKind, Revision, Status,
};
use noetaxis_core::intelligence::Verdict;
use noetaxis_core::{Error, SchemaId, SourceId};
use serde_json::{Value, json};

const GLOSSARY_HARD: &str = include_str!("../../../evals/glossary-hard.json");

const SCHEMA_AT: u64 = 1_797_410_284_216;
const RELATIONSHIPS_AT: u64 = 1_797_410_284_300;
const MODEL_AT: u64 = 1_797_410_284_354;

const ACCEPTED: &str = "inv.acct_id->acct.id";
const REJECTED: &str = "inv_staging.acct_id->acct.id";
const UNDECIDED: &str = "acct.cust_id->cust_master.id";

/// An empty scratch directory named `name`, cleared of any previous run.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("noetaxis-core-graph-datactx")
        .join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn source() -> SourceId {
    SourceId::new("dataset-hard")
}

fn column(name: &str, kind: &str, distinct: u64) -> Value {
    let numeric = kind == "numeric";
    json!({
        "name": name,
        "type": if numeric { "BIGINT" } else { "VARCHAR" },
        "kind": kind,
        "nullCount": 0,
        "nullPercent": 0,
        "distinctCount": distinct,
        "min": if numeric { json!(1) } else { Value::Null },
        "max": if numeric { json!(distinct) } else { Value::Null },
        "avg": if numeric { json!(2.5) } else { Value::Null },
        "topValues": if numeric { json!([]) } else { json!([{"value": "paid", "count": 3}]) },
    })
}

fn table(name: &str, rows: u64, columns: Vec<Value>) -> Value {
    json!({
        "tableName": name,
        "rowCount": rows,
        "columnCount": columns.len(),
        "generatedAt": SCHEMA_AT,
        "columns": columns,
    })
}

fn schema_json() -> Value {
    json!({
        "generatedAt": SCHEMA_AT,
        "tables": [
            table("acct", 4, vec![column("id", "numeric", 4), column("cust_id", "numeric", 3)]),
            table("cust_master", 3, vec![column("id", "numeric", 3), column("is_active", "boolean", 2)]),
            table("inv", 6, vec![
                column("id", "numeric", 6),
                column("acct_id", "numeric", 4),
                column("net_amt", "numeric", 6),
                column("status", "text", 3),
            ]),
            table("inv_staging", 2, vec![column("id", "numeric", 2), column("acct_id", "numeric", 2)]),
        ]
    })
}

fn relationship(from: (&str, &str), to: (&str, &str), confidence: u32) -> Value {
    json!({
        "from": {"table": from.0, "column": from.1},
        "to": {"table": to.0, "column": to.1},
        "confidence": confidence,
        "cardinality": "many-to-one",
        "signals": {"valueOverlap": 1, "nameSimilarity": 0.7, "typeMatch": 1, "cardinalityShape": 1}
    })
}

fn relationships_json() -> Value {
    json!({
        "generatedAt": RELATIONSHIPS_AT,
        "relationships": [
            relationship(("inv", "acct_id"), ("acct", "id"), 92),
            relationship(("acct", "cust_id"), ("cust_master", "id"), 88),
        ]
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

fn model_json() -> Value {
    let mut inv = entity("Inv", "inv", &["Acct"], &[]);
    inv["dimensions"] = json!([
        {"name": "status", "column": "status", "kind": "categorical", "values": ["paid"]}
    ]);
    inv["measures"].as_array_mut().unwrap().push(
        json!({"name": "inv_sum_net_amt", "agg": "sum", "column": "net_amt", "grain": "inv"}),
    );
    json!({
        "generatedAt": MODEL_AT,
        "entities": [
            entity("Acct", "acct", &["CustMaster"], &["Inv"]),
            entity("CustMaster", "cust_master", &[], &["Acct"]),
            inv,
            entity("InvStaging", "inv_staging", &[], &[]),
        ]
    })
}

fn verdicts_json() -> Value {
    json!({"verdicts": {ACCEPTED: "accepted", REJECTED: "rejected"}})
}

/// The files of a folder: schema.json, relationships.json and
/// semantic-model.json, and the optional verdicts.json and glossary.json.
struct Folder {
    schema: String,
    relationships: String,
    model: String,
    verdicts: Option<String>,
    glossary: Option<String>,
}

impl Folder {
    fn new(verdicts: Option<Value>, glossary: Option<&str>) -> Self {
        Self {
            schema: schema_json().to_string(),
            relationships: relationships_json().to_string(),
            model: model_json().to_string(),
            verdicts: verdicts.map(|value| value.to_string()),
            glossary: glossary.map(str::to_owned),
        }
    }

    fn texts(&self) -> DatactxTexts<'_> {
        DatactxTexts {
            schema: &self.schema,
            relationships: &self.relationships,
            semantic_model: &self.model,
            verdicts: self.verdicts.as_deref(),
            glossary: self.glossary.as_deref(),
        }
    }

    fn import(&self, source: &SourceId) -> DatactxImport {
        build_import(source, &parse_files(&self.texts()).unwrap()).unwrap()
    }
}

/// The node id of the relationship of `key` in the schema `main`.
fn relationship_id(key: &str) -> NodeId {
    let schema = SchemaId::new(source(), "main");
    let (from, to) = key.split_once("->").unwrap();
    let (from_table, from_column) = from.split_once('.').unwrap();
    let (to_table, to_column) = to.split_once('.').unwrap();
    NodeId::relationship(
        &schema.table(from_table).column(from_column),
        &schema.table(to_table).column(to_column),
    )
}

/// How many rows of the graph file hold status approved, per table, as
/// `graph_store.rs` counts them.
fn approved_rows(path: &Path) -> (i64, i64, i64, i64) {
    let db = rusqlite::Connection::open(path).unwrap();
    let count = |table: &str| -> i64 {
        db.query_row(
            &format!("SELECT COUNT(*) FROM {table} WHERE status = 'approved'"),
            [],
            |row| row.get(0),
        )
        .unwrap()
    };
    (
        count("nodes"),
        count("edges"),
        count("items"),
        count("decisions"),
    )
}

/// Every row count of the graph file, by table.
fn row_counts(path: &Path) -> Vec<(String, i64)> {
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
    .iter()
    .map(|table| {
        let count = db
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        ((*table).to_owned(), count)
    })
    .collect()
}

/// Everything a reader of the graph sees: the source, the revisions with
/// their nodes and edges, the decision history, the conflicts and the view.
#[derive(Debug, PartialEq)]
struct State {
    source: Option<SourceId>,
    revisions: Vec<Revision>,
    contents: Vec<(Vec<Node>, usize)>,
    decisions: Vec<DecisionRecord>,
    conflicts: Vec<Conflict>,
    view: GraphView,
}

fn state(store: &GraphStore) -> State {
    let revisions = store.revisions().unwrap();
    State {
        source: store.source().unwrap(),
        contents: revisions
            .iter()
            .map(|revision| {
                (
                    store.nodes_at(revision.number).unwrap(),
                    store.edges_at(revision.number).unwrap().len(),
                )
            })
            .collect(),
        revisions,
        decisions: store.decisions().unwrap(),
        conflicts: store.conflicts().unwrap(),
        view: store.view().unwrap(),
    }
}

#[test]
fn each_kind_gets_its_status_and_verdicts_become_decisions() {
    let path = scratch("statuses").join("graph.db");
    let mut store = GraphStore::create_or_open(&path).unwrap();
    let folder = Folder::new(Some(verdicts_json()), Some(GLOSSARY_HARD));
    let outcome = store.import_datactx(&folder.import(&source())).unwrap();
    let decided_at = UNIX_EPOCH + Duration::from_millis(SCHEMA_AT);

    assert_eq!(outcome.revision.number, 1);
    assert_eq!(outcome.revision.observed_at, decided_at);
    assert_eq!(outcome.terms.len(), 12);
    assert_eq!(store.source().unwrap(), Some(source()));

    let view = store.view().unwrap();
    for node in &view.nodes {
        let expected = match node.kind {
            NodeKind::Source => Status::Declared,
            NodeKind::Table | NodeKind::Column => Status::Observed,
            NodeKind::GlossaryTerm => Status::Generated,
            NodeKind::Relationship
                if [relationship_id(ACCEPTED), relationship_id(REJECTED)].contains(&node.id) =>
            {
                Status::Approved
            }
            _ => Status::Inferred,
        };
        assert_eq!(node.status, expected, "{}", node.id);
        if node.status != Status::Approved {
            assert_eq!(node.decision, None, "{}", node.id);
        }
    }

    // The accepted relationship is the one relationships.json holds, decided
    // with its facts.
    let accepted = view.node(&relationship_id(ACCEPTED)).unwrap();
    let decision = accepted.decision.as_ref().unwrap();
    assert_eq!(decision.verdict, Verdict::Accepted);
    assert_eq!(decision.recorded_by, "import:verdicts.json");
    assert_eq!(decision.decided_at, decided_at);
    assert_eq!(decision.facts.map(|facts| facts.confidence), Some(92));
    assert_eq!(accepted.confidence, Some(92.0));
    assert_eq!(
        accepted.properties["importedFrom"],
        json!({"file": RELATIONSHIPS, "generatedAt": RELATIONSHIPS_AT})
    );

    // The rejected relationship, absent from relationships.json, is approved
    // and rejected, known only by its key.
    let rejected = view.node(&relationship_id(REJECTED)).unwrap();
    let decision = rejected.decision.as_ref().unwrap();
    assert_eq!(decision.verdict, Verdict::Rejected);
    assert_eq!(decision.recorded_by, "import:verdicts.json");
    assert_eq!(decision.facts, None);
    assert_eq!(rejected.confidence, None);
    assert_eq!(rejected.relationship_key(), Some(REJECTED));
    assert_eq!(
        rejected.properties["importedFrom"],
        json!({"file": "verdicts.json", "generatedAt": null})
    );
    assert!(
        store
            .relationships_at(1)
            .unwrap()
            .iter()
            .all(|node| node.id != rejected.id)
    );

    let undecided = view.node(&relationship_id(UNDECIDED)).unwrap();
    assert_eq!(undecided.status, Status::Inferred);
    assert_eq!(undecided.decision, None);

    assert_eq!(
        outcome
            .decisions
            .iter()
            .map(|record| (record.key.as_str(), record.decision.verdict))
            .collect::<Vec<_>>(),
        [(ACCEPTED, Verdict::Accepted), (REJECTED, Verdict::Rejected)]
    );
    assert_eq!(store.decisions().unwrap(), outcome.decisions);

    // Schema and model items keep their file and generatedAt.
    for node in &view.nodes {
        let expected = match node.kind {
            NodeKind::Source | NodeKind::Table | NodeKind::Column => {
                Some(json!({"file": "schema.json", "generatedAt": SCHEMA_AT}))
            }
            NodeKind::Entity | NodeKind::Dimension | NodeKind::Measure => {
                Some(json!({"file": SEMANTIC_MODEL, "generatedAt": MODEL_AT}))
            }
            NodeKind::GlossaryTerm => Some(json!({"file": GLOSSARY, "generatedAt": 0})),
            _ => None,
        };
        if let Some(expected) = expected {
            assert_eq!(node.properties["importedFrom"], expected, "{}", node.id);
        }
    }
    for edge in &view.edges {
        assert!(edge.properties["importedFrom"].is_object(), "{}", edge.id);
    }

    // Nothing is approved outside the decisions table.
    assert_eq!(approved_rows(&path), (0, 0, 0, 2));
}

#[test]
fn the_committed_hard_glossary_becomes_twelve_generated_terms() {
    let path = scratch("glossary").join("graph.db");
    let mut store = GraphStore::create_or_open(&path).unwrap();
    let folder = Folder::new(None, Some(GLOSSARY_HARD));
    let outcome = store.import_datactx(&folder.import(&source())).unwrap();

    let entries = &datactx::parse_glossary_file(GLOSSARY_HARD).unwrap().entries;
    assert_eq!(entries.len(), 12);
    let view = store.view().unwrap();
    let terms: Vec<&Node> = view
        .nodes
        .iter()
        .filter(|node| node.kind == NodeKind::GlossaryTerm)
        .collect();
    assert_eq!(terms.len(), 12);
    assert_eq!(
        outcome.terms,
        terms.iter().map(|node| node.id.clone()).collect::<Vec<_>>()
    );
    for (term, entry) in terms.iter().zip(entries) {
        assert_eq!(term.id, NodeId::glossary_term(&source(), &entry.term));
        assert_eq!(term.status, Status::Generated);
        assert_eq!(term.decision, None);
        assert_eq!(term.confidence, Some(entry.confidence));
        assert_eq!(term.properties["term"], json!(entry.term));
        assert_eq!(
            term.properties["provenance"],
            json!({"source": "finance-glossary.md"})
        );
        assert_eq!(
            term.properties["importedFrom"],
            json!({"file": "glossary.json", "generatedAt": 0})
        );
        assert_eq!(term.properties["recordedAt"], json!(0));
    }
    assert_eq!(approved_rows(&path), (0, 0, 0, 0));
    assert!(store.decisions().unwrap().is_empty());
}

#[test]
fn a_glossary_without_generated_at_is_recorded_at_the_revision_time() {
    let path = scratch("glossary-time").join("graph.db");
    let mut store = GraphStore::create_or_open(&path).unwrap();
    let folder = Folder::new(
        None,
        Some(r#"{"entries": [{"term": "net revenue", "source": "llm"}]}"#),
    );
    store.import_datactx(&folder.import(&source())).unwrap();
    let view = store.view().unwrap();
    let term = view
        .node(&NodeId::glossary_term(&source(), "net revenue"))
        .unwrap();
    assert_eq!(term.status, Status::Generated);
    assert_eq!(term.properties["recordedAt"], json!(SCHEMA_AT));
    assert_eq!(
        term.properties["importedFrom"],
        json!({"file": "glossary.json", "generatedAt": null})
    );
}

#[test]
fn a_second_import_appends_a_revision_and_decides_on_the_decided_relationships() {
    let path = scratch("twice").join("graph.db");
    let mut store = GraphStore::create_or_open(&path).unwrap();
    let folder = Folder::new(Some(verdicts_json()), None);
    let first = store.import_datactx(&folder.import(&source())).unwrap();
    let second = store.import_datactx(&folder.import(&source())).unwrap();
    assert_eq!(second.revision.number, 2);
    assert_eq!(store.revisions().unwrap().len(), 2);
    // The rejected key names the relationship the first import decided, and
    // the accepted key the one of the new revision.
    assert_eq!(
        second
            .decisions
            .iter()
            .map(|record| &record.relationship)
            .collect::<Vec<_>>(),
        first
            .decisions
            .iter()
            .map(|record| &record.relationship)
            .collect::<Vec<_>>()
    );
    assert_eq!(store.decisions().unwrap().len(), 4);
    assert_eq!(approved_rows(&path), (0, 0, 0, 4));
}

#[test]
fn an_import_whose_last_step_fails_leaves_the_graph_unchanged() {
    let path = scratch("rollback").join("graph.db");
    let mut store = GraphStore::create_or_open(&path).unwrap();
    // The graph already holds a revision, decisions and glossary terms.
    store
        .import_datactx(&Folder::new(Some(verdicts_json()), Some(GLOSSARY_HARD)).import(&source()))
        .unwrap();
    let before = state(&store);
    let rows = row_counts(&path);
    assert_eq!(before.revisions.len(), 1);
    assert_eq!(before.decisions.len(), 2);

    // A verdict key that cannot be split into its endpoints, the last in key
    // order, fails after the revision and the two other decisions are written
    // in the transaction, before the glossary term.
    let mut import = Folder::new(
        Some(verdicts_json()),
        Some(r#"{"entries": [{"term": "brand new term"}]}"#),
    )
    .import(&source());
    import
        .verdicts
        .insert("zz-not-a-key".to_owned(), Verdict::Accepted);
    let error = store.import_datactx(&import).unwrap_err();
    assert!(
        matches!(&error, Error::GraphInput { item, .. } if item == "zz-not-a-key"),
        "{error:?}"
    );
    assert_eq!(state(&store), before);
    assert_eq!(row_counts(&path), rows);

    // A folder of another source is refused when its revision is recorded.
    let other =
        Folder::new(Some(verdicts_json()), Some(GLOSSARY_HARD)).import(&SourceId::new("dataset"));
    let error = store.import_datactx(&other).unwrap_err();
    assert!(matches!(error, Error::GraphInput { .. }), "{error:?}");
    assert!(error.to_string().contains("dataset-hard"), "{error}");
    assert_eq!(state(&store), before);
    assert_eq!(row_counts(&path), rows);

    // A snapshot carrying an approved node is refused before anything is
    // written.
    let mut claimed = Folder::new(None, None).import(&source());
    claimed.snapshot.nodes[1].status = Status::Approved;
    let error = store.import_datactx(&claimed).unwrap_err();
    assert!(error.to_string().contains("approved"), "{error}");
    assert_eq!(state(&store), before);
    assert_eq!(row_counts(&path), rows);
    drop(store);

    let reopened = GraphStore::open_existing(&path).unwrap();
    assert_eq!(state(&reopened), before);
}

#[test]
fn approval_claims_outside_verdicts_json_are_refused() {
    let claim = |value: &mut Value| {
        value["status"] = json!("approved");
        value["decision"] = json!("accepted");
    };
    let mut relationships = relationships_json();
    claim(&mut relationships["relationships"][0]);
    let mut model = model_json();
    claim(&mut model["entities"][2]);
    let mut glossary: Value = serde_json::from_str(GLOSSARY_HARD).unwrap();
    claim(&mut glossary["entries"][0]);

    let base = Folder::new(Some(verdicts_json()), Some(GLOSSARY_HARD));
    let cases = [
        (
            Folder {
                relationships: relationships.to_string(),
                ..Folder::new(Some(verdicts_json()), Some(GLOSSARY_HARD))
            },
            RELATIONSHIPS,
            "$.relationships[0].status",
        ),
        (
            Folder {
                model: model.to_string(),
                ..Folder::new(Some(verdicts_json()), Some(GLOSSARY_HARD))
            },
            SEMANTIC_MODEL,
            "$.entities[2].status",
        ),
        (
            Folder {
                glossary: Some(glossary.to_string()),
                ..Folder::new(Some(verdicts_json()), None)
            },
            GLOSSARY,
            "$.entries[0].status",
        ),
    ];
    let path = scratch("claims").join("graph.db");
    let mut store = GraphStore::create_or_open(&path).unwrap();
    store.import_datactx(&base.import(&source())).unwrap();
    let before = state(&store);
    for (folder, file, path) in cases {
        let error = parse_files(&folder.texts()).unwrap_err();
        assert_eq!(error.file, file);
        match &error.error {
            Error::Config { field, message } => {
                assert_eq!(field, path);
                assert!(message.contains("approval claim"), "{message}");
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(state(&store), before);
    assert_eq!(approved_rows(store.path()), (0, 0, 0, 2));
}
