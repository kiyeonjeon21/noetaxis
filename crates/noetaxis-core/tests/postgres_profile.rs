//! Profiling and relationship discovery run natively on the PostgreSQL
//! connector against the fixture server: every table of `shop` and `analytics`
//! is profiled, a column the server cannot compare is an observation, and a
//! missing privilege is [`Error::PermissionDenied`].
//!
//! `postgres_support` describes the server and when these tests skip or fail.

#![cfg(feature = "postgres")]

mod postgres_support;

use noetaxis_core::intelligence::{
    ColumnKind, ColumnProfile, ObservationKind, ProfileReport, Scalar, TableProfile, TopValue,
    discover_relationships, profile,
};
use noetaxis_core::postgres::{PostgresConnection, PostgresConnector};
use noetaxis_core::{Connection, Connector, Error, QueryOptions, SqlDialect};

use postgres_support::{READER_PASSWORD, Url, server};

fn connect(url: &Url) -> PostgresConnection {
    PostgresConnector::from_url("fixture", &url.build())
        .unwrap()
        .connect()
        .unwrap()
}

/// The profile of `schema`.`name`.
fn table<'a>(report: &'a ProfileReport, schema: &str, name: &str) -> &'a TableProfile {
    report
        .profiles
        .iter()
        .find(|profile| profile.table.schema().name() == schema && profile.table.name() == name)
        .unwrap_or_else(|| panic!("no profile of {schema}.{name}: {report:?}"))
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
fn every_table_of_the_fixture_is_profiled_natively() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.admin());
    assert_eq!(connection.dialect(), SqlDialect::Postgres);
    let report = profile(&mut connection, &QueryOptions::default()).unwrap();

    for (schema, name, rows, columns) in [
        ("shop", "customers", 4, 4),
        ("shop", "products", 3, 6),
        ("shop", "orders", 4, 4),
        ("shop", "OrderItems", 5, 4),
        ("shop", "audit_log", 2, 1),
        ("shop", "customer_orders", 4, 4),
        ("analytics", "events", 2500, 4),
        ("analytics", "type_samples", 5, 25),
    ] {
        let profile = table(&report, schema, name);
        assert_eq!(
            (profile.row_count, profile.column_count),
            (rows, columns),
            "{schema}.{name}"
        );
    }

    let customers = table(&report, "shop", "customers");
    assert_eq!(customers.columns.len(), 4);
    let city = column(customers, "city");
    assert_eq!(city.kind, ColumnKind::Text);
    assert_eq!((city.null_count, city.distinct_count), (1, 2));
    assert_eq!(city.top_values, top(&[("Seoul", 2), ("Busan", 1)]));
    let id = column(customers, "id");
    assert_eq!(id.declared_type.as_deref(), Some("integer"));
    assert_eq!(id.min, Some(Scalar::Integer(1)));
    assert_eq!(id.max, Some(Scalar::Integer(4)));
    // AVG of an integer is numeric on the server, read as double precision.
    assert_eq!(id.avg, Some(2.5));

    // MIN and MAX of a decimal column are the server's text, at its scale.
    let price = column(table(&report, "shop", "products"), "price");
    assert_eq!(price.kind, ColumnKind::Numeric);
    assert_eq!(price.min, Some(Scalar::Text("19.50".into())));
    assert_eq!(price.max, Some(Scalar::Text("189.00".into())));
    assert!((price.avg.unwrap() - 86.133_333_333_333_33).abs() < 1e-9);

    // Top values by count descending, then by value byte by byte.
    let kind = column(table(&report, "analytics", "events"), "kind");
    assert_eq!(
        kind.top_values,
        top(&[("click", 834), ("purchase", 833), ("view", 833)])
    );
    let samples = table(&report, "analytics", "type_samples");
    assert_eq!(
        column(samples, "label").top_values,
        top(&[("", 1), ("café", 1)])
    );
    let day = column(samples, "day");
    assert_eq!(day.kind, ColumnKind::Date);
    assert_eq!(day.min, Some(Scalar::Text("1970-01-01".into())));
    assert_eq!(day.max, Some(Scalar::Text("2026-03-01".into())));
}

/// `json` has no equality operator, so `COUNT(DISTINCT doc)` fails on the
/// server: the column is left out with an observation carrying the server's
/// message, and the rest of the table and the run go on.
#[test]
fn a_json_column_is_an_observation_and_the_run_succeeds() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.admin());
    let report = profile(&mut connection, &QueryOptions::default()).unwrap();

    let samples = table(&report, "analytics", "type_samples");
    assert_eq!(samples.column_count, 25);
    assert_eq!(samples.columns.len(), 24);
    assert!(samples.columns.iter().all(|column| column.name != "doc"));
    assert_eq!(column(samples, "docb").kind, ColumnKind::Text);

    let [observation] = report.observations.as_slice() else {
        panic!("{:?}", report.observations);
    };
    assert_eq!(observation.table, samples.table);
    assert_eq!(observation.column.as_deref(), Some("doc"));
    assert_eq!(observation.kind, ObservationKind::ColumnSkipped);
    assert!(
        observation.reason.contains("SQLSTATE 42883") && observation.reason.contains("json"),
        "{}",
        observation.reason
    );
    for leak in [
        server.password.as_str(),
        server.host.as_str(),
        "postgres://",
    ] {
        assert!(!observation.reason.contains(leak), "{}", observation.reason);
    }

    // The session stays usable after the failed statement.
    let relationships =
        discover_relationships(&mut connection, &report.profiles, &QueryOptions::default())
            .unwrap();
    let keys: Vec<String> = relationships.iter().map(|r| r.key()).collect();
    for key in [
        "orders.customer_id->customers.id",
        "events.customer_id->customers.id",
        "OrderItems.product_id->products.id",
    ] {
        assert!(keys.iter().any(|found| found == key), "{key}: {keys:?}");
    }
}

/// A missing privilege is [`Error::PermissionDenied`], which reads like a query
/// error and names the object and the SQLSTATE, and the session stays usable.
#[test]
fn a_missing_privilege_is_a_permission_error() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.reader());
    let error = connection
        .execute(
            "SELECT rolname FROM pg_catalog.pg_authid",
            &QueryOptions::default(),
        )
        .err()
        .unwrap();
    match &error {
        Error::PermissionDenied { message, .. } => {
            assert!(
                message.contains("pg_authid") && message.contains("SQLSTATE 42501"),
                "{message}"
            );
        }
        other => panic!("{other:?}"),
    }
    let text = error.to_string();
    assert!(
        text.starts_with("query failed: ") && text.contains("permission denied for table"),
        "{text}"
    );
    assert!(!text.contains(READER_PASSWORD), "{text}");

    let mut rows = connection
        .execute("SELECT 1 AS one", &QueryOptions::default())
        .unwrap();
    assert_eq!(rows.next().unwrap().unwrap().num_rows(), 1);
}
