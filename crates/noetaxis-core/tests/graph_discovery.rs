//! Discovery recorded into the graph on the DuckDB connector: conflicts of
//! accepted relationships when the source changes, revisions that stay
//! readable, decisions that act as `apply_verdicts` does, and traversal.
//!
//! The CSV sources a test changes are written under `CARGO_TARGET_TMPDIR`,
//! like every graph file; `evals/dataset-hard` is only read.

#![cfg(all(feature = "duckdb", feature = "graph-store"))]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use noetaxis_core::duckdb::{DuckDbConnection, DuckDbConnector};
use noetaxis_core::graph::store::{GraphStore, RecordOutcome};
use noetaxis_core::graph::{
    Conflict, ConflictReason, NodeId, NodeKind, Selector, Status, Subgraph, SubgraphColumn,
    SubgraphEntity, SubgraphMeasure, SubgraphRelationship, SubgraphTable, traverse,
};
use noetaxis_core::intelligence::{
    Aggregation, Cardinality, ProfileOptions, Verdict, VerdictsDocument, apply_verdicts,
    build_semantic_model, discover_relationships, parse_glossary_document, profile_tables,
};
use noetaxis_core::{
    Connection, Connector, QueryOptions, SchemaId, SourceConfig, SourceId, SourceKind,
};

/// An empty scratch directory named `name`, cleared of any previous run.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("noetaxis-core-graph-discovery")
        .join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn at(millis: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(1_765_000_000_000 + millis)
}

/// A session over `files`, each a file source named by its path; the session
/// is the source of the first file.
fn connect(files: &[PathBuf]) -> DuckDbConnection {
    let configs = files
        .iter()
        .map(|path| {
            let location = path.to_str().unwrap();
            SourceConfig::new(location, SourceKind::File, location).unwrap()
        })
        .collect();
    DuckDbConnector::from_configs(configs)
        .unwrap()
        .connect()
        .unwrap()
}

/// Records discovery of `files` into `store`, observed at `observed_at`.
fn record(store: &mut GraphStore, files: &[PathBuf], observed_at: SystemTime) -> RecordOutcome {
    let mut connection = connect(files);
    let metadata = connection.discover().unwrap();
    store
        .record_discovery(
            &mut connection,
            metadata.tables(),
            &QueryOptions::default(),
            &ProfileOptions::default(),
            observed_at,
        )
        .unwrap()
}

const CUSTOMERS: &str = "id,name\n1,Ann\n2,Bob\n3,Cid\n4,Dee\n";
const ORDERS: &str =
    "id,customer_id,amount\n1,1,10.5\n2,1,20.0\n3,2,5.0\n4,3,7.0\n5,4,1.0\n6,2,3.0\n";
const KEY: &str = "orders.customer_id->customers.id";

/// `customers.csv` and `orders.csv` in `dir`, with `orders` as given.
fn shop(dir: &Path, orders: &str) -> Vec<PathBuf> {
    let customers = dir.join("customers.csv");
    let orders_path = dir.join("orders.csv");
    fs::write(&customers, CUSTOMERS).unwrap();
    fs::write(&orders_path, orders).unwrap();
    vec![customers, orders_path]
}

/// The schema of the session over `files`, whose source is the first file.
fn schema(files: &[PathBuf]) -> SchemaId {
    SchemaId::new(SourceId::new(files[0].to_str().unwrap()), "main")
}

/// The relationship node of `orders.customer_id` to `customers.id` in the
/// session over `files`.
fn relationship_id(files: &[PathBuf]) -> NodeId {
    let schema = schema(files);
    NodeId::relationship(
        &schema.table("orders").column("customer_id"),
        &schema.table("customers").column("id"),
    )
}

/// Records the shop with every order matching a customer, accepts `KEY`, then
/// rewrites `orders.csv` as `changed`, records again and returns that
/// outcome with the store.
fn accept_then_change(name: &str, changed: &str) -> (GraphStore, NodeId, RecordOutcome) {
    let dir = scratch(name);
    let files = shop(&dir, ORDERS);
    let mut store = GraphStore::create_or_open(dir.join("graph.db")).unwrap();
    let first = record(&mut store, &files, at(0));
    assert!(first.conflicts.is_empty(), "{first:?}");
    let id = relationship_id(&files);
    let inferred = store.view().unwrap();
    assert_eq!(inferred.node(&id).unwrap().status, Status::Inferred);
    store.decide(KEY, Verdict::Accepted, "test", at(1)).unwrap();

    fs::write(&files[1], changed).unwrap();
    let outcome = record(&mut store, &files, at(2));
    (store, id, outcome)
}

