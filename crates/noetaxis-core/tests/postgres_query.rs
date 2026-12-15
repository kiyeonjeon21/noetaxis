//! Plain-type query execution, batch bounds, capabilities and the server version
//! of the PostgreSQL connector, against the fixture server.
//!
//! `postgres_support` describes the server and when these tests skip or fail.

#![cfg(feature = "postgres")]

mod postgres_support;

use std::num::NonZeroUsize;
use std::sync::Arc;

use noetaxis_core::arrow::array::{
    Array, BooleanArray, Int16Array, Int32Array, Int64Array, StringArray,
};
use noetaxis_core::postgres::{PostgresConnection, PostgresConnector};
use noetaxis_core::{
    Capabilities, Capability, Connection, Connector, DataType, Error, Field, QueryOptions,
    RecordBatch, Schema, SchemaRef, Support,
};

use postgres_support::{Url, server};

fn connect(url: &Url) -> PostgresConnection {
    PostgresConnector::from_url("fixture", &url.build())
        .unwrap()
        .connect()
        .unwrap()
}

fn options(max_batch_rows: usize) -> QueryOptions {
    QueryOptions::with_max_batch_rows(NonZeroUsize::new(max_batch_rows).unwrap())
}

/// Runs `sql` and collects its schema and batches.
fn run(
    connection: &mut PostgresConnection,
    sql: &str,
    options: &QueryOptions,
) -> (SchemaRef, Vec<RecordBatch>) {
    let stream = connection.execute(sql, options).unwrap();
    let schema = stream.schema();
    let batches: Vec<RecordBatch> = stream.map(Result::unwrap).collect();
    for batch in &batches {
        assert_eq!(batch.schema(), schema);
    }
    (schema, batches)
}

/// The one batch of a small result.
fn single(connection: &mut PostgresConnection, sql: &str) -> (SchemaRef, RecordBatch) {
    let (schema, mut batches) = run(connection, sql, &QueryOptions::default());
    assert_eq!(batches.len(), 1, "{sql}");
    (schema, batches.remove(0))
}

fn column<T: 'static>(batch: &RecordBatch, index: usize) -> &T {
    batch.column(index).as_any().downcast_ref::<T>().unwrap()
}

fn texts(batch: &RecordBatch, index: usize) -> Vec<Option<&str>> {
    column::<StringArray>(batch, index).iter().collect()
}

fn nullable(fields: &[(&str, DataType)]) -> SchemaRef {
    Arc::new(Schema::new(
        fields
            .iter()
            .map(|(name, data_type)| Field::new(*name, data_type.clone(), true))
            .collect::<Vec<_>>(),
    ))
}

