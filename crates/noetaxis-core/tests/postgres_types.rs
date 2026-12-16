//! The PostgreSQL to Arrow type mapping of the PostgreSQL connector against the
//! fixture server: the Arrow type, field metadata and exact values of every
//! mapped type, the refusal of values without an exact Arrow value, unsupported
//! types, the session time zone and bounded streaming of these types.
//!
//! `postgres_support` describes the server and when these tests skip or fail.

#![cfg(feature = "postgres")]

mod postgres_support;

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::Arc;

use noetaxis_core::arrow::array::types::IntervalMonthDayNanoType;
use noetaxis_core::arrow::array::{
    Array, BinaryArray, BooleanArray, Date32Array, Decimal128Array, Float32Array, Float64Array,
    Int16Array, Int32Array, Int64Array, IntervalMonthDayNanoArray, ListArray, StringArray,
    Time64MicrosecondArray, TimestampMicrosecondArray,
};
use noetaxis_core::arrow::schema::{IntervalUnit, TimeUnit};
use noetaxis_core::postgres::{POSTGRES_TYPE_METADATA_KEY, PostgresConnection, PostgresConnector};
use noetaxis_core::{
    Connection, Connector, DataType, Error, Field, QueryOptions, RecordBatch, Schema, SchemaRef,
};

use postgres_support::{Url, server};

/// 2026-03-01 09:30:00.123456 as microseconds since the Unix epoch.
const WALL_CLOCK_MICROS: i64 = 1_772_357_400_123_456;

/// 2026-03-01 09:30:00.123456+09 as microseconds since the Unix epoch.
const INSTANT_MICROS: i64 = 1_772_325_000_123_456;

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
    let stream = connection
        .execute(sql, options)
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
    let schema = stream.schema();
    let batches: Vec<RecordBatch> = stream
        .map(|batch| batch.unwrap_or_else(|error| panic!("{sql}: {error}")))
        .collect();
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

/// The [`Error::Conversion`] of `sql`, from `execute` or from its stream, as
/// its column and message.
fn conversion(connection: &mut PostgresConnection, sql: &str) -> (String, String) {
    let error = match connection.execute(sql, &QueryOptions::default()) {
        Err(error) => error,
        Ok(stream) => stream
            .filter_map(Result::err)
            .next()
            .unwrap_or_else(|| panic!("{sql} succeeded")),
    };
    match error {
        Error::Conversion { column, message } => (column, message),
        other => panic!("{sql}: expected a conversion error, got {other:?}"),
    }
}

/// The `CAST(... AS text)` expression a refusal message advises.
fn advised_cast(message: &str) -> &str {
    let start = message
        .find("CAST(")
        .unwrap_or_else(|| panic!("no CAST in {message}"));
    let end = message[start..]
        .find(" AS text)")
        .unwrap_or_else(|| panic!("no CAST in {message}"))
        + start
        + " AS text)".len();
    &message[start..end]
}

/// Runs the cast a refusal of `sql` advises over the refused result, and
/// returns the texts it reads.
fn texts_through_cast(
    connection: &mut PostgresConnection,
    sql: &str,
    message: &str,
) -> Vec<Option<String>> {
    let cast = advised_cast(message);
    let (schema, batch) = single(
        connection,
        &format!("SELECT {cast} AS text_value FROM ({sql}) AS refused"),
    );
    assert_eq!(schema.field(0).data_type(), &DataType::Utf8);
    texts(&batch, 0)
}

fn column<T: 'static>(batch: &RecordBatch, index: usize) -> &T {
    batch
        .column(index)
        .as_any()
        .downcast_ref::<T>()
        .unwrap_or_else(|| {
            panic!(
                "column {index} is {}, not {}",
                batch.column(index).data_type(),
                std::any::type_name::<T>()
            )
        })
}

fn texts(batch: &RecordBatch, index: usize) -> Vec<Option<String>> {
    column::<StringArray>(batch, index)
        .iter()
        .map(|value| value.map(str::to_string))
        .collect()
}