/// The decided relationship `id` is still approved with its accepted
/// decision, and stale.
fn assert_stale_and_kept(store: &GraphStore, id: &NodeId) {
    let view = store.view().unwrap();
    let node = view.node(id).unwrap();
    assert_eq!(node.status, Status::Approved);
    assert_eq!(node.relationship_key(), Some(KEY));
    assert_eq!(
        node.decision.as_ref().map(|decision| decision.verdict),
        Some(Verdict::Accepted)
    );
    assert!(view.is_stale(id));
    assert_eq!(store.decisions().unwrap().len(), 1);
}

#[test]
fn rerun_reports_a_conflict_when_an_endpoint_column_is_gone() {
    let (store, id, outcome) = accept_then_change(
        "endpoint-gone",
        "id,amount\n1,10.5\n2,20.0\n3,5.0\n4,7.0\n5,1.0\n6,3.0\n",
    );
    assert_eq!(outcome.revision.number, 2);
    assert_eq!(
        outcome.conflicts,
        [Conflict {
            relationship: id.clone(),
            key: KEY.into(),
            reason: ConflictReason::EndpointMissing,
            revision: 2,
        }]
    );
    assert_eq!(outcome.conflicts[0].reason.as_str(), "endpoint-missing");
    // The latest revision no longer holds the relationship, but the view does.
    assert!(
        store
            .relationships_at(2)
            .unwrap()
            .iter()
            .all(|node| node.id != id)
    );
    assert_stale_and_kept(&store, &id);
}

#[test]
fn rerun_reports_a_conflict_when_the_overlap_falls_under_the_floor() {
    // Two of the six distinct customer ids still match a customer.
    let (store, id, outcome) = accept_then_change(
        "overlap-low",
        "id,customer_id,amount\n1,1,10.5\n2,2,20.0\n3,100,5.0\n4,101,7.0\n5,102,1.0\n6,103,3.0\n",
    );
    assert_eq!(
        outcome.conflicts,
        [Conflict {
            relationship: id.clone(),
            key: KEY.into(),
            reason: ConflictReason::OverlapBelowFloor { overlap: 2.0 / 6.0 },
            revision: 2,
        }]
    );
    assert_eq!(outcome.conflicts[0].reason.as_str(), "overlap-below-floor");
    // Discovery drops the pair under the floor, so the overlap was measured
    // for the accepted relationship alone.
    assert!(
        store
            .relationships_at(2)
            .unwrap()
            .iter()
            .all(|node| node.id != id)
    );
    assert_stale_and_kept(&store, &id);
}

#[test]
fn three_runs_keep_earlier_revisions_readable() {
    let dir = scratch("three-runs");
    let files = shop(&dir, ORDERS);
    let id = relationship_id(&files);
    let mut store = GraphStore::create_or_open(dir.join("graph.db")).unwrap();

    let first = record(&mut store, &files, at(0));
    fs::write(&files[1], "id,amount\n1,10.5\n2,20.0\n").unwrap();
    let second = record(&mut store, &files, at(1));
    fs::write(
        &files[1],
        "id,customer_id,amount\n1,4,2.0\n2,3,4.0\n3,3,6.0\n",
    )
    .unwrap();
    let third = record(&mut store, &files, at(2));

    assert_eq!(
        [first.revision, second.revision, third.revision].map(|revision| revision.number),
        [1, 2, 3]
    );
    assert_eq!(
        store
            .revisions()
            .unwrap()
            .iter()
            .map(|revision| (revision.number, revision.observed_at))
            .collect::<Vec<_>>(),
        [(1, at(0)), (2, at(1)), (3, at(2))]
    );
    assert_eq!(store.latest_revision().unwrap().unwrap().number, 3);
    for outcome in [&first, &second, &third] {
        assert!(outcome.conflicts.is_empty(), "{outcome:?}");
    }

    let holds = |revision: u64| {
        store
            .relationships_at(revision)
            .unwrap()
            .iter()
            .any(|node| node.id == id)
    };
    assert_eq!([holds(1), holds(2), holds(3)], [true, false, true]);

    // The first revision is read back as it was recorded, after two more runs.
    let earlier = store.relationships_at(1).unwrap();
    let earlier = earlier.iter().find(|node| node.id == id).unwrap();
    assert_eq!(earlier.status, Status::Inferred);
    assert_eq!(earlier.relationship_key(), Some(KEY));
    assert_eq!(
        earlier.properties["observedAt"],
        serde_json::json!(1_765_000_000_000_u64)
    );
    let orders = schema(&files).table("orders");
    let column = NodeId::column(&orders.column("customer_id"));
    let in_revision = |revision: u64| {
        store
            .nodes_at(revision)
            .unwrap()
            .iter()
            .any(|node| node.id == column)
    };
    assert_eq!(
        [in_revision(1), in_revision(2), in_revision(3)],
        [true, false, true]
    );
    let row_count = |revision: u64| {
        store
            .nodes_at(revision)
            .unwrap()
            .into_iter()
            .find(|node| node.id == NodeId::table(&orders))
            .unwrap()
            .properties["profile"]["rowCount"]
            .clone()
    };
    assert_eq!([row_count(1), row_count(2), row_count(3)], [6, 2, 3]);
}

