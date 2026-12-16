//! Relationship discovery on the read-only SQLite connector: the foreign keys
//! a database declares are reported as declared, with constraint provenance,
//! apart from the edges inference finds.
//!
//! These tests read `fixtures/sample.db`; every database they build lives under
//! `CARGO_TARGET_TMPDIR`.

#![cfg(feature = "sqlite")]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use noetaxis_core::intelligence::signals::NAME_SIMILARITY_FLOOR;
use noetaxis_core::intelligence::{
    CONFIDENCE_FLOOR, Cardinality, DECLARED_CONFIDENCE, Discovery, ObservationKind, ProfileOptions,
    Provenance, Relationship, RelationshipKind, discover_relationships, profile,
};
use noetaxis_core::sqlite::{SqliteConnection, SqliteConnector};
use noetaxis_core::{Connection, Connector, QueryOptions, SourceConfig, SourceKind};

/// The observation time the tests hand to discovery.
fn observed_at() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_millis(1_765_000_000_000)
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample.db")
}

/// A database at `name` under the scratch directory, built by `sql`, with any
/// leftover from a previous run removed first.
fn build(name: &str, sql: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("noetaxis-core-sqlite-relationships");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    if path.exists() {
        fs::remove_file(&path).unwrap();
    }
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(sql).unwrap();
    db.close().unwrap();
    path
}

fn connect(path: &Path) -> SqliteConnection {
    let config = SourceConfig::new("sample", SourceKind::Sqlite, path.to_str().unwrap()).unwrap();
    SqliteConnector::from_config(config)
        .unwrap()
        .connect()
        .unwrap()
}

/// Profiles every table of the database at `path` and discovers their
/// relationships.
fn discover(path: &Path) -> Discovery {
    let mut connection = connect(path);
    let report = profile(
        &mut connection,
        &QueryOptions::default(),
        &ProfileOptions::default(),
    )
    .unwrap();
    assert!(report.observations.is_empty(), "{report:?}");
    let metadata = connection.discover().unwrap();
    let discovery = discover_relationships(
        &mut connection,
        metadata.tables(),
        &report.profiles,
        &QueryOptions::default(),
        observed_at(),
    )
    .unwrap();
    assert!(
        discovery
            .relationships
            .iter()
            .all(|relationship| relationship.observed_at == observed_at())
    );
    discovery
}

fn relationship<'a>(discovery: &'a Discovery, key: &str) -> &'a Relationship {
    discovery
        .relationships
        .iter()
        .find(|relationship| relationship.key() == key)
        .unwrap_or_else(|| panic!("no relationship {key}: {:?}", keys(discovery)))
}

fn keys(discovery: &Discovery) -> Vec<String> {
    discovery
        .relationships
        .iter()
        .map(Relationship::key)
        .collect()
}

/// Checks that no column pair is reported twice: not under both kinds, and not
/// in both directions.
fn assert_no_pair_twice(discovery: &Discovery) {
    let mut pairs = BTreeSet::new();
    for relationship in &discovery.relationships {
        let (from, to) = (relationship.from.to_string(), relationship.to.to_string());
        let pair = if from <= to { (from, to) } else { (to, from) };
        assert!(pairs.insert(pair), "{:?}", keys(discovery));
    }
}