fn owned(values: &[Option<&str>]) -> Vec<Option<String>> {
    values
        .iter()
        .map(|value| value.map(str::to_string))
        .collect()
}

/// A nullable field holding the PostgreSQL type name `metadata`.
fn tagged(name: &str, data_type: DataType, metadata: &str) -> Field {
    Field::new(name, data_type, true).with_metadata(HashMap::from([(
        POSTGRES_TYPE_METADATA_KEY.to_string(),
        metadata.to_string(),
    )]))
}

fn list_of(item: Field) -> DataType {
    DataType::List(Arc::new(item))
}

fn utc() -> DataType {
    DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into()))
}

/// The elements of each list of an `Int32` list column.
fn int_lists(batch: &RecordBatch, index: usize) -> Vec<Option<Vec<Option<i32>>>> {
    column::<ListArray>(batch, index)
        .iter()
        .map(|list| {
            list.map(|values| {
                values
                    .as_any()
                    .downcast_ref::<Int32Array>()
                    .unwrap()
                    .iter()
                    .collect()
            })
        })
        .collect()
}

/// The text of a `Decimal128` value at `scale`, as PostgreSQL prints it.
fn decimal_text(unscaled: i128, scale: usize) -> String {
    let digits = format!("{:0>width$}", unscaled.unsigned_abs(), width = scale + 1);
    let (whole, fraction) = digits.split_at(digits.len() - scale);
    let sign = if unscaled < 0 { "-" } else { "" };
    if scale == 0 {
        format!("{sign}{whole}")
    } else {
        format!("{sign}{whole}.{fraction}")
    }
}

