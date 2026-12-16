//! Compiled metrics run on the DuckDB connector: the committed CSV files of
//! `evals/dataset` are prepared with the intelligence engine, metrics are
//! compiled from the derived model and relationships, and each SQL string is
//! executed through `Connection::execute`.
//!
//! The expected rows are computed by this test from the CSV text itself, never
//! by the engine or the compiler.
//! The files are read in place and nothing is written.

#![cfg(feature = "duckdb")]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use noetaxis_core::arrow::array::{Array, Decimal128Array, Float64Array, Int64Array, StringArray};
use noetaxis_core::duckdb::{DuckDbConnection, DuckDbConnector};
use noetaxis_core::intelligence::{
    CompileResult, Curation, FilterValue, MetricFilter, MetricRequest, Prepared, ProfileOptions,
    compile_metric, prepare,
};
use noetaxis_core::{
    Connection, Connector, DataType, Error, QueryOptions, RecordBatch, SourceConfig, SourceKind,
};

/// The committed evaluation dataset.
fn dataset() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals/dataset")
}

/// Every CSV file of the dataset, by ascending file name.
fn files() -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dataset())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "csv"))
        .collect();
    files.sort();
    files
}

/// A session over every file of the dataset, each a file source.
fn connect() -> DuckDbConnection {
    let configs = files()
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

/// The connection and everything the engine derives from it, without curation.
fn prepared() -> (DuckDbConnection, Prepared) {
    let mut connection = connect();
    let metadata = connection.discover().unwrap();
    let prepared = prepare(
        &mut connection,
        metadata.tables(),
        &QueryOptions::default(),
        &ProfileOptions::default(),
        &Curation::default(),
        SystemTime::UNIX_EPOCH,
    )
    .unwrap();
    (connection, prepared)
}

/// The SQL `request` compiles to, failing the test on a refusal.
fn compiled(prepared: &Prepared, request: &MetricRequest) -> String {
    match compile_metric(&prepared.model, &prepared.relationships, request) {
        CompileResult::Compiled { sql } => sql,
        CompileResult::Refused { reason } => panic!("refused: {reason}"),
    }
}

/// The single batch `sql` returns through the connector.
fn run(connection: &mut DuckDbConnection, sql: &str) -> RecordBatch {
    let stream = connection.execute(sql, &QueryOptions::default()).unwrap();
    let batches = stream.collect::<Result<Vec<_>, Error>>().unwrap();
    assert_eq!(batches.len(), 1, "{sql}");
    batches.into_iter().next().unwrap()
}

/// The rows of a CSV file of the dataset, as maps from header to field; the
/// files have no quoted field.
fn csv(name: &str) -> Vec<BTreeMap<String, String>> {
    let text = fs::read_to_string(dataset().join(name)).unwrap();
    let mut lines = text.lines().filter(|line| !line.is_empty());
    let header: Vec<&str> = lines.next().unwrap().split(',').collect();
    lines
        .map(|line| {
            header
                .iter()
                .zip(line.split(','))
                .map(|(key, value)| ((*key).to_string(), value.to_string()))
                .collect()
        })
        .collect()
}

fn field<'a>(row: &'a BTreeMap<String, String>, name: &str) -> &'a str {
    row.get(name).unwrap()
}

fn integer(row: &BTreeMap<String, String>, name: &str) -> i64 {
    field(row, name).parse().unwrap()
}

/// The integer values of column `index`, whether the engine returns them as
/// 64-bit integers or as a decimal of scale 0, as DuckDB returns a `HUGEINT`.
fn integers(batch: &RecordBatch, index: usize) -> Vec<i128> {
    let column = batch.column(index);
    match column.data_type() {
        DataType::Int64 => column
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap()
            .iter()
            .map(|value| i128::from(value.unwrap()))
            .collect(),
        DataType::Decimal128(_, 0) => column
            .as_any()
            .downcast_ref::<Decimal128Array>()
            .unwrap()
            .iter()
            .map(Option::unwrap)
            .collect(),
        other => panic!("not an integer column: {other}"),
    }
}

fn texts(batch: &RecordBatch, index: usize) -> Vec<String> {
    batch
        .column(index)
        .as_any()
        .downcast_ref::<StringArray>()
        .unwrap()
        .iter()
        .map(|value| value.unwrap().to_string())
        .collect()
}

fn names(batch: &RecordBatch) -> Vec<String> {
    batch
        .schema()
        .fields()
        .iter()
        .map(|field| field.name().clone())
        .collect()
}

