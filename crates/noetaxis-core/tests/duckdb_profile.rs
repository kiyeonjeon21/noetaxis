//! Profiling and relationship discovery on the DuckDB connector: the DuckDB
//! dialect sends exactly the statements of the generic dialect, so the values
//! are those the engine reported before dialects existed.
//!
//! The tests read `tests/fixtures/warehouse.duckdb` and the frozen CSV files in
//! `/fixtures/data` in place, and write nothing.

#![cfg(feature = "duckdb")]

use std::path::{Path, PathBuf};

use noetaxis_core::duckdb::{DuckDbConnection, DuckDbConnector};
use noetaxis_core::intelligence::{
    ColumnKind, ColumnProfile, ProfileReport, Scalar, TableProfile, TopValue,
    discover_relationships, profile,
};
use noetaxis_core::{
    CancelHandle, Capabilities, Connection, Connector, QueryOptions, RecordBatchStream, Result,
    SourceConfig, SourceKind, SourceMetadata, SqlDialect,
};

/// A CSV file of the frozen oracle inputs.
fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/data")
        .join(name)
}

fn warehouse() -> DuckDbConnection {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/warehouse.duckdb");
    let config = SourceConfig::new("data", SourceKind::DuckDb, path.to_str().unwrap()).unwrap();
    DuckDbConnector::from_config(config)
        .unwrap()
        .connect()
        .unwrap()
}

fn csv_files() -> DuckDbConnection {
    let configs = ["users.csv", "payments.csv", "events.csv"]
        .into_iter()
        .map(|name| {
            SourceConfig::new("data", SourceKind::File, data(name).to_str().unwrap()).unwrap()
        })
        .collect();
    DuckDbConnector::from_configs(configs)
        .unwrap()
        .connect()
        .unwrap()
}

/// A connection that records every statement it runs and may report another
/// dialect than the connection it wraps.
struct Recording {
    inner: DuckDbConnection,
    dialect: SqlDialect,
    executed: Vec<String>,
}

impl Recording {
    fn new(inner: DuckDbConnection, dialect: SqlDialect) -> Self {
        Self {
            inner,
            dialect,
            executed: Vec::new(),
        }
    }
}

impl Connection for Recording {
    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    fn discover(&self) -> Result<SourceMetadata> {
        self.inner.discover()
    }

    fn execute(
        &mut self,
        sql: &str,
        options: &QueryOptions,
    ) -> Result<Box<dyn RecordBatchStream + '_>> {
        self.executed.push(sql.to_string());
        self.inner.execute(sql, options)
    }

    fn cancel_handle(&self) -> Result<CancelHandle> {
        self.inner.cancel_handle()
    }

    fn dialect(&self) -> SqlDialect {
        self.dialect
    }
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

/// Profiles and discovers on `connect()` in the DuckDB and the generic
/// dialect, asserts both send the same statements and find the same, and
/// returns the DuckDB report.
fn same_as_generic(connect: fn() -> DuckDbConnection) -> ProfileReport {
    let options = QueryOptions::default();
    let mut native = Recording::new(connect(), SqlDialect::DuckDb);
    assert_eq!(native.inner.dialect(), SqlDialect::DuckDb);
    let report = profile(&mut native, &options).unwrap();
    let relationships = discover_relationships(&mut native, &report.profiles, &options).unwrap();

    let mut generic = Recording::new(connect(), SqlDialect::Generic);
    let generic_report = profile(&mut generic, &options).unwrap();
    let generic_relationships =
        discover_relationships(&mut generic, &generic_report.profiles, &options).unwrap();

    assert_eq!(native.executed, generic.executed);
    assert!(native.executed.iter().any(|sql| sql.ends_with(" LIMIT 0")));
    assert_eq!(report, generic_report);
    assert_eq!(relationships, generic_relationships);
    assert!(report.observations.is_empty(), "{report:?}");
    report
}

#[test]
fn a_duckdb_database_is_profiled_with_the_generic_statements() {
    let report = same_as_generic(warehouse);
    let names: Vec<&str> = report.profiles.iter().map(|p| p.table.name()).collect();
    assert_eq!(names, ["orders", "shipped_orders"]);

    let orders = table(&report, "orders");
    assert_eq!((orders.row_count, orders.column_count), (6, 5));
    let order_id = column(orders, "order_id");
    assert_eq!(order_id.kind, ColumnKind::Numeric);
    assert_eq!(order_id.declared_type.as_deref(), Some("BIGINT"));
    assert_eq!(order_id.min, Some(Scalar::Integer(1001)));
    assert_eq!(order_id.max, Some(Scalar::Integer(1006)));
    assert_eq!(order_id.avg, Some(1003.5));

    let amount = column(orders, "amount");
    assert_eq!((amount.null_count, amount.distinct_count), (1, 5));
    assert_eq!(amount.min, Some(Scalar::Float(7.25)));
    assert_eq!(amount.max, Some(Scalar::Float(99.99)));

    let customer = column(orders, "customer");
    assert_eq!(
        customer.top_values,
        top(&[
            ("Alice", 2),
            ("Bob", 1),
            ("Carol", 1),
            ("Dan", 1),
            ("Erin", 1)
        ])
    );

    let ordered_on = column(orders, "ordered_on");
    assert_eq!(ordered_on.kind, ColumnKind::Date);
    assert_eq!(ordered_on.min, Some(Scalar::Text("2026-01-03".into())));
    assert_eq!(ordered_on.max, Some(Scalar::Text("2026-01-07".into())));

    let shipped = column(orders, "shipped");
    assert_eq!(shipped.kind, ColumnKind::Boolean);
    assert_eq!(shipped.top_values, top(&[("true", 4), ("false", 2)]));

    let view = table(&report, "shipped_orders");
    assert_eq!((view.row_count, view.column_count), (4, 3));
}

#[test]
fn csv_files_are_profiled_and_related_with_the_generic_statements() {
    let report = same_as_generic(csv_files);
    let users = table(&report, "users");
    assert_eq!((users.row_count, users.column_count), (5, 3));
    assert_eq!(
        column(users, "plan").top_values,
        top(&[("paid", 3), ("free", 2)])
    );

    let amount = column(table(&report, "payments"), "amount");
    assert_eq!(amount.kind, ColumnKind::Numeric);
    assert_eq!(amount.min, Some(Scalar::Float(7.25)));
    assert_eq!(amount.max, Some(Scalar::Float(99.99)));
    assert_eq!(amount.avg, Some(35.7175));

    let mut connection = csv_files();
    let profiles = profile(&mut connection, &QueryOptions::default())
        .unwrap()
        .profiles;
    let keys: Vec<String> =
        discover_relationships(&mut connection, &profiles, &QueryOptions::default())
            .unwrap()
            .iter()
            .map(|relationship| relationship.key())
            .collect();
    assert!(
        keys.iter().any(|key| key == "payments.user_id->users.id"),
        "{keys:?}"
    );
}