/// AC-3: the three single-column foreign keys of `sample.db` are declared,
/// with constraint provenance and no name, since SQLite names no foreign key;
/// the composite one of `Shipments` is an observation, and its `order_id` is
/// related by inference.
#[test]
fn the_foreign_keys_of_sample_db_are_declared() {
    let discovery = discover(&fixture());
    assert_eq!(
        keys(&discovery),
        [
            "OrderItems.order_id->Orders.id",
            "OrderItems.sku->Products.sku",
            "Orders.Customer ID->Customers.Customer ID",
            "Shipments.order_id->Orders.id",
        ]
    );
    for key in [
        "Orders.Customer ID->Customers.Customer ID",
        "OrderItems.order_id->Orders.id",
        "OrderItems.sku->Products.sku",
    ] {
        let declared = relationship(&discovery, key);
        assert_eq!(declared.kind, RelationshipKind::Declared, "{key}");
        assert_eq!(
            declared.provenance,
            Provenance::Constraint { name: None },
            "{key}"
        );
        assert_eq!(declared.confidence, DECLARED_CONFIDENCE, "{key}");
        assert_eq!(declared.cardinality, Cardinality::ManyToOne, "{key}");
        assert_eq!(declared.signals.value_overlap, 1.0, "{key}");
    }

    let shipments = relationship(&discovery, "Shipments.order_id->Orders.id");
    assert_eq!(shipments.kind, RelationshipKind::Inferred);
    assert_eq!(shipments.provenance, Provenance::Inference);
    assert!(shipments.confidence >= CONFIDENCE_FLOOR, "{shipments:?}");

    let [observation] = discovery.observations.as_slice() else {
        panic!("{:?}", discovery.observations);
    };
    assert_eq!(observation.table.name(), "Shipments");
    assert_eq!(observation.column, None);
    assert_eq!(observation.kind, ObservationKind::CompositeForeignKey);
    assert!(
        observation.reason.contains("(order_id, line_no)")
            && observation.reason.contains("OrderItems"),
        "{}",
        observation.reason
    );
    assert_no_pair_twice(&discovery);
}

/// AC-3: on a database with a declared foreign key whose column shares no name
/// token with its target and a referencing column without a constraint, the
/// first is declared, though inference would never measure it, and the second
/// is inferred.
#[test]
fn an_undeclared_referencing_column_is_inferred() {
    let path = build(
        "declared-and-undeclared.db",
        "CREATE TABLE accounts (id INTEGER PRIMARY KEY, holder TEXT NOT NULL);
         CREATE TABLE transfers (
           id INTEGER PRIMARY KEY,
           payer INTEGER NOT NULL,
           cents INTEGER NOT NULL,
           CONSTRAINT transfers_payer_fkey FOREIGN KEY (payer) REFERENCES accounts (id)
         );
         CREATE TABLE statements (
           id INTEGER PRIMARY KEY,
           account_id INTEGER NOT NULL,
           period TEXT NOT NULL
         );
         INSERT INTO accounts (id, holder) VALUES
           (10, 'Ada'), (20, 'Grace'), (30, 'Alan'), (40, 'Edsger');
         INSERT INTO transfers (id, payer, cents) VALUES
           (1, 10, 1500), (2, 20, 250), (3, 10, 9900), (4, 30, 120), (5, 40, 4000);
         INSERT INTO statements (id, account_id, period) VALUES
           (1, 10, '2026-01-31'), (2, 20, '2026-01-31'), (3, 10, '2026-02-28'),
           (4, 30, '2026-02-28');",
    );
    let discovery = discover(&path);
    assert_eq!(
        keys(&discovery),
        [
            "statements.account_id->accounts.id",
            "transfers.payer->accounts.id",
        ]
    );
    assert!(
        discovery.observations.is_empty(),
        "{:?}",
        discovery.observations
    );

    let payer = relationship(&discovery, "transfers.payer->accounts.id");
    assert_eq!(payer.kind, RelationshipKind::Declared);
    // SQLite keeps no foreign key name, even one the schema states.
    assert_eq!(payer.provenance, Provenance::Constraint { name: None });
    assert_eq!(payer.confidence, DECLARED_CONFIDENCE);
    assert_eq!(payer.cardinality, Cardinality::ManyToOne);
    assert!(
        payer.signals.name_similarity < NAME_SIMILARITY_FLOOR,
        "{payer:?}"
    );
    assert_eq!(payer.signals.value_overlap, 1.0);

    let account = relationship(&discovery, "statements.account_id->accounts.id");
    assert_eq!(account.kind, RelationshipKind::Inferred);
    assert_eq!(account.provenance, Provenance::Inference);
    assert_eq!(account.cardinality, Cardinality::ManyToOne);
    assert_eq!(account.signals.value_overlap, 1.0);
    assert!(account.confidence >= CONFIDENCE_FLOOR, "{account:?}");
    assert_no_pair_twice(&discovery);
}