/// A dimension of `customers` reached from `orders` through the many-to-one
/// `orders.customer_id -> customers.id` groups the order count by plan.
#[test]
fn a_metric_grouped_through_a_many_to_one_join_runs_on_duckdb() {
    let (mut connection, prepared) = prepared();
    let request = MetricRequest {
        metric: "orders_count".into(),
        dimensions: vec!["plan".into()],
        filters: Vec::new(),
    };
    let sql = compiled(&prepared, &request);
    assert_eq!(
        sql,
        r#"SELECT "customers"."plan" AS "plan", COUNT(*) AS "orders_count" FROM "orders" JOIN "customers" ON "orders"."customer_id" = "customers"."id" GROUP BY "customers"."plan" ORDER BY "customers"."plan""#
    );

    let plans: BTreeMap<i64, String> = csv("customers.csv")
        .iter()
        .map(|row| (integer(row, "id"), field(row, "plan").to_string()))
        .collect();
    let mut expected: BTreeMap<String, i128> = BTreeMap::new();
    for order in csv("orders.csv") {
        let plan = plans.get(&integer(&order, "customer_id")).unwrap();
        *expected.entry(plan.clone()).or_default() += 1;
    }
    assert_eq!(expected.len(), 3);

    let batch = run(&mut connection, &sql);
    assert_eq!(names(&batch), ["plan", "orders_count"]);
    let rows: Vec<(String, i128)> = texts(&batch, 0)
        .into_iter()
        .zip(integers(&batch, 1))
        .collect();
    assert_eq!(rows, expected.into_iter().collect::<Vec<_>>());
}

/// A text filter on a joined table and an integer filter on the measure's own
/// column restrict the summed quantity.
#[test]
fn a_filtered_metric_runs_on_duckdb() {
    let (mut connection, prepared) = prepared();
    let request = MetricRequest {
        metric: "sum_quantity".into(),
        dimensions: Vec::new(),
        filters: vec![
            MetricFilter {
                column: "ordered_on".into(),
                op: ">=".into(),
                value: FilterValue::Text("2025-05-01".into()),
            },
            MetricFilter {
                column: "quantity".into(),
                op: ">".into(),
                value: FilterValue::Integer(1),
            },
        ],
    };
    let sql = compiled(&prepared, &request);
    assert_eq!(
        sql,
        r#"SELECT SUM("order_items"."quantity") AS "sum_quantity" FROM "order_items" JOIN "orders" ON "order_items"."order_id" = "orders"."id" WHERE "orders"."ordered_on" >= '2025-05-01' AND "order_items"."quantity" > 1"#
    );

    // ISO dates compare as text in date order.
    let recent: Vec<i64> = csv("orders.csv")
        .iter()
        .filter(|row| field(row, "ordered_on") >= "2025-05-01")
        .map(|row| integer(row, "id"))
        .collect();
    let expected: i128 = csv("order_items.csv")
        .iter()
        .filter(|row| recent.contains(&integer(row, "order_id")) && integer(row, "quantity") > 1)
        .map(|row| i128::from(integer(row, "quantity")))
        .sum();
    assert!(expected > 0);

    let batch = run(&mut connection, &sql);
    assert_eq!(names(&batch), ["sum_quantity"]);
    assert_eq!(integers(&batch, 0), [expected]);
}

/// A number filter is written as JavaScript writes it and compares as a
/// number.
#[test]
fn a_metric_with_a_number_filter_runs_on_duckdb() {
    let (mut connection, prepared) = prepared();
    let request = MetricRequest {
        metric: "sum_unit_price".into(),
        dimensions: Vec::new(),
        filters: vec![MetricFilter {
            column: "unit_price".into(),
            op: ">".into(),
            value: FilterValue::Float(299.5),
        }],
    };
    let sql = compiled(&prepared, &request);
    assert_eq!(
        sql,
        r#"SELECT SUM("products"."unit_price") AS "sum_unit_price" FROM "products" WHERE "products"."unit_price" > 299.5"#
    );

    let expected: f64 = csv("products.csv")
        .iter()
        .map(|row| field(row, "unit_price").parse::<f64>().unwrap())
        .filter(|price| *price > 299.5)
        .sum();
    assert_eq!(expected, 1500.0);

    let batch = run(&mut connection, &sql);
    let column = batch.column(0);
    let total = match column.data_type() {
        DataType::Float64 => column
            .as_any()
            .downcast_ref::<Float64Array>()
            .unwrap()
            .value(0),
        DataType::Decimal128(_, scale) => {
            let raw = column
                .as_any()
                .downcast_ref::<Decimal128Array>()
                .unwrap()
                .value(0);
            raw as f64 / 10f64.powi(i32::from(*scale))
        }
        other => panic!("not a number column: {other}"),
    };
    assert_eq!(total, expected);
}

/// A fan-out request and an unknown metric on the dataset are refused, so no
/// SQL reaches the connector.
#[test]
fn fan_out_and_unknown_requests_on_the_dataset_are_refused() {
    let (_, prepared) = prepared();
    let refused = |request: MetricRequest| match compile_metric(
        &prepared.model,
        &prepared.relationships,
        &request,
    ) {
        CompileResult::Compiled { sql } => panic!("compiled: {sql}"),
        CompileResult::Refused { reason } => reason,
    };
    let fan_out = refused(MetricRequest {
        metric: "customers_count".into(),
        dimensions: vec!["severity".into()],
        filters: Vec::new(),
    });
    assert!(
        fan_out.contains("would fan out metric \"customers_count\""),
        "{fan_out}"
    );
    let unknown = refused(MetricRequest {
        metric: "total_revenue".into(),
        dimensions: Vec::new(),
        filters: Vec::new(),
    });
    assert!(unknown.starts_with("Unknown metric \"total_revenue\""));
}