#[test]
fn every_mapped_type_has_its_arrow_type_metadata_and_exact_values() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.reader());
    let (schema, batch) = single(
        &mut connection,
        "SELECT * FROM analytics.type_samples ORDER BY id",
    );

    let numeric = |name| tagged(name, DataType::Utf8, "numeric");
    let plain = |name, data_type| Field::new(name, data_type, true);
    assert_eq!(
        schema,
        Arc::new(Schema::new(vec![
            plain("id", DataType::Int32),
            plain("flag", DataType::Boolean),
            plain("small", DataType::Int16),
            plain("medium", DataType::Int32),
            plain("large", DataType::Int64),
            plain("ratio", DataType::Float32),
            plain("measure", DataType::Float64),
            plain("price", DataType::Decimal128(10, 2)),
            numeric("amount"),
            numeric("wide"),
            plain("label", DataType::Utf8),
            plain("code", DataType::Utf8),
            plain("fixed", DataType::Utf8),
            plain("payload", DataType::Binary),
            plain("day", DataType::Date32),
            plain("clock", DataType::Time64(TimeUnit::Microsecond)),
            plain("moment", DataType::Timestamp(TimeUnit::Microsecond, None)),
            plain("instant", utc()),
            plain("span", DataType::Interval(IntervalUnit::MonthDayNano)),
            tagged("token", DataType::Utf8, "uuid"),
            tagged("doc", DataType::Utf8, "json"),
            tagged("docb", DataType::Utf8, "jsonb"),
            tagged("status", DataType::Utf8, "order_status"),
            plain("counts", list_of(Field::new("item", DataType::Int32, true))),
            plain("tags", list_of(Field::new("item", DataType::Utf8, true))),
        ]))
    );
    assert_eq!(batch.num_rows(), 5);

    assert_eq!(
        column::<Int32Array>(&batch, 0).values().to_vec(),
        [1, 2, 3, 4, 5]
    );
    assert_eq!(
        column::<BooleanArray>(&batch, 1).iter().collect::<Vec<_>>(),
        [Some(true), None, Some(false), None, None]
    );
    assert_eq!(
        column::<Int16Array>(&batch, 2).iter().collect::<Vec<_>>(),
        [Some(i16::MIN), None, Some(0), None, None]
    );
    assert_eq!(
        column::<Int32Array>(&batch, 3).iter().collect::<Vec<_>>(),
        [Some(i32::MAX), None, Some(-1), None, None]
    );
    assert_eq!(
        column::<Int64Array>(&batch, 4).iter().collect::<Vec<_>>(),
        [Some(i64::MIN), None, Some(0), None, None]
    );

    let ratio = column::<Float32Array>(&batch, 5);
    assert_eq!(ratio.value(0), 1.5);
    assert!(ratio.is_null(1));
    assert!(ratio.value(2).is_nan());
    assert_eq!(ratio.value(3), f32::INFINITY);
    assert_eq!(ratio.value(4), f32::NEG_INFINITY);
    assert_eq!(ratio.null_count(), 1);
    let measure = column::<Float64Array>(&batch, 6);
    assert_eq!(measure.value(0), -2.25);
    assert!(measure.is_null(1));
    assert!(measure.value(2).is_nan());
    assert_eq!(measure.value(3), f64::INFINITY);
    assert_eq!(measure.value(4), f64::NEG_INFINITY);
    assert_eq!(measure.null_count(), 1);

    let price = column::<Decimal128Array>(&batch, 7);
    assert_eq!((price.precision(), price.scale()), (10, 2));
    assert_eq!(
        price.iter().collect::<Vec<_>>(),
        [Some(4990), None, Some(-5), None, None]
    );
    assert_eq!(
        texts(&batch, 8),
        owned(&[
            Some("123.4500"),
            None,
            Some("NaN"),
            Some("Infinity"),
            Some("-Infinity")
        ])
    );
    assert_eq!(
        texts(&batch, 9),
        owned(&[
            Some("1234567890123456789012345678901234567890.0123456789"),
            None,
            Some("-0.0000000001"),
            None,
            None
        ])
    );
    assert_eq!(
        texts(&batch, 10),
        owned(&[Some("caf\u{e9}"), None, Some(""), None, None])
    );
    assert_eq!(
        texts(&batch, 11),
        owned(&[Some("AB-12"), None, Some(""), None, None])
    );
    assert_eq!(
        texts(&batch, 12),
        owned(&[Some("xy  "), None, Some("    "), None, None])
    );
    assert_eq!(
        column::<BinaryArray>(&batch, 13).iter().collect::<Vec<_>>(),
        [
            Some(&[0x00, 0xff, 0x10][..]),
            None,
            Some(&[][..]),
            None,
            None
        ]
    );
    assert_eq!(
        column::<Date32Array>(&batch, 14).iter().collect::<Vec<_>>(),
        [Some(20_513), None, Some(0), None, None]
    );
    assert_eq!(
        column::<Time64MicrosecondArray>(&batch, 15)
            .iter()
            .collect::<Vec<_>>(),
        [Some(49_530_123_456), None, Some(0), None, None]
    );
    assert_eq!(
        column::<TimestampMicrosecondArray>(&batch, 16)
            .iter()
            .collect::<Vec<_>>(),
        [Some(WALL_CLOCK_MICROS), None, Some(0), None, None]
    );
    assert_eq!(
        column::<TimestampMicrosecondArray>(&batch, 17)
            .iter()
            .collect::<Vec<_>>(),
        [
            Some(INSTANT_MICROS),
            None,
            Some(946_684_799_999_999),
            None,
            None
        ]
    );
    assert_eq!(
        column::<IntervalMonthDayNanoArray>(&batch, 18)
            .iter()
            .collect::<Vec<_>>(),
        [
            Some(IntervalMonthDayNanoType::make_value(
                14,
                3,
                14_706_789_000_000
            )),
            None,
            Some(IntervalMonthDayNanoType::make_value(0, -1, -1000)),
            None,
            None
        ]
    );
    assert_eq!(
        texts(&batch, 19),
        owned(&[
            Some("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11"),
            None,
            Some("00000000-0000-0000-0000-000000000000"),
            None,
            None
        ])
    );
    // json keeps the text as written, jsonb is the server's normalized text.
    assert_eq!(
        texts(&batch, 20),
        owned(&[
            Some("{\"b\": 1,  \"a\": [true, null]}"),
            None,
            Some("null"),
            None,
            None
        ])
    );
    assert_eq!(
        texts(&batch, 21),
        owned(&[
            Some("{\"a\": [true, null], \"b\": 1}"),
            None,
            Some("[]"),
            None,
            None
        ])
    );
    assert_eq!(
        texts(&batch, 22),
        owned(&[Some("shipped"), None, Some("pending"), None, None])
    );
    assert_eq!(
        int_lists(&batch, 23),
        [
            Some(vec![Some(1), None, Some(3)]),
            None,
            Some(Vec::new()),
            None,
            None
        ]
    );
    let tags: Vec<Option<Vec<Option<String>>>> = column::<ListArray>(&batch, 24)
        .iter()
        .map(|list| {
            list.map(|values| {
                values
                    .as_any()
                    .downcast_ref::<StringArray>()
                    .unwrap()
                    .iter()
                    .map(|value| value.map(str::to_string))
                    .collect()
            })
        })
        .collect();
    assert_eq!(
        tags,
        [
            Some(owned(&[Some("a"), None, Some("c d")])),
            None,
            Some(owned(&[None])),
            None,
            None
        ]
    );
}

