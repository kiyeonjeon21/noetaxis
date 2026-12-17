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
fn check_statement_refuses_what_the_client_check_refuses_and_sends_nothing() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.admin());
    let before = counts(&mut connection);

    for sql in [
        "DELETE FROM shop.customers",
        "UPDATE shop.customers SET city = 'Jeju'",
        "CREATE TABLE shop.scratch (id integer)",
        "SELECT 1; DELETE FROM shop.audit_log",
    ] {
        let error = connection.check_statement(sql).err();
        assert!(
            matches!(error, Some(Error::ReadOnly { .. })),
            "{sql}: {error:?}"
        );
    }
    assert!(matches!(
        connection.check_statement("  -- nothing\n").err(),
        Some(Error::Query { .. })
    ));
    // A read passes, and so does a write only the server's read-only
    // transaction refuses once it runs.
    assert!(
        connection
            .check_statement("SELECT id FROM shop.customers")
            .is_ok()
    );
    let through_a_function = "SELECT shop.record_audit('written through a function')";
    assert!(connection.check_statement(through_a_function).is_ok());
    assert_server_refusal(
        connection
            .execute(through_a_function, &QueryOptions::default())
            .err(),
        through_a_function,
    );

    // Nothing was run: the session still reads, and nothing changed.
    assert_eq!(counts(&mut connection), before);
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

/// Runs `statement` in a read-only transaction on a raw driver session of the
/// fixture's superuser, and returns how many tables named `relname` exist in
/// `shop` right after it, inside the same transaction, and after its rollback.
fn read_only_transaction_effect(
    server: &postgres_support::Server,
    statement: &str,
    relname: &str,
) -> (i64, i64) {
    let mut config = tokio_postgres::Config::new();
    config
        .host(&server.host)
        .port(server.port)
        .user(&server.user)
        .password(&server.password)
        .dbname(&server.dbname)
        .ssl_mode(tokio_postgres::config::SslMode::Disable);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (client, connection) = config.connect(tokio_postgres::NoTls).await.unwrap();
        let connection = tokio::spawn(connection);
        let tables = "SELECT count(*) FROM pg_catalog.pg_class c \
                      JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                      WHERE n.nspname = 'shop' AND c.relname = $1";
        client
            .batch_execute("START TRANSACTION READ ONLY")
            .await
            .unwrap();
        client.batch_execute(statement).await.unwrap();
        let inside: i64 = client.query_one(tables, &[&relname]).await.unwrap().get(0);
        client.batch_execute("ROLLBACK").await.unwrap();
        let after: i64 = client.query_one(tables, &[&relname]).await.unwrap().get(0);
        drop(client);
        connection.await.unwrap().unwrap();
        (inside, after)
    })
}

#[test]
fn explain_of_a_statement_that_is_not_a_query_is_refused_before_execution() {
    let Some(server) = server() else { return };

    // The server alone does not stop it: EXPLAIN ANALYZE of CREATE TABLE AS
    // creates and fills the table inside a read-only transaction, and only the
    // rollback removes it.
    assert_eq!(
        read_only_transaction_effect(
            server,
            "EXPLAIN (ANALYZE) CREATE TABLE shop.explain_probe AS SELECT 1 AS a",
            "explain_probe",
        ),
        (1, 0)
    );

    let mut connection = connect(&server.admin());
    let before = counts(&mut connection);
    let quoted = "EXPLAIN options cannot be written in double quotes, because a quoted \
                  ANALYZE runs the statement it explains";
    let not_a_query = "EXPLAIN can only explain a statement starting with SELECT, WITH, VALUES, TABLE, \
         not CREATE";
    for (sql, expected) in [
        (
            "EXPLAIN (\"analyze\") CREATE TABLE shop.explain_probe AS SELECT 1 AS a",
            quoted,
        ),
        (
            "EXPLAIN (U&\"analyze\") CREATE TABLE shop.explain_probe AS SELECT 1 AS a",
            quoted,
        ),
        (
            "EXPLAIN CREATE TABLE shop.explain_probe AS SELECT 1 AS a",
            not_a_query,
        ),
        (
            "EXPLAIN (COSTS false) CREATE MATERIALIZED VIEW shop.explain_probe AS SELECT 1 AS a",
            not_a_query,
        ),
    ] {
        match connection.execute(sql, &QueryOptions::default()) {
            // The client check's message, not the server's SQLSTATE 25006.
            Err(Error::ReadOnly { message }) => {
                assert_eq!(message, expected, "{sql}");
                assert!(!message.contains("SQLSTATE"), "{sql}: {message}");
            }
            Err(other) => panic!("{sql} was not refused by the client check: {other:?}"),
            Ok(_) => panic!("{sql} was not refused"),
        }
    }
    assert_eq!(counts(&mut connection), before);
    assert_eq!(
        text(
            &mut connection,
            "SELECT count(*)::text FROM pg_catalog.pg_class WHERE relname = 'explain_probe'"
        )
        .as_deref(),
        Some("0")
    );
    // EXPLAIN of a query still runs.
    assert!(text(&mut connection, "EXPLAIN (COSTS false) SELECT 1").is_some());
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