/// Every CSV file of `evals/dataset-hard`, by ascending file name.
fn hard_files() -> Vec<PathBuf> {
    let dataset = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals/dataset-hard");
    let mut files: Vec<PathBuf> = fs::read_dir(dataset)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "csv"))
        .collect();
    files.sort();
    files
}

const ACCEPTED: &str = "inv.acct_id->acct.id";
const REJECTED: &str = "inv_staging.acct_id->acct.id";

/// The graph of `evals/dataset-hard` recorded once, with `ACCEPTED`
/// accepted and `REJECTED` rejected, then recorded again; built once for
/// every test that reads it.
fn hard_graph() -> &'static Path {
    static GRAPH: OnceLock<PathBuf> = OnceLock::new();
    GRAPH.get_or_init(|| {
        let path = scratch("dataset-hard").join("graph.db");
        let mut store = GraphStore::create_or_open(&path).unwrap();
        let files = hard_files();
        record(&mut store, &files, at(0));
        store
            .decide(ACCEPTED, Verdict::Accepted, "test", at(1))
            .unwrap();
        store
            .decide(REJECTED, Verdict::Rejected, "test", at(2))
            .unwrap();
        let again = record(&mut store, &files, at(3));
        assert_eq!(again.revision.number, 2);
        assert!(again.conflicts.is_empty(), "{again:?}");
        let glossary = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals/glossary-hard.json");
        let entries = parse_glossary_document(&fs::read_to_string(glossary).unwrap()).unwrap();
        store.record_glossary(&entries, at(4)).unwrap();
        path
    })
}

#[test]
fn decisions_follow_apply_verdicts() {
    let store = GraphStore::open_existing(hard_graph()).unwrap();
    let view = store.view().unwrap();

    // The model the graph holds is the one apply_verdicts and
    // build_semantic_model give for the equivalent verdicts document.
    let mut connection = connect(&hard_files());
    let metadata = connection.discover().unwrap();
    let tables: Vec<_> = metadata.tables().collect();
    let options = QueryOptions::default();
    let report = profile_tables(
        &mut connection,
        tables.iter().copied(),
        &options,
        &ProfileOptions::default(),
    )
    .unwrap();
    let discovery = discover_relationships(
        &mut connection,
        tables.iter().copied(),
        &report.profiles,
        &options,
        at(3),
    )
    .unwrap();
    let document = VerdictsDocument {
        verdicts: BTreeMap::from([
            (ACCEPTED.to_owned(), Verdict::Accepted),
            (REJECTED.to_owned(), Verdict::Rejected),
        ]),
        overrides: Vec::new(),
    };
    let curated = apply_verdicts(&discovery.relationships, Some(&document));
    assert_eq!(curated.summary.rejected, 1);
    let expected = build_semantic_model(
        tables.iter().map(|table| table.id.name()),
        &curated.relationships,
        Some(&report.profiles),
    );
    let model = view.semantic_model().unwrap();
    assert_eq!(model, expected);

    // The rejected relationship gives no association any more; the first
    // revision, recorded before the decision, still has it.
    let acct = |entities: &[noetaxis_core::intelligence::SemanticEntity]| {
        entities
            .iter()
            .find(|entity| entity.name == "Acct")
            .unwrap()
            .clone()
    };
    assert!(
        !acct(&model.entities)
            .has_one
            .contains(&"InvStaging".to_owned())
    );
    assert!(acct(&model.entities).has_many.contains(&"Inv".to_owned()));
    let first = store.nodes_at(1).unwrap();
    let first_acct = first
        .iter()
        .find(|node| node.kind == NodeKind::Entity && node.properties["name"] == "Acct")
        .unwrap();
    assert!(
        first_acct.properties["hasOne"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("InvStaging")),
        "{}",
        first_acct.properties
    );

    // Both decided relationships are approved with their decision, every
    // other one is inferred, and the raw run still holds both as inferred.
    for node in view.relationships() {
        let key = node.relationship_key().unwrap();
        let verdict = node.decision.as_ref().map(|decision| decision.verdict);
        match key {
            ACCEPTED => {
                assert_eq!(node.status, Status::Approved);
                assert_eq!(verdict, Some(Verdict::Accepted));
            }
            REJECTED => {
                assert_eq!(node.status, Status::Approved);
                assert_eq!(verdict, Some(Verdict::Rejected));
            }
            _ => {
                assert_eq!(node.status, Status::Inferred, "{key}");
                assert_eq!(verdict, None, "{key}");
            }
        }
    }
    let raw = store.relationships_at(2).unwrap();
    for key in [ACCEPTED, REJECTED] {
        let node = raw
            .iter()
            .find(|node| node.relationship_key() == Some(key))
            .unwrap();
        assert_eq!(node.status, Status::Inferred, "{key}");
    }
}