#[test]
fn every_value_matches_the_text_the_server_prints() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.reader());

    // Numerics of many weights, scales and signs read as text, compared with the
    // server's own rendering.
    let (schema, batches) = run(
        &mut connection,
        "SELECT v, v::text AS t FROM (\
           SELECT (g::numeric / 7) * power(10::numeric, g % 41 - 20) AS v \
           FROM generate_series(-600, 600) AS g \
           UNION ALL SELECT 0::numeric UNION ALL SELECT 0.000::numeric \
           UNION ALL SELECT 10000::numeric UNION ALL SELECT 100000000.00000001 \
         ) AS s",
        &QueryOptions::default(),
    );
    assert_eq!(schema.field(0).data_type(), &DataType::Utf8);
    let mut checked = 0;
    for batch in &batches {
        let (values, rendered) = (texts(batch, 0), texts(batch, 1));
        assert_eq!(values, rendered);
        checked += values.len();
    }
    assert_eq!(checked, 1205);

    // The same values in a Decimal128 column.
    let (schema, batches) = run(
        &mut connection,
        "SELECT v, v::text AS t FROM (\
           SELECT ((g::numeric / 7) * power(10::numeric, g % 21 - 10))::numeric(38,10) AS v \
           FROM generate_series(-600, 600) AS g \
         ) AS s",
        &QueryOptions::default(),
    );
    assert_eq!(schema.field(0).data_type(), &DataType::Decimal128(38, 10));
    for batch in &batches {
        let values: Vec<Option<String>> = column::<Decimal128Array>(batch, 0)
            .iter()
            .map(|value| value.map(|value| decimal_text(value, 10)))
            .collect();
        assert_eq!(values, texts(batch, 1));
    }
}

