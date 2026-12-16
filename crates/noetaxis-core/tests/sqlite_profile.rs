//! Profiling and relationship discovery run natively on the read-only SQLite
//! connector: column kinds from the first non-null value of each column, counts
//! and ranges, BLOB top values in hexadecimal, a column of mixed storage classes,
//! and a column that cannot be read reported as an observation.
//!
//! These tests read `fixtures/sample.db`; every database they build lives under
//! `CARGO_TARGET_TMPDIR`.

#![cfg(feature = "sqlite")]

use std::fs;
use std::path::{Path, PathBuf};

use noetaxis_core::intelligence::{
    ColumnKind, ColumnProfile, ObservationKind, ProfileReport, Scalar, TableProfile, TopValue,
    discover_relationships, profile,
};
use noetaxis_core::sqlite::{SqliteConnection, SqliteConnector};
use noetaxis_core::{Connection, Connector, QueryOptions, SourceConfig, SourceKind, SqlDialect};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample.db")
}

/// A fresh path under the target tmp dir, with any leftover from a previous run
/// removed.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("noetaxis-core-sqlite-profile");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    if path.exists() {
        fs::remove_file(&path).unwrap();
    }
    path
}

fn connect(path: &Path) -> SqliteConnection {
    let config = SourceConfig::new("sample", SourceKind::Sqlite, path.to_str().unwrap()).unwrap();
    SqliteConnector::from_config(config)
        .unwrap()
        .connect()
        .unwrap()
}

/// A database at `name` under the scratch directory, built by `sql`.
fn build(name: &str, sql: &str) -> PathBuf {
    let path = scratch(name);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(sql).unwrap();
    db.close().unwrap();
    path
}

fn table<'a>(report: &'a ProfileReport, name: &str) -> &'a TableProfile {
    report
        .profiles
        .iter()
        .find(|profile| profile.table.name() == name)
        .unwrap_or_else(|| panic!("no profile of {name}: {report:?}"))
}

fn column<'a>(profile: &'a TableProfile, name: &str) -> &'a ColumnProfile {
    profile
        .columns
        .iter()
        .find(|column| column.name == name)
        .unwrap_or_else(|| panic!("no column {name}: {profile:?}"))
}

fn top(values: &[(&str, u64)]) -> Vec<TopValue> {
    values
        .iter()
        .map(|(value, count)| TopValue {
            value: (*value).to_string(),
            count: *count,
        })
        .collect()
}

#[test]
fn the_connection_speaks_the_sqlite_dialect() {
    assert_eq!(connect(&fixture()).dialect(), SqlDialect::Sqlite);
}

#[test]
fn sample_db_is_profiled_natively_with_kinds_counts_and_ranges() {
    let mut connection = connect(&fixture());
    let report = profile(&mut connection, &QueryOptions::default()).unwrap();
    assert!(report.observations.is_empty(), "{report:?}");
    let names: Vec<&str> = report.profiles.iter().map(|p| p.table.name()).collect();
    assert_eq!(
        names,
        ["Customers", "OrderItems", "Orders", "Products", "Shipments"]
    );

    let customers = table(&report, "Customers");
    assert_eq!((customers.row_count, customers.column_count), (4, 6));
    assert_eq!(customers.columns.len(), 6);
    let id = column(customers, "Customer ID");
    assert_eq!(id.kind, ColumnKind::Numeric);
    assert_eq!(id.declared_type.as_deref(), Some("INTEGER"));
    assert_eq!((id.null_count, id.distinct_count), (0, 4));
    assert_eq!(id.min, Some(Scalar::Integer(1)));
    assert_eq!(id.max, Some(Scalar::Integer(4)));
    assert_eq!(id.avg, Some(2.5));

    let display = column(customers, "Display Name");
    assert_eq!(display.kind, ColumnKind::Text);
    assert_eq!((display.null_count, display.distinct_count), (1, 3));
    assert_eq!(display.null_percent, 25.0);
    assert_eq!(
        display.top_values,
        top(&[("", 1), ("Ada Lovelace", 1), ("Edsger Dijkstra", 1)])
    );

    // BOOLEAN holds integers in SQLite.
    let active = column(customers, "is_active");
    assert_eq!(active.kind, ColumnKind::Numeric);
    assert_eq!(
        (active.min.clone(), active.max.clone()),
        (Some(Scalar::Integer(0)), Some(Scalar::Integer(1)))
    );
    assert_eq!(active.avg, Some(0.75));

    // TIMESTAMP holds text in SQLite.
    let created = column(customers, "created_at");
    assert_eq!(created.kind, ColumnKind::Text);
    assert_eq!(created.null_count, 1);

    // DECIMAL holds an integral value as INTEGER next to REAL values.
    let total = column(table(&report, "Orders"), "total");
    assert_eq!(total.kind, ColumnKind::Numeric);
    assert_eq!((total.null_count, total.distinct_count), (1, 3));
    assert_eq!(total.min, Some(Scalar::Integer(12)));
    assert_eq!(total.max, Some(Scalar::Float(48.95)));

    let region = column(table(&report, "Orders"), "region");
    assert_eq!(region.top_values, top(&[("EU", 2), ("APAC", 1), ("US", 1)]));
}