#[test]
fn text_and_integer_columns_with_nulls_have_exact_schema_and_values() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.reader());

    let (schema, batch) = single(
        &mut connection,
        "SELECT id, email, name, city FROM shop.customers ORDER BY id",
    );
    assert_eq!(
        schema,
        nullable(&[
            ("id", DataType::Int32),
            ("email", DataType::Utf8),
            ("name", DataType::Utf8),
            ("city", DataType::Utf8),
        ])
    );
    assert_eq!(
        column::<Int32Array>(&batch, 0).iter().collect::<Vec<_>>(),
        [Some(1), Some(2), Some(3), Some(4)]
    );
    assert_eq!(
        texts(&batch, 1),
        [
            Some("alice@example.com"),
            Some("bob@example.com"),
            Some("carol@example.com"),
            Some("dan@example.com"),
        ]
    );
    assert_eq!(
        texts(&batch, 2),
        [Some("Alice"), Some("Bob"), Some("Carol"), Some("Dan")]
    );
    assert_eq!(
        texts(&batch, 3),
        [Some("Seoul"), None, Some("Busan"), Some("Seoul")]
    );
    assert_eq!(batch.column(3).null_count(), 1);

    let (schema, batch) = single(
        &mut connection,
        "SELECT id, customer_id, status, note AS \"Order Note\" FROM shop.orders ORDER BY id",
    );
    assert_eq!(
        schema,
        nullable(&[
            ("id", DataType::Int64),
            ("customer_id", DataType::Int32),
            ("status", DataType::Utf8),
            ("Order Note", DataType::Utf8),
        ])
    );
    assert_eq!(
        column::<Int64Array>(&batch, 0).iter().collect::<Vec<_>>(),
        [Some(1001), Some(1002), Some(1003), Some(1004)]
    );
    assert_eq!(
        column::<Int32Array>(&batch, 1).iter().collect::<Vec<_>>(),
        [Some(1), Some(2), Some(1), Some(3)]
    );
    assert_eq!(
        texts(&batch, 2),
        [
            Some("shipped"),
            Some("pending"),
            Some("shipped"),
            Some("cancelled"),
        ]
    );
    assert_eq!(
        texts(&batch, 3),
        [
            Some("Leave at the door"),
            None,
            None,
            Some("Customer request")
        ]
    );

    let (schema, batch) = single(
        &mut connection,
        "SELECT order_id, product_id, quantity FROM shop.\"OrderItems\" \
         ORDER BY order_id, product_id",
    );
    assert_eq!(
        schema,
        nullable(&[
            ("order_id", DataType::Int64),
            ("product_id", DataType::Int32),
            ("quantity", DataType::Int16),
        ])
    );
    assert_eq!(
        column::<Int64Array>(&batch, 0).values().to_vec(),
        [1001, 1001, 1002, 1003, 1004]
    );
    assert_eq!(
        column::<Int32Array>(&batch, 1).values().to_vec(),
        [1, 2, 3, 2, 1]
    );
    assert_eq!(
        column::<Int16Array>(&batch, 2).values().to_vec(),
        [1, 2, 1, 1, 1]
    );

    let (schema, batch) = single(
        &mut connection,
        "SELECT active, description, 'x'::char(3) AS code, current_user AS who \
         FROM shop.products ORDER BY id",
    );
    assert_eq!(
        schema,
        nullable(&[
            ("active", DataType::Boolean),
            ("description", DataType::Utf8),
            ("code", DataType::Utf8),
            ("who", DataType::Utf8),
        ])
    );
    assert_eq!(
        column::<BooleanArray>(&batch, 0).iter().collect::<Vec<_>>(),
        [Some(true), Some(true), Some(false)]
    );
    assert_eq!(
        texts(&batch, 1),
        [Some("Mechanical keyboard"), None, Some("27 inch monitor")]
    );
    assert_eq!(texts(&batch, 2), [Some("x  "); 3]);
    assert_eq!(texts(&batch, 3), [Some("noetaxis_reader"); 3]);

    let (schema, batches) = run(
        &mut connection,
        "SELECT id FROM shop.customers WHERE false",
        &QueryOptions::default(),
    );
    assert_eq!(schema, nullable(&[("id", DataType::Int32)]));
    assert!(batches.is_empty());
}

#[test]
fn max_batch_rows_bounds_every_batch() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.reader());
    let sql = "SELECT id, payload FROM analytics.events ORDER BY id";

    for (bound, sizes) in [
        (1000, vec![1000, 1000, 500]),
        (700, vec![700, 700, 700, 400]),
        (2500, vec![2500]),
        (8192, vec![2500]),
    ] {
        let (schema, batches) = run(&mut connection, sql, &options(bound));
        assert_eq!(
            schema,
            nullable(&[("id", DataType::Int32), ("payload", DataType::Utf8)])
        );
        assert_eq!(
            batches
                .iter()
                .map(RecordBatch::num_rows)
                .collect::<Vec<_>>(),
            sizes,
            "bound {bound}"
        );
        let ids: Vec<i32> = batches
            .iter()
            .flat_map(|batch| column::<Int32Array>(batch, 0).values().to_vec())
            .collect();
        assert_eq!(ids, (1..=2500).collect::<Vec<_>>());
        let nulls: usize = batches
            .iter()
            .map(|batch| batch.column(1).null_count())
            .sum();
        assert_eq!(nulls, 2500 / 7);
    }

    let (_, batches) = run(
        &mut connection,
        "SELECT name FROM shop.customers ORDER BY id",
        &options(1),
    );
    assert_eq!(
        batches
            .iter()
            .map(RecordBatch::num_rows)
            .collect::<Vec<_>>(),
        [1, 1, 1, 1]
    );
}