#[test]
fn numerics_are_exact_decimals_exact_text_or_refused_with_a_cast() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.reader());

    // A column with a type modifier is an exact Decimal128.
    let (schema, batch) = single(
        &mut connection,
        "SELECT price, price::text AS t FROM shop.products ORDER BY id",
    );
    assert_eq!(
        schema.field(0),
        &Field::new("price", DataType::Decimal128(10, 2), true)
    );
    let prices = column::<Decimal128Array>(&batch, 0);
    assert_eq!(prices.values().to_vec(), [4990, 1950, 18900]);
    assert_eq!(
        prices
            .iter()
            .map(|value| value.map(|value| decimal_text(value, 2)))
            .collect::<Vec<_>>(),
        texts(&batch, 1)
    );
    assert_eq!(
        texts(&batch, 1),
        owned(&[Some("49.90"), Some("19.50"), Some("189.00")])
    );

    // A domain over numeric(10,2) is its base type.
    let (schema, batch) = single(&mut connection, "SELECT 12.5::shop.positive_price AS p");
    assert_eq!(
        schema.field(0),
        &Field::new("p", DataType::Decimal128(10, 2), true)
    );
    assert_eq!(column::<Decimal128Array>(&batch, 0).value(0), 1250);

    // The limits of Decimal128: 38 digits.
    let (schema, batch) = single(
        &mut connection,
        "SELECT 99999999999999999999999999999999999999::numeric(38,0) AS max38, \
         CAST('-0.12345678901234567890123456789012345678' AS numeric(38,38)) AS fraction38",
    );
    assert_eq!(schema.field(0).data_type(), &DataType::Decimal128(38, 0));
    assert_eq!(schema.field(1).data_type(), &DataType::Decimal128(38, 38));
    assert_eq!(
        column::<Decimal128Array>(&batch, 0).value(0),
        10_i128.pow(38) - 1
    );
    assert_eq!(
        column::<Decimal128Array>(&batch, 1).value(0),
        -12_345_678_901_234_567_890_123_456_789_012_345_678
    );

    // Without a type modifier, or with one Decimal128 cannot hold, a numeric is
    // the server's exact text, with the numeric metadata.
    let (schema, batch) = single(
        &mut connection,
        "SELECT sum(price) AS total, avg(price) AS mean, max(price) * 3 AS triple, \
         sum(price)::text AS total_text, avg(price)::text AS mean_text \
         FROM shop.products",
    );
    for (index, name) in [(0, "total"), (1, "mean"), (2, "triple")] {
        assert_eq!(
            schema.field(index),
            &tagged(name, DataType::Utf8, "numeric")
        );
    }
    assert_eq!(texts(&batch, 0), owned(&[Some("258.40")]));
    assert_eq!(texts(&batch, 0), texts(&batch, 3));
    assert_eq!(texts(&batch, 1), texts(&batch, 4));
    assert_eq!(texts(&batch, 1), owned(&[Some("86.1333333333333333")]));
    assert_eq!(texts(&batch, 2), owned(&[Some("567.00")]));

    let (schema, batch) = single(
        &mut connection,
        "SELECT wide, \
         12345678901234567890123456789012345678901234567890.123 AS big, \
         CAST('-98765432109876543210987654321098765432.1' AS numeric(60,5)) AS declared60, \
         12345::numeric(5,-2) AS negative_scale, \
         0.001::numeric(3,5) AS scale_above_precision, \
         'NaN'::numeric AS nan, 'Infinity'::numeric AS inf, '-Infinity'::numeric AS neg_inf \
         FROM analytics.type_samples WHERE id = 1",
    );
    for (index, field) in schema.fields().iter().enumerate() {
        assert_eq!(
            field.as_ref(),
            &tagged(field.name(), DataType::Utf8, "numeric"),
            "{index}"
        );
    }
    assert_eq!(
        (0..8).map(|index| texts(&batch, index)).collect::<Vec<_>>(),
        [
            "1234567890123456789012345678901234567890.0123456789",
            "12345678901234567890123456789012345678901234567890.123",
            "-98765432109876543210987654321098765432.10000",
            "12300",
            "0.00100",
            "NaN",
            "Infinity",
            "-Infinity",
        ]
        .map(|text| owned(&[Some(text)]))
    );

    // NaN has no Decimal128 value: refused, and the advised cast reads it.
    for (sql, name, cast) in [
        (
            "SELECT 'NaN'::numeric(10,2) AS nan_price",
            "nan_price",
            "CAST(nan_price AS text)",
        ),
        (
            "SELECT id, CASE WHEN id = 2 THEN 'NaN'::numeric(10,2) ELSE price END AS \"Unit Price\" \
             FROM shop.products ORDER BY id",
            "Unit Price",
            "CAST(\"Unit Price\" AS text)",
        ),
    ] {
        let (column, message) = conversion(&mut connection, sql);
        assert_eq!(column, name);
        assert!(message.contains(cast), "{message}");
        assert!(message.contains("NaN"), "{message}");
        assert!(message.contains("Decimal128(10, 2)"), "{message}");
        let read = texts_through_cast(&mut connection, sql, &message);
        assert!(read.contains(&Some("NaN".to_string())), "{read:?}");
    }
    assert_eq!(
        texts_through_cast(
            &mut connection,
            "SELECT id, CASE WHEN id = 2 THEN 'NaN'::numeric(10,2) ELSE price END AS \"Unit Price\" \
             FROM shop.products ORDER BY id",
            "CAST(\"Unit Price\" AS text)"
        ),
        owned(&[Some("49.90"), Some("NaN"), Some("189.00")])
    );
}