/// A BLOB column is of kind `other`, and its top values are the hexadecimal
/// digits of each value, so no invalid UTF-8 reaches the connector.
#[test]
fn blob_top_values_are_written_in_hexadecimal() {
    let mut connection = connect(&fixture());
    let report = profile(&mut connection, &QueryOptions::default()).unwrap();
    let products = table(&report, "Products");
    assert_eq!((products.row_count, products.column_count), (3, 4));
    let thumbnail = column(products, "thumbnail");
    assert_eq!(thumbnail.kind, ColumnKind::Other);
    assert_eq!(thumbnail.declared_type.as_deref(), Some("BLOB"));
    assert_eq!((thumbnail.null_count, thumbnail.distinct_count), (1, 2));
    assert_eq!(
        thumbnail.top_values,
        top(&[("00FF10", 1), ("89504E470D0A1A0A", 1)])
    );
}

/// `Customers.notes` holds NULL, TEXT, INTEGER and REAL: its first non-null
/// value is TEXT, so it is a text column, and every value reads as text.
#[test]
fn a_column_of_mixed_storage_classes_is_profiled_as_text() {
    let mut connection = connect(&fixture());
    let report = profile(&mut connection, &QueryOptions::default()).unwrap();
    let notes = column(table(&report, "Customers"), "notes");
    assert_eq!(notes.kind, ColumnKind::Text);
    assert_eq!(notes.declared_type, None);
    assert_eq!((notes.null_count, notes.distinct_count), (1, 3));
    assert_eq!(
        notes.top_values,
        top(&[("3.5", 1), ("42", 1), ("prefers email", 1)])
    );
}

#[test]
fn relationships_are_discovered_natively() {
    let mut connection = connect(&fixture());
    let report = profile(&mut connection, &QueryOptions::default()).unwrap();
    let relationships =
        discover_relationships(&mut connection, &report.profiles, &QueryOptions::default())
            .unwrap();
    let keys: Vec<String> = relationships.iter().map(|r| r.key()).collect();
    assert_eq!(
        keys,
        [
            "OrderItems.order_id->Orders.id",
            "OrderItems.sku->Products.sku",
            "Orders.Customer ID->Customers.Customer ID",
            "Shipments.order_id->Orders.id",
        ]
    );
    assert!(relationships.iter().all(|r| r.signals.value_overlap == 1.0));
}

/// An empty table and a column with no non-null value are profiled; a text
/// value that is not valid UTF-8 fails the statement that reads every column,
/// so each column is read on its own and only that one is left out.
#[test]
fn a_column_that_cannot_be_read_is_an_observation_and_the_rest_is_profiled() {
    let path = build(
        "unreadable-column.db",
        "CREATE TABLE empty (id INTEGER, amount DECIMAL(10,2));
         CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT, missing DECIMAL(10,2));
         INSERT INTO notes (id, body) VALUES (1, CAST(x'FF00' AS TEXT)), (2, 'ok');",
    );
    let mut connection = connect(&path);
    let report = profile(&mut connection, &QueryOptions::default()).unwrap();

    let empty = table(&report, "empty");
    assert_eq!((empty.row_count, empty.column_count), (0, 2));
    assert_eq!(empty.columns.len(), 2, "{report:#?}");
    assert!(empty.columns.iter().all(|c| c.null_percent == 0.0));
    // With no value to type it by, a column is typed as the connector types an
    // empty result: Float64 for a declared fractional type, Null otherwise.
    assert_eq!(column(empty, "id").kind, ColumnKind::Other);
    let amount = column(empty, "amount");
    assert_eq!(amount.kind, ColumnKind::Numeric);
    assert_eq!(
        (amount.min.clone(), amount.max.clone(), amount.avg),
        (None, None, None)
    );

    let notes = table(&report, "notes");
    assert_eq!((notes.row_count, notes.column_count), (2, 3));
    let names: Vec<&str> = notes.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["id", "missing"]);
    assert_eq!(column(notes, "missing").null_count, 2);

    let [observation] = report.observations.as_slice() else {
        panic!("{report:?}");
    };
    assert_eq!(observation.table.name(), "notes");
    assert_eq!(observation.column.as_deref(), Some("body"));
    assert_eq!(observation.kind, ObservationKind::ColumnSkipped);
    assert!(
        observation.reason.contains("not valid UTF-8"),
        "{}",
        observation.reason
    );
}
