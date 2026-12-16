//! Discovery of the SQLite fixture recorded into the graph: the foreign keys
//! the database declares are declared, the relationship inference finds is
//! inferred, what profiling measured is observed, and a glossary term a
//! language model wrote is generated.
//!
//! The fixture `fixtures/sample.db` is opened read-only through the SQLite
//! connector and its bytes are compared before and after; the graph file
//! lives under `CARGO_TARGET_TMPDIR`.

#![cfg(all(feature = "sqlite", feature = "graph-store"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use noetaxis_core::graph::store::GraphStore;
use noetaxis_core::graph::{NodeId, NodeKind, Status};
use noetaxis_core::intelligence::{GlossaryEntry, GlossaryMapping, ProfileOptions};
use noetaxis_core::sqlite::SqliteConnector;
use noetaxis_core::{Connection, Connector, QueryOptions, SchemaId, SourceConfig, SourceKind};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample.db")
}

fn at(millis: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(1_765_000_000_000 + millis)
}

#[test]
fn the_sqlite_fixture_is_recorded_with_every_status() {
    let fixture = fixture();
    let before = fs::read(&fixture).unwrap();
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("noetaxis-core-graph-sqlite");
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();

    let location = fixture.to_str().unwrap();
    let config = SourceConfig::new(location, SourceKind::Sqlite, location).unwrap();
    let mut connection = SqliteConnector::from_config(config)
        .unwrap()
        .connect()
        .unwrap();
    let metadata = connection.discover().unwrap();
    let mut store = GraphStore::create_or_open(dir.join("graph.db")).unwrap();
    let outcome = store
        .record_discovery(
            &mut connection,
            metadata.tables(),
            &QueryOptions::default(),
            &ProfileOptions::default(),
            at(0),
        )
        .unwrap();
    assert_eq!(outcome.revision.number, 1);
    assert!(outcome.conflicts.is_empty(), "{outcome:?}");
    drop(connection);

    let terms = store
        .record_glossary(
            &[GlossaryEntry {
                term: "client".into(),
                definition: "A customer of the shop.".into(),
                synonyms: vec!["buyer".into()],
                maps_to: Some(GlossaryMapping {
                    table: "Customers".into(),
                    column: None,
                }),
                confidence: 0.8,
                source: Some("llm".into()),
            }],
            at(1),
        )
        .unwrap();

    let view = store.view().unwrap();
    let mut relationships: Vec<(&str, Status)> = view
        .relationships()
        .map(|node| (node.relationship_key().unwrap(), node.status))
        .collect();
    relationships.sort();
    assert_eq!(
        relationships,
        [
            ("OrderItems.order_id->Orders.id", Status::Declared),
            ("OrderItems.sku->Products.sku", Status::Declared),
            (
                "Orders.Customer ID->Customers.Customer ID",
                Status::Declared
            ),
            ("Shipments.order_id->Orders.id", Status::Inferred),
        ]
    );
    for node in view.relationships() {
        let expected = match node.status {
            Status::Declared => "constraint",
            _ => "inference",
        };
        assert_eq!(node.properties["provenance"]["source"], expected);
        assert_eq!(node.properties["kind"], node.status.as_str());
    }

    // What profiling measured is observed, with its facts.
    let schema = SchemaId::new(noetaxis_core::SourceId::new(location), "main");
    let customers = view
        .node(&NodeId::table(&schema.table("Customers")))
        .unwrap();
    assert_eq!(customers.status, Status::Observed);
    assert_eq!(
        customers.properties["profile"]["rowCountExactness"],
        "exact"
    );
    assert!(
        customers.properties["profile"]["rowCount"]
            .as_u64()
            .unwrap()
            > 0
    );
    let customer_id = view
        .node(&NodeId::column(
            &schema.table("Customers").column("Customer ID"),
        ))
        .unwrap();
    assert_eq!(customer_id.status, Status::Observed);
    assert_eq!(customer_id.properties["name"], "Customer ID");
    assert!(customer_id.properties["profile"]["distinctCount"].is_u64());
    for node in &view.nodes {
        if matches!(node.kind, NodeKind::Table | NodeKind::Column) {
            assert_eq!(node.status, Status::Observed, "{}", node.id);
            assert!(node.properties["profile"].is_object(), "{}", node.id);
        }
    }
    let composite = view
        .node(&NodeId::observation(
            &schema.table("Shipments"),
            None,
            "composite-foreign-key",
        ))
        .unwrap();
    assert_eq!(composite.status, Status::Observed);

    // The source is declared, the model inferred, and a glossary term of a
    // language model generated; nothing is approved without a decision.
    assert_eq!(
        view.node(&NodeId::source(schema.source())).unwrap().status,
        Status::Declared
    );
    let [term] = terms.as_slice() else {
        panic!("{terms:?}");
    };
    let term = view.node(term).unwrap();
    assert_eq!(term.status, Status::Generated);
    assert_eq!(term.properties["provenance"]["source"], "llm");
    for node in &view.nodes {
        if matches!(
            node.kind,
            NodeKind::Entity | NodeKind::Dimension | NodeKind::Measure
        ) {
            assert_eq!(node.status, Status::Inferred, "{}", node.id);
        }
        assert_ne!(node.status, Status::Approved, "{}", node.id);
    }
    assert!(
        view.edges
            .iter()
            .all(|edge| edge.status != Status::Approved)
    );

    // The fixture was read, never written.
    assert_eq!(fs::read(&fixture).unwrap(), before);
    assert!(!fixture.with_extension("db-wal").exists());
    assert!(!fixture.with_extension("db-journal").exists());
}