#[test]
fn inexact_temporal_values_and_other_arrays_are_refused_with_a_cast_that_reads_them() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.reader());

    for (expression, data_type, reason, text) in [
        ("'infinity'::date", "Date32", "`infinity`", "infinity"),
        ("'-infinity'::date", "Date32", "`-infinity`", "-infinity"),
        (
            "'infinity'::timestamp",
            "Timestamp",
            "`infinity`",
            "infinity",
        ),
        (
            "'-infinity'::timestamp",
            "Timestamp",
            "`-infinity`",
            "-infinity",
        ),
        (
            "'infinity'::timestamptz",
            "Timestamp",
            "`infinity`",
            "infinity",
        ),
        (
            "'-infinity'::timestamptz",
            "Timestamp",
            "`-infinity`",
            "-infinity",
        ),
        (
            "'294276-12-31 23:59:59'::timestamp",
            "Timestamp",
            "out of the range",
            "294276-12-31 23:59:59",
        ),
        (
            "'294276-12-31 23:59:59+00'::timestamptz",
            "Timestamp",
            "out of the range",
            "294276-12-31 23:59:59+00",
        ),
        ("'24:00:00'::time", "Time64", "`24:00:00`", "24:00:00"),
        (
            "interval '3000000 hours'",
            "Interval",
            "overflow",
            "3000000:00:00",
        ),
        ("'infinity'::interval", "Interval", "`infinity`", "infinity"),
        (
            "'-infinity'::interval",
            "Interval",
            "`-infinity`",
            "-infinity",
        ),
        (
            "ARRAY[[1, 2], [3, 4]]",
            "List",
            "2 dimensions",
            "{{1,2},{3,4}}",
        ),
        (
            "'[0:1]={1,2}'::integer[]",
            "List",
            "lower bound is 0",
            "[0:1]={1,2}",
        ),
    ] {
        let sql = format!("SELECT 1 AS id, {expression} AS refused_value");
        let (column, message) = conversion(&mut connection, &sql);
        assert_eq!(column, "refused_value", "{expression}");
        assert!(
            message.contains("CAST(refused_value AS text)"),
            "{expression}: {message}"
        );
        assert!(message.contains(data_type), "{expression}: {message}");
        assert!(message.contains(reason), "{expression}: {message}");
        assert_eq!(
            texts_through_cast(&mut connection, &sql, &message),
            owned(&[Some(text)]),
            "{expression}"
        );
    }

    // A refusal leaves the connection usable.
    let (_, batch) = single(&mut connection, "SHOW transaction_read_only");
    assert_eq!(texts(&batch, 0), owned(&[Some("on")]));
}