fn table(name: &str) -> SubgraphTable {
    SubgraphTable {
        schema: "main".into(),
        name: name.into(),
        status: Status::Observed,
    }
}

fn column(table: &str, name: &str, declared_type: &str) -> SubgraphColumn {
    SubgraphColumn {
        schema: "main".into(),
        table: table.into(),
        name: name.into(),
        status: Status::Observed,
        declared_type: Some(declared_type.into()),
    }
}

fn relationship(
    key: &str,
    status: Status,
    decision: Option<Verdict>,
    confidence: f64,
    cardinality: Cardinality,
) -> SubgraphRelationship {
    let (from, to) = key.split_once("->").unwrap();
    SubgraphRelationship {
        key: key.into(),
        from: from.into(),
        to: to.into(),
        status,
        decision,
        confidence: Some(confidence),
        cardinality: Some(cardinality),
        stale: false,
    }
}

fn entity(
    name: &str,
    table: &str,
    belongs_to: &[&str],
    has_many: &[&str],
    has_one: &[&str],
) -> SubgraphEntity {
    let names = |list: &[&str]| list.iter().map(|name| (*name).to_owned()).collect();
    SubgraphEntity {
        name: name.into(),
        table: table.into(),
        belongs_to: names(belongs_to),
        has_many: names(has_many),
        has_one: names(has_one),
    }
}

fn measure(name: &str, agg: Aggregation, column: Option<&str>, grain: &str) -> SubgraphMeasure {
    SubgraphMeasure {
        name: name.into(),
        agg,
        column: column.map(str::to_owned),
        grain: grain.into(),
    }
}

