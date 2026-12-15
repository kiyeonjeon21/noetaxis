//! The two read-only layers of the PostgreSQL connector, against the fixture
//! server.
//!
//! The client-side refusals run on a superuser connection, so they hold even for
//! a role allowed to write; the server-side refusals also run on one, so they
//! show the read-only transaction refusing, not a missing privilege.
//! `postgres_support` describes the server and when these tests skip or fail.

#![cfg(feature = "postgres")]

mod postgres_support;

use noetaxis_core::arrow::array::{Array, Int64Array, StringArray};
use noetaxis_core::postgres::{PostgresConnection, PostgresConnector};
use noetaxis_core::{Connection, Connector, Error, QueryOptions, RecordBatch};

use postgres_support::{Url, server};

/// The fixture tables and their row counts, as `fixtures/postgres.sql` loads
/// them.
const TABLES: [(&str, i64); 6] = [
    ("shop.customers", 4),
    ("shop.products", 3),
    ("shop.orders", 4),
    ("shop.\"OrderItems\"", 5),
    ("shop.audit_log", 2),
    ("analytics.events", 2500),
];

fn connect(url: &Url) -> PostgresConnection {
    PostgresConnector::from_url("fixture", &url.build())
        .unwrap()
        .connect()
        .unwrap()
}

/// The one batch of a small result.
fn single(connection: &mut PostgresConnection, sql: &str) -> RecordBatch {
    let mut batches: Vec<RecordBatch> = connection
        .execute(sql, &QueryOptions::default())
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(batches.len(), 1, "{sql}");
    batches.remove(0)
}

fn text(connection: &mut PostgresConnection, sql: &str) -> Option<String> {
    let batch = single(connection, sql);
    let column = batch
        .column(0)
        .as_any()
        .downcast_ref::<StringArray>()
        .unwrap();
    assert_eq!(column.len(), 1);
    column.iter().next().flatten().map(str::to_string)
}

fn count(connection: &mut PostgresConnection, table: &str) -> i64 {
    let batch = single(connection, &format!("SELECT count(*) FROM {table}"));
    batch
        .column(0)
        .as_any()
        .downcast_ref::<Int64Array>()
        .unwrap()
        .value(0)
}

fn counts(connection: &mut PostgresConnection) -> Vec<(&'static str, i64)> {
    TABLES
        .iter()
        .map(|(table, _)| (*table, count(connection, table)))
        .collect()
}

/// The sequence's state, read on a separate connection of the read-only role.
fn sequence_state(server: &postgres_support::Server) -> Option<String> {
    let mut connection = connect(&server.reader());
    text(
        &mut connection,
        "SELECT pg_sequence_last_value('shop.ticket_numbers')::text",
    )
}

fn assert_server_refusal(error: Option<Error>, statement: &str) {
    match error {
        Some(Error::ReadOnly { message }) => {
            assert!(message.contains("SQLSTATE 25006"), "{statement}: {message}");
            assert!(
                message.contains("read-only transaction"),
                "{statement}: {message}"
            );
        }
        other => panic!("{statement} was not refused by the server: {other:?}"),
    }
}

#[test]
fn every_forbidden_action_is_refused_before_execution() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.admin());
    let before = counts(&mut connection);
    assert_eq!(before, TABLES.to_vec());

    for (action, sql) in [
        (
            "INSERT",
            "INSERT INTO shop.customers (id, email, name) VALUES (9, 'x@y', 'X')",
        ),
        ("UPDATE", "UPDATE shop.customers SET city = 'Jeju'"),
        ("DELETE", "DELETE FROM shop.orders"),
        ("CREATE", "CREATE TABLE shop.scratch (id integer)"),
        (
            "ALTER",
            "ALTER TABLE shop.customers ADD COLUMN extra integer",
        ),
        ("DROP", "DROP TABLE shop.audit_log"),
        ("TRUNCATE", "TRUNCATE shop.audit_log"),
        ("COPY ... FROM", "COPY shop.audit_log FROM STDIN"),
        ("SET", "SET default_transaction_read_only = off"),
        ("multi-statement", "SELECT 1; DELETE FROM shop.audit_log"),
    ] {
        let error = connection.execute(sql, &QueryOptions::default()).err();
        assert!(
            matches!(error, Some(Error::ReadOnly { .. })),
            "{action}: {error:?}"
        );
    }

    assert_eq!(counts(&mut connection), before);
    assert_eq!(
        text(&mut connection, "SHOW default_transaction_read_only").as_deref(),
        Some("on")
    );
    assert_eq!(
        text(
            &mut connection,
            "SELECT count(*)::text FROM pg_catalog.pg_class WHERE relname = 'scratch'"
        )
        .as_deref(),
        Some("0")
    );
}

#[test]
fn the_read_only_transaction_refuses_a_write_the_client_check_accepts() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.admin());
    let before = counts(&mut connection);
    let sequence = sequence_state(server);

    assert_eq!(
        text(&mut connection, "SHOW default_transaction_read_only").as_deref(),
        Some("on")
    );
    assert_eq!(
        text(
            &mut connection,
            "SELECT current_setting('default_transaction_read_only')"
        )
        .as_deref(),
        Some("on")
    );
    assert_eq!(
        text(&mut connection, "SHOW transaction_read_only").as_deref(),
        Some("on")
    );

    for statement in [
        "SELECT shop.record_audit('written through a function')",
        "SELECT nextval('shop.ticket_numbers')",
    ] {
        let error = connection
            .execute(statement, &QueryOptions::default())
            .err();
        assert_server_refusal(error, statement);
    }

    assert_eq!(counts(&mut connection), before);
    assert_eq!(sequence_state(server), sequence);
}

#[test]
fn a_session_setting_changed_by_a_function_does_not_outlive_the_query() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.admin());
    let before = counts(&mut connection);

    // The client-side check accepts it: it is a single SELECT without a write keyword.
    assert_eq!(
        text(
            &mut connection,
            "SELECT set_config('default_transaction_read_only', 'off', false)"
        )
        .as_deref(),
        Some("off")
    );

    // The rollback that ended the query undid the change.
    assert_eq!(
        text(&mut connection, "SHOW default_transaction_read_only").as_deref(),
        Some("on")
    );
    let statement = "SELECT shop.record_audit('after set_config')";
    let error = connection
        .execute(statement, &QueryOptions::default())
        .err();
    assert_server_refusal(error, statement);
    assert_eq!(counts(&mut connection), before);
}