#[test]
fn the_session_time_zone_is_utc_whatever_the_role_default() {
    let Some(server) = server() else { return };

    // The reader's role default is another zone.
    let mut admin = connect(&server.admin());
    let (_, batch) = single(
        &mut admin,
        "SELECT array_to_string(rolconfig, ',') AS config FROM pg_roles \
         WHERE rolname = 'noetaxis_reader'",
    );
    assert_eq!(texts(&batch, 0), owned(&[Some("TimeZone=Asia/Seoul")]));

    let mut connection = connect(&server.reader());
    let (_, batch) = single(&mut connection, "SHOW TimeZone");
    assert_eq!(texts(&batch, 0), owned(&[Some("UTC")]));
    let (_, batch) = single(
        &mut connection,
        "SELECT current_setting('TimeZone') AS zone",
    );
    assert_eq!(texts(&batch, 0), owned(&[Some("UTC")]));

    // timestamptz is the instant, in UTC; the server prints it in UTC too.
    // timestamp is the wall clock, with no zone.
    let sql = "SELECT TIMESTAMPTZ '2026-03-01 09:30:00.123456+09' AS at, \
               TIMESTAMP '2026-03-01 09:30:00.123456' AS wall, \
               (TIMESTAMPTZ '2026-03-01 09:30:00.123456+09')::text AS at_text, \
               (TIMESTAMP '2026-03-01 09:30:00.123456')::text AS wall_text";
    let (schema, batch) = single(&mut connection, sql);
    assert_eq!(schema.field(0), &Field::new("at", utc(), true));
    assert_eq!(
        schema.field(1),
        &Field::new(
            "wall",
            DataType::Timestamp(TimeUnit::Microsecond, None),
            true
        )
    );
    assert_eq!(
        column::<TimestampMicrosecondArray>(&batch, 0).value(0),
        INSTANT_MICROS
    );
    assert_eq!(
        column::<TimestampMicrosecondArray>(&batch, 1).value(0),
        WALL_CLOCK_MICROS
    );
    assert_eq!(
        texts(&batch, 2),
        owned(&[Some("2026-03-01 00:30:00.123456+00")])
    );
    assert_eq!(
        texts(&batch, 3),
        owned(&[Some("2026-03-01 09:30:00.123456")])
    );

    // Under another session zone, set inside the query, the values are the same.
    let (schema, batch) = single(
        &mut connection,
        "SELECT set_config('TimeZone', 'America/New_York', true) AS zone, \
         '2026-03-01 09:30:00.123456+09'::text::timestamptz AS at, \
         '2026-03-01 09:30:00.123456'::text::timestamp AS wall",
    );
    assert_eq!(texts(&batch, 0), owned(&[Some("America/New_York")]));
    assert_eq!(schema.field(1).data_type(), &utc());
    assert_eq!(
        column::<TimestampMicrosecondArray>(&batch, 1).value(0),
        INSTANT_MICROS
    );
    assert_eq!(
        column::<TimestampMicrosecondArray>(&batch, 2).value(0),
        WALL_CLOCK_MICROS
    );
    // The change ended with the query's transaction.
    let (_, batch) = single(&mut connection, "SHOW TimeZone");
    assert_eq!(texts(&batch, 0), owned(&[Some("UTC")]));
}

#[test]
fn unsupported_types_are_refused_naming_the_column_and_the_type() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.reader());

    for (expression, type_name) in [
        ("point(1, 2)", "`point`"),
        ("12.5::money", "`money`"),
        ("'<a/>'::xml", "`xml`"),
        ("'10.0.0.1'::inet", "`inet`"),
        ("int4range(1, 5)", "`int4range`"),
        ("'12:00:00+09'::timetz", "`timetz`"),
        ("ROW(1, 'a')", "`record`"),
        ("ARRAY[point(1, 2)]", "`_point` (an array of `point`)"),
        (
            "ARRAY[int4range(1, 5)]",
            "`_int4range` (an array of `int4range`)",
        ),
    ] {
        let sql = format!("SELECT 1 AS id, {expression} AS \"Odd Value\"");
        // The refusal comes from `execute`, before any row is fetched.
        let error = connection
            .execute(&sql, &QueryOptions::default())
            .err()
            .unwrap_or_else(|| panic!("{sql} succeeded"));
        let Error::Conversion { column, message } = error else {
            panic!("{sql}: {error:?}");
        };
        assert_eq!(column, "Odd Value");
        assert!(
            message.contains(&format!("PostgreSQL type {type_name}")),
            "{message}"
        );
        assert!(message.contains("CAST(\"Odd Value\" AS text)"), "{message}");
    }

    let (_, batch) = single(
        &mut connection,
        "SELECT count(*) AS n FROM analytics.type_samples",
    );
    assert_eq!(column::<Int64Array>(&batch, 0).values().to_vec(), [5]);
}