#[test]
fn a_stream_dropped_early_leaves_the_connection_usable() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.reader());

    let mut stream = connection
        .execute("SELECT id FROM analytics.events ORDER BY id", &options(100))
        .unwrap();
    let first = stream.next().unwrap().unwrap();
    assert_eq!(first.num_rows(), 100);
    drop(stream);

    let (_, batch) = single(
        &mut connection,
        "SELECT count(*) AS n FROM analytics.events",
    );
    assert_eq!(column::<Int64Array>(&batch, 0).values().to_vec(), [2500]);
    let (_, batch) = single(&mut connection, "SHOW transaction_read_only");
    assert_eq!(texts(&batch, 0), [Some("on")]);
}

#[test]
fn capabilities_match_behavior_and_the_server_version_is_reported() {
    let Some(server) = server() else { return };
    let connector = PostgresConnector::from_url("fixture", &server.admin().build()).unwrap();
    let report = connector.capabilities();
    assert_eq!(
        report,
        Capabilities::supporting(&[
            Capability::MetadataDiscovery,
            Capability::QueryExecution,
            Capability::ResultStreaming,
        ])
    );
    let mut connection = connector.connect().unwrap();
    assert_eq!(connection.capabilities(), report);

    let cancel = connection.cancel_handle();
    match report.get(Capability::Cancellation) {
        Support::Supported => assert!(cancel.is_ok()),
        Support::Unsupported => assert!(
            matches!(
                cancel,
                Err(Error::Unsupported {
                    capability: Capability::Cancellation,
                    ref connector,
                }) if connector == "postgres"
            ),
            "{:?}",
            cancel.err()
        ),
    }

    // Query execution and result streaming: rows arrive in bounded batches.
    assert_eq!(report.get(Capability::QueryExecution), Support::Supported);
    assert_eq!(report.get(Capability::ResultStreaming), Support::Supported);
    let (_, batches) = run(
        &mut connection,
        "SELECT id FROM shop.customers ORDER BY id",
        &options(3),
    );
    assert_eq!(
        batches
            .iter()
            .map(RecordBatch::num_rows)
            .collect::<Vec<_>>(),
        [3, 1]
    );

    // Writes are unsupported: a write is refused before it runs.
    assert_eq!(report.get(Capability::Writes), Support::Unsupported);
    let write = connection
        .execute("DELETE FROM shop.audit_log", &QueryOptions::default())
        .err();
    assert!(matches!(write, Some(Error::ReadOnly { .. })), "{write:?}");

    // The server version the connection reports is the live server's.
    let (_, batch) = single(&mut connection, "SHOW server_version_num");
    let live_num = texts(&batch, 0)[0].unwrap().to_string();
    assert_eq!(connection.server_version_num().to_string(), live_num);
    assert_eq!(connection.server_version_num() / 10000, 18);
    let (_, batch) = single(&mut connection, "SHOW server_version");
    let live = texts(&batch, 0)[0].map(str::to_string);
    assert_eq!(connection.server_version(), live);
    assert!(
        connection
            .server_version()
            .is_some_and(|version| version.starts_with("18.")),
        "{:?}",
        connection.server_version()
    );

    // A read-only role reports the same.
    let reader = PostgresConnector::from_url("fixture", &server.reader().build()).unwrap();
    assert_eq!(reader.capabilities(), report);
    assert_eq!(reader.connect().unwrap().capabilities(), report);
}