/// The selectors of the module documentation of `graph::traverse`, on the
/// graph of `evals/dataset-hard` with one accepted and one rejected
/// relationship and the committed glossary, asserted field by field.
#[test]
fn traversal_returns_the_documented_structure() {
    let store = GraphStore::open_existing(hard_graph()).unwrap();
    let view = store.view().unwrap();

    // A table: its columns, every relationship that touches it, decided ones
    // included, the tables at the other end, and their entities and measures.
    let acct = traverse(&view, &Selector::Tables(vec!["acct".into()])).unwrap();
    let expected = Subgraph {
        tables: ["acct", "cust_master", "inv", "inv_staging", "region"]
            .map(table)
            .to_vec(),
        columns: vec![
            column("acct", "cust_id", "BIGINT"),
            column("acct", "id", "BIGINT"),
            column("acct", "is_active", "BOOLEAN"),
            column("acct", "region_cd", "VARCHAR"),
        ],
        relationships: vec![
            relationship(
                "acct.cust_id->cust_master.id",
                Status::Inferred,
                None,
                92.0,
                Cardinality::ManyToOne,
            ),
            relationship(
                "acct.region_cd->region.region_cd",
                Status::Inferred,
                None,
                100.0,
                Cardinality::ManyToOne,
            ),
            relationship(
                ACCEPTED,
                Status::Approved,
                Some(Verdict::Accepted),
                100.0,
                Cardinality::ManyToOne,
            ),
            relationship(
                REJECTED,
                Status::Approved,
                Some(Verdict::Rejected),
                98.0,
                Cardinality::OneToOne,
            ),
        ],
        entities: vec![
            entity("Acct", "acct", &["Region", "CustMaster"], &["Inv"], &[]),
            entity(
                "CustMaster",
                "cust_master",
                &["PlanRef"],
                &["Acct", "Tkt"],
                &[],
            ),
            entity("Inv", "inv", &["Acct"], &["InvLine"], &["Pay"]),
            // The rejected relationship gives no association.
            entity("InvStaging", "inv_staging", &[], &[], &[]),
            entity("Region", "region", &[], &["Acct"], &[]),
        ],
        measures: vec![
            measure("acct_count", Aggregation::Count, None, "acct"),
            measure("cust_master_count", Aggregation::Count, None, "cust_master"),
            measure("inv_count", Aggregation::Count, None, "inv"),
            measure("inv_sum_net_amt", Aggregation::Sum, Some("net_amt"), "inv"),
            measure("inv_staging_count", Aggregation::Count, None, "inv_staging"),
            measure(
                "inv_staging_sum_net_amt",
                Aggregation::Sum,
                Some("net_amt"),
                "inv_staging",
            ),
            measure("region_count", Aggregation::Count, None, "region"),
        ],
    };
    assert_eq!(acct.tables, expected.tables);
    assert_eq!(acct.columns, expected.columns);
    assert_eq!(acct.relationships, expected.relationships);
    assert_eq!(acct.entities, expected.entities);
    assert_eq!(acct.measures, expected.measures);
    assert_eq!(acct, expected);

    // A business word that names no table reaches `inv` only through the
    // recorded glossary, which maps "billings" to `inv.net_amt`.
    let selector = Selector::Terms(vec!["billings".into()]);
    let billings = traverse(&view, &selector).unwrap();
    let expected = Subgraph {
        tables: ["acct", "inv", "inv_line", "pay"].map(table).to_vec(),
        columns: vec![
            column("inv", "acct_id", "BIGINT"),
            column("inv", "amt_txt", "VARCHAR"),
            column("inv", "id", "BIGINT"),
            column("inv", "issued_on", "DATE"),
            column("inv", "net_amt", "DOUBLE"),
            column("inv", "status", "VARCHAR"),
        ],
        relationships: vec![
            relationship(
                ACCEPTED,
                Status::Approved,
                Some(Verdict::Accepted),
                100.0,
                Cardinality::ManyToOne,
            ),
            relationship(
                "inv_line.inv_id->inv.id",
                Status::Inferred,
                None,
                100.0,
                Cardinality::ManyToOne,
            ),
            relationship(
                "pay.inv_id->inv.id",
                Status::Inferred,
                None,
                98.0,
                Cardinality::OneToOne,
            ),
        ],
        entities: vec![
            entity("Acct", "acct", &["Region", "CustMaster"], &["Inv"], &[]),
            entity("Inv", "inv", &["Acct"], &["InvLine"], &["Pay"]),
            entity("InvLine", "inv_line", &["Inv", "Prod"], &[], &[]),
            entity("Pay", "pay", &["Inv"], &[], &[]),
        ],
        measures: vec![
            measure("acct_count", Aggregation::Count, None, "acct"),
            measure("inv_count", Aggregation::Count, None, "inv"),
            measure("inv_sum_net_amt", Aggregation::Sum, Some("net_amt"), "inv"),
            measure("inv_line_count", Aggregation::Count, None, "inv_line"),
            measure("sum_qty", Aggregation::Sum, Some("qty"), "inv_line"),
            measure(
                "sum_unit_amt",
                Aggregation::Sum,
                Some("unit_amt"),
                "inv_line",
            ),
            measure("pay_count", Aggregation::Count, None, "pay"),
            measure("sum_amt", Aggregation::Sum, Some("amt"), "pay"),
        ],
    };
    assert_eq!(billings.tables, expected.tables);
    assert_eq!(billings.columns, expected.columns);
    assert_eq!(billings.relationships, expected.relationships);
    assert_eq!(billings.entities, expected.entities);
    assert_eq!(billings.measures, expected.measures);
    assert_eq!(billings, expected);

    // The same graph and input give the same structure, and without the
    // glossary the word reaches nothing.
    assert_eq!(traverse(&view, &selector).unwrap(), billings);
    let mut bare = view.clone();
    bare.nodes
        .retain(|node| node.kind != NodeKind::GlossaryTerm);
    assert_eq!(traverse(&bare, &selector).unwrap(), Subgraph::default());
}