#[test]
fn non_plain_types_stream_in_bounded_batches_with_exact_values() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.reader());
    let sql = "SELECT g AS id, \
               (g * 1.25)::numeric(12,2) AS amount, \
               g::numeric / 3 AS third, (g::numeric / 3)::text AS third_text, \
               TIMESTAMP '2026-01-01 00:00:00' + g * INTERVAL '1 second' AS at, \
               ARRAY[g, NULL, g + 1] AS trio \
               FROM generate_series(1, 1000) AS g ORDER BY g";

    let (schema, batches) = run(&mut connection, sql, &options(64));
    assert_eq!(schema.field(1).data_type(), &DataType::Decimal128(12, 2));
    assert_eq!(
        schema.field(4).data_type(),
        &DataType::Timestamp(TimeUnit::Microsecond, None)
    );
    assert_eq!(
        schema.field(5).data_type(),
        &list_of(Field::new("item", DataType::Int32, true))
    );
    let sizes: Vec<usize> = batches.iter().map(RecordBatch::num_rows).collect();
    assert!(sizes.iter().all(|size| *size <= 64), "{sizes:?}");
    assert_eq!(sizes.len(), 16);
    assert_eq!(sizes.iter().sum::<usize>(), 1000);

    let mut ids = Vec::new();
    for batch in &batches {
        let amounts = column::<Decimal128Array>(batch, 1);
        let stamps = column::<TimestampMicrosecondArray>(batch, 4);
        let trios = int_lists(batch, 5);
        assert_eq!(texts(batch, 2), texts(batch, 3));
        for (row, id) in column::<Int32Array>(batch, 0).values().iter().enumerate() {
            ids.push(*id);
            let id64 = i64::from(*id);
            assert_eq!(amounts.value(row), i128::from(*id) * 125);
            assert_eq!(
                stamps.value(row),
                (1_767_225_600 + id64) * 1_000_000,
                "{id}"
            );
            assert_eq!(trios[row], Some(vec![Some(*id), None, Some(id + 1)]));
        }
    }
    assert_eq!(ids, (1..=1000).collect::<Vec<_>>());
}

#[test]
fn a_refusal_in_a_later_batch_is_the_last_item_and_the_connection_stays_usable() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.reader());
    let sql = "SELECT g AS id, \
               CASE WHEN g = 150 THEN DATE 'infinity' ELSE DATE '2026-01-01' + g END AS day \
               FROM generate_series(1, 200) AS g ORDER BY g";

    let mut stream = connection.execute(sql, &options(50)).unwrap();
    for expected_first in [1, 51] {
        let batch = stream.next().unwrap().unwrap();
        assert_eq!(batch.num_rows(), 50);
        assert_eq!(column::<Int32Array>(&batch, 0).value(0), expected_first);
        assert_eq!(
            column::<Date32Array>(&batch, 1).value(0),
            20_454 + expected_first
        );
    }
    match stream.next() {
        Some(Err(Error::Conversion { column, message })) => {
            assert_eq!(column, "day");
            assert!(message.contains("CAST(day AS text)"), "{message}");
        }
        other => panic!("expected a conversion error, got {other:?}"),
    }
    assert!(stream.next().is_none());
    assert!(stream.next().is_none());
    drop(stream);

    // A refusal in the first batch is returned by `execute` itself.
    let error = connection
        .execute("SELECT DATE 'infinity' AS day", &QueryOptions::default())
        .err();
    assert!(
        matches!(error, Some(Error::Conversion { ref column, .. }) if column == "day"),
        "{error:?}"
    );

    let (_, batch) = single(
        &mut connection,
        "SELECT count(*) AS n FROM analytics.type_samples",
    );
    assert_eq!(column::<Int64Array>(&batch, 0).values().to_vec(), [5]);
    let (_, batch) = single(&mut connection, "SHOW transaction_read_only");
    assert_eq!(texts(&batch, 0), owned(&[Some("on")]));
}
