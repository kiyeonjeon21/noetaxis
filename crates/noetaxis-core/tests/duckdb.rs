//! The DuckDB connector through the `Connector` and `Connection` traits:
//! configuration and naming, values and Arrow types per format, several files in
//! one session, DuckDB database files, discovery, cancellation, bounded batches
//! and the capability report.
//!
//! The CSV tests read the frozen files in `/fixtures/data` in place; the Parquet,
//! JSON and DuckDB database fixtures live in `tests/fixtures` (see its README).
//! No test writes a fixture; every path a test creates lives under
//! `CARGO_TARGET_TMPDIR`.

#![cfg(feature = "duckdb")]

use std::fs;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use noetaxis_core::arrow::array::{
    Array, BooleanArray, Date32Array, Float64Array, Int64Array, RecordBatch, StringArray,
};
use noetaxis_core::duckdb::{DuckDbConnection, DuckDbConnector};
use noetaxis_core::{
    Capability, ColumnMetadata, Connection, Connector, DataType, Error, QueryOptions, SchemaRef,
    Secret, SourceConfig, SourceKind, SourceMetadata, Support,
};

/// A CSV file of `fixtures/data`, which must not change.
fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/data")
        .join(name)
}

/// A fixture of this crate.
fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// A fresh directory under the target tmp dir, with any leftover from a previous
/// run removed.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("noetaxis-core-duckdb")
        .join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn config(kind: SourceKind, location: &str) -> SourceConfig {
    SourceConfig::new("data", kind, location).unwrap()
}

fn connector(path: &Path) -> DuckDbConnector {
    DuckDbConnector::from_config(config(SourceKind::File, path.to_str().unwrap())).unwrap()
}

fn connect(path: &Path) -> DuckDbConnection {
    connector(path).connect().unwrap()
}

/// A session over all of `paths`, as file sources named `data`.
fn connect_files(paths: &[&Path]) -> DuckDbConnection {
    let configs = paths
        .iter()
        .map(|path| config(SourceKind::File, path.to_str().unwrap()))
        .collect();
    DuckDbConnector::from_configs(configs)
        .unwrap()
        .connect()
        .unwrap()
}

/// A session over the DuckDB database file at `path`.
fn connect_database(path: &Path) -> DuckDbConnection {
    DuckDbConnector::from_config(config(SourceKind::DuckDb, path.to_str().unwrap()))
        .unwrap()
        .connect()
        .unwrap()
}

/// The names in `dir`, sorted.
fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The error `from_configs` returns for `configs`, failing the test if it
/// accepts them.
fn config_error(configs: Vec<SourceConfig>) -> Error {
    match DuckDbConnector::from_configs(configs) {
        Ok(connector) => panic!("accepted: {connector:?}"),
        Err(error) => error,
    }
}

fn rows(max: usize) -> QueryOptions {
    QueryOptions::with_max_batch_rows(NonZeroUsize::new(max).unwrap())
}

/// Runs `sql` and collects the schema and every batch, or the first error.
fn run(
    connection: &mut DuckDbConnection,
    sql: &str,
    options: &QueryOptions,
) -> Result<(SchemaRef, Vec<RecordBatch>), Error> {
    let stream = connection.execute(sql, options)?;
    let schema = stream.schema();
    let batches = stream.collect::<Result<Vec<_>, Error>>()?;
    for batch in &batches {
        assert_eq!(batch.schema(), schema, "{sql}");
    }
    Ok((schema, batches))
}

/// Runs `sql` with the default bound and returns its single batch.
fn single_batch(connection: &mut DuckDbConnection, sql: &str) -> RecordBatch {
    let (_, batches) = run(connection, sql, &QueryOptions::default()).unwrap();
    assert_eq!(batches.len(), 1, "{sql}");
    batches.into_iter().next().unwrap()
}

fn names(schema: &SchemaRef) -> Vec<&str> {
    schema
        .fields()
        .iter()
        .map(|field| field.name().as_str())
        .collect()
}

fn data_types(schema: &SchemaRef) -> Vec<DataType> {
    schema
        .fields()
        .iter()
        .map(|field| field.data_type().clone())
        .collect()
}

fn column<'a, T: 'static>(batch: &'a RecordBatch, name: &str) -> &'a T {
    batch
        .column_by_name(name)
        .unwrap()
        .as_any()
        .downcast_ref::<T>()
        .unwrap()
}

fn ints(batch: &RecordBatch, name: &str) -> Vec<Option<i64>> {
    column::<Int64Array>(batch, name).iter().collect()
}

fn reals(batch: &RecordBatch, name: &str) -> Vec<Option<f64>> {
    column::<Float64Array>(batch, name).iter().collect()
}

fn texts(batch: &RecordBatch, name: &str) -> Vec<Option<String>> {
    column::<StringArray>(batch, name)
        .iter()
        .map(|value| value.map(str::to_string))
        .collect()
}

fn some<T>(values: impl IntoIterator<Item = T>) -> Vec<Option<T>> {
    values.into_iter().map(Some).collect()
}

fn strings(values: &[&str]) -> Vec<Option<String>> {
    some(values.iter().map(|value| value.to_string()))
}

/// Runs `sql` unbounded and with `bound`, and asserts that the bounded stream
/// has more than one batch, none above `bound`, whose rows are the unbounded
/// result in order.
fn assert_bounded(connection: &mut DuckDbConnection, sql: &str, bound: usize) {
    let full = single_batch(connection, sql);
    let (_, batches) = run(connection, sql, &rows(bound)).unwrap();

    assert!(batches.len() > 1, "{sql}: {} batch(es)", batches.len());
    let mut offset = 0;
    for batch in &batches {
        assert!(
            batch.num_rows() <= bound,
            "{sql}: {} rows",
            batch.num_rows()
        );
        assert!(batch.num_rows() > 0, "{sql}: an empty batch");
        assert_eq!(*batch, full.slice(offset, batch.num_rows()), "{sql}");
        offset += batch.num_rows();
    }
    assert_eq!(offset, full.num_rows(), "{sql}");
}

#[test]
fn csv_users_reads_names_types_and_values() {
    let path = data("users.csv");
    let before = fs::read(&path).unwrap();
    let mut connection = connect(&path);

    let batch = single_batch(&mut connection, "SELECT * FROM users ORDER BY id");
    let schema = batch.schema();
    assert_eq!(names(&schema), ["id", "name", "plan"]);
    assert_eq!(
        data_types(&schema),
        [DataType::Int64, DataType::Utf8, DataType::Utf8]
    );
    assert!(schema.fields().iter().all(|field| field.is_nullable()));
    assert_eq!(ints(&batch, "id"), some(1..=5));
    assert_eq!(
        texts(&batch, "name"),
        strings(&["Alice", "Bob", "Carol", "Dan", "Erin"])
    );
    assert_eq!(
        texts(&batch, "plan"),
        strings(&["paid", "free", "paid", "free", "paid"])
    );

    drop(connection);
    assert_eq!(fs::read(&path).unwrap(), before, "users.csv changed");
}

#[test]
fn csv_payments_and_events_read_their_values() {
    let payments = data("payments.csv");
    let events = data("events.csv");
    let before = [fs::read(&payments).unwrap(), fs::read(&events).unwrap()];

    let batch = single_batch(
        &mut connect(&payments),
        "SELECT * FROM payments ORDER BY id",
    );
    assert_eq!(names(&batch.schema()), ["id", "user_id", "amount"]);
    assert_eq!(
        data_types(&batch.schema()),
        [DataType::Int64, DataType::Int64, DataType::Float64]
    );
    assert_eq!(ints(&batch, "id"), some(1..=8));
    assert_eq!(ints(&batch, "user_id"), some([1, 1, 3, 3, 5, 5, 1, 3]));
    assert_eq!(
        reals(&batch, "amount"),
        some([42.0, 18.5, 99.99, 12.0, 7.25, 55.0, 30.0, 21.0])
    );

    let batch = single_batch(&mut connect(&events), "SELECT * FROM events ORDER BY id");
    assert_eq!(names(&batch.schema()), ["id", "user_id", "event_type"]);
    assert_eq!(
        data_types(&batch.schema()),
        [DataType::Int64, DataType::Int64, DataType::Utf8]
    );
    assert_eq!(ints(&batch, "id"), some(1..=10));
    assert_eq!(
        ints(&batch, "user_id"),
        some([1, 2, 1, 3, 4, 5, 2, 3, 5, 1])
    );
    assert_eq!(
        texts(&batch, "event_type"),
        strings(&[
            "login", "login", "view", "login", "view", "login", "purchase", "view", "purchase",
            "logout",
        ])
    );

    assert_eq!(
        [fs::read(&payments).unwrap(), fs::read(&events).unwrap()],
        before,
        "a CSV fixture changed"
    );
}

#[test]
fn parquet_orders_reads_names_types_and_values() {
    let path = fixture("orders.parquet");
    let before = fs::read(&path).unwrap();
    let mut connection = connect(&path);

    let batch = single_batch(&mut connection, "SELECT * FROM orders ORDER BY order_id");
    let schema = batch.schema();
    assert_eq!(
        names(&schema),
        ["order_id", "customer", "amount", "ordered_on", "shipped"]
    );
    assert_eq!(
        data_types(&schema),
        [
            DataType::Int64,
            DataType::Utf8,
            DataType::Float64,
            DataType::Date32,
            DataType::Boolean,
        ]
    );
    assert!(schema.fields().iter().all(|field| field.is_nullable()));
    assert_eq!(ints(&batch, "order_id"), some(1001..=1006));
    assert_eq!(
        texts(&batch, "customer"),
        strings(&["Alice", "Bob", "Carol", "Dan", "Erin", "Alice"])
    );
    assert_eq!(
        reals(&batch, "amount"),
        [
            Some(42.5),
            Some(18.0),
            Some(99.99),
            None,
            Some(7.25),
            Some(55.0)
        ]
    );
    // Days since 1970-01-01: 2026-01-03 is day 20456.
    let ordered_on: Vec<Option<i32>> = column::<Date32Array>(&batch, "ordered_on").iter().collect();
    assert_eq!(ordered_on, some([20456, 20457, 20457, 20458, 20459, 20460]));
    let shipped: Vec<Option<bool>> = column::<BooleanArray>(&batch, "shipped").iter().collect();
    assert_eq!(shipped, some([true, false, true, false, true, true]));

    drop(connection);
    assert_eq!(fs::read(&path).unwrap(), before, "orders.parquet changed");
}

#[test]
fn json_products_reads_names_types_and_values() {
    let path = fixture("products.json");
    let before = fs::read(&path).unwrap();
    let mut connection = connect(&path);

    let batch = single_batch(&mut connection, "SELECT * FROM products ORDER BY id");
    let schema = batch.schema();
    assert_eq!(names(&schema), ["id", "name", "price", "category", "stock"]);
    assert_eq!(
        data_types(&schema),
        [
            DataType::Int64,
            DataType::Utf8,
            DataType::Float64,
            DataType::Utf8,
            DataType::Int64,
        ]
    );
    assert!(schema.fields().iter().all(|field| field.is_nullable()));
    assert_eq!(ints(&batch, "id"), some(1..=6));
    assert_eq!(
        texts(&batch, "name"),
        strings(&[
            "Keyboard",
            "Mouse",
            "Monitor",
            "Notebook",
            "Pen",
            "Desk Lamp"
        ])
    );
    assert_eq!(
        reals(&batch, "price"),
        some([49.9, 19.5, 189.0, 4.25, 1.5, 32.0])
    );
    assert_eq!(
        texts(&batch, "category"),
        [
            Some("hardware".to_string()),
            Some("hardware".to_string()),
            Some("hardware".to_string()),
            None,
            Some("stationery".to_string()),
            Some("furniture".to_string()),
        ]
    );
    assert_eq!(ints(&batch, "stock"), some([12, 40, 3, 120, 500, 0]));

    drop(connection);
    assert_eq!(fs::read(&path).unwrap(), before, "products.json changed");
}

#[test]
fn every_format_yields_batches_within_the_bound() {
    let events = data("events.csv");
    let orders = fixture("orders.parquet");
    let products = fixture("products.json");
    let before = [&events, &orders, &products].map(|path| fs::read(path).unwrap());

    assert_bounded(&mut connect(&events), "SELECT * FROM events ORDER BY id", 3);
    assert_bounded(
        &mut connect(&orders),
        "SELECT * FROM orders ORDER BY order_id",
        4,
    );
    assert_bounded(
        &mut connect(&products),
        "SELECT * FROM products ORDER BY id",
        1,
    );

    assert_eq!(
        [&events, &orders, &products].map(|path| fs::read(path).unwrap()),
        before,
        "a fixture changed"
    );
}

#[test]
fn results_beyond_the_vector_size_are_bounded_and_ordered() {
    // 5000 rows span three DuckDB chunks; 777 divides neither 5000 nor a chunk,
    // and 3000 is larger than a chunk.
    let sql = "SELECT range AS n, (SELECT count(*) FROM users) AS users \
               FROM range(5000) ORDER BY n";
    let mut connection = connect(&data("users.csv"));

    for bound in [777, 3000] {
        let (schema, batches) = run(&mut connection, sql, &rows(bound)).unwrap();
        assert_eq!(names(&schema), ["n", "users"]);

        let sizes: Vec<usize> = batches.iter().map(RecordBatch::num_rows).collect();
        assert!(
            sizes.iter().all(|&size| size > 0 && size <= bound),
            "bound {bound}: {sizes:?}"
        );
        assert_eq!(sizes.iter().sum::<usize>(), 5000, "bound {bound}");
        assert!(sizes.len() >= 5000_usize.div_ceil(bound), "bound {bound}");

        let numbers: Vec<Option<i64>> = batches.iter().flat_map(|batch| ints(batch, "n")).collect();
        assert_eq!(numbers, some(0..5000), "bound {bound}");
        assert!(
            batches
                .iter()
                .flat_map(|batch| ints(batch, "users"))
                .all(|count| count == Some(5))
        );
    }
}

#[test]
fn an_empty_result_has_the_schema_and_no_batch() {
    let mut connection = connect(&data("users.csv"));
    let (schema, batches) = run(
        &mut connection,
        "SELECT id, name FROM users WHERE id > 100",
        &QueryOptions::default(),
    )
    .unwrap();
    assert_eq!(names(&schema), ["id", "name"]);
    assert_eq!(data_types(&schema), [DataType::Int64, DataType::Utf8]);
    assert!(batches.is_empty());
}

#[test]
fn one_connection_answers_several_queries() {
    let mut connection = connect(&fixture("orders.parquet"));

    let first = single_batch(&mut connection, "SELECT count(*) AS n FROM orders");
    assert_eq!(ints(&first, "n"), [Some(6)]);

    let second = single_batch(
        &mut connection,
        "SELECT customer, sum(amount) AS total FROM orders \
         WHERE amount IS NOT NULL GROUP BY customer ORDER BY customer",
    );
    assert_eq!(
        texts(&second, "customer"),
        strings(&["Alice", "Bob", "Carol", "Erin"])
    );
    assert_eq!(reals(&second, "total"), some([97.5, 18.0, 99.99, 7.25]));

    let third = single_batch(
        &mut connection,
        "SELECT order_id FROM orders WHERE amount IS NULL",
    );
    assert_eq!(ints(&third, "order_id"), [Some(1004)]);
}

#[test]
fn an_engine_error_while_streaming_is_the_last_item() {
    let mut connection = connect(&data("users.csv"));
    let mut stream = connection
        .execute(
            "SELECT CASE WHEN range < 4500 THEN range ELSE error('boom') END AS n \
             FROM range(5000)",
            &rows(100),
        )
        .unwrap();

    let error = stream
        .by_ref()
        .find_map(Result::err)
        .expect("the stream ends with an error");
    assert!(
        matches!(error, Error::Query { ref message, .. } if message.contains("boom")),
        "{error}"
    );
    assert!(stream.next().is_none());
}

#[test]
fn the_extension_chooses_the_reader_case_insensitively() {
    let dir = scratch("case");
    let path = dir.join("Users.CSV");
    fs::copy(data("users.csv"), &path).unwrap();

    let mut connection = connect(&path);
    let batch = single_batch(&mut connection, "SELECT name FROM users WHERE id = 2");
    assert_eq!(texts(&batch, "name"), strings(&["Bob"]));
    let batch = single_batch(&mut connection, "SELECT count(*) AS n FROM \"Users\"");
    assert_eq!(ints(&batch, "n"), [Some(5)]);
}

#[test]
fn a_path_with_a_single_quote_is_escaped() {
    let dir = scratch("it's here");
    let path = dir.join("quoted.json");
    fs::copy(fixture("products.json"), &path).unwrap();

    let batch = single_batch(&mut connect(&path), "SELECT name FROM quoted WHERE id = 6");
    assert_eq!(texts(&batch, "name"), strings(&["Desk Lamp"]));
}

#[test]
fn invalid_targets_are_config_errors() {
    let users = data("users.csv");
    let users = users.to_str().unwrap();

    for location in [
        "data/users.tsv",
        "data/users.csv.gz",
        "data/users.jsonl",
        "data/users",
        "data/users.",
        "data/daily sales.csv",
        "data/users.backup.csv",
        "data/2026.csv",
        "data/users*.csv",
        "data/users?.csv",
        "data/[users].csv",
    ] {
        let result = DuckDbConnector::from_config(config(SourceKind::File, location));
        assert!(
            matches!(result, Err(Error::Config { ref field, .. }) if field == "location"),
            "{location}: {result:?}"
        );
    }

    // A database file has no extension or name rule, but a glob is refused.
    for location in ["data/users*.duckdb", "data/[a].db", "data/warehouse?"] {
        let result = DuckDbConnector::from_config(config(SourceKind::DuckDb, location));
        assert!(
            matches!(result, Err(Error::Config { ref field, .. }) if field == "location"),
            "{location}: {result:?}"
        );
    }

    for kind in [SourceKind::Sqlite, SourceKind::Postgres] {
        let wrong_kind = DuckDbConnector::from_config(config(kind, users));
        assert!(
            matches!(wrong_kind, Err(Error::Config { ref field, .. }) if field == "kind"),
            "{kind}: {wrong_kind:?}"
        );
    }

    for kind in [SourceKind::File, SourceKind::DuckDb] {
        let credential = DuckDbConnector::from_config(
            config(kind, users).with_credential(Secret::new("hunter2")),
        );
        assert!(
            matches!(credential, Err(Error::Config { ref field, .. }) if field == "credential"),
            "{kind}: {credential:?}"
        );
        assert!(!format!("{credential:?}").contains("hunter2"));
    }

    // A database file is opened alone, and a session needs a source.
    let warehouse = fixture("warehouse.duckdb");
    let warehouse = warehouse.to_str().unwrap();
    for configs in [
        Vec::new(),
        vec![
            config(SourceKind::DuckDb, warehouse),
            config(SourceKind::File, users),
        ],
        vec![
            config(SourceKind::File, users),
            config(SourceKind::DuckDb, warehouse),
        ],
        vec![
            config(SourceKind::DuckDb, warehouse),
            config(SourceKind::DuckDb, warehouse),
        ],
    ] {
        let count = configs.len();
        let error = config_error(configs);
        assert!(
            matches!(error, Error::Config { ref field, .. } if field == "sources"),
            "{count} configuration(s): {error:?}"
        );
    }
    let error = config_error(vec![
        config(SourceKind::File, users),
        config(SourceKind::Sqlite, users),
    ]);
    assert!(
        matches!(error, Error::Config { ref field, .. } if field == "kind"),
        "{error:?}"
    );
}

#[test]
fn a_missing_or_unreadable_file_is_a_connection_error_naming_the_path() {
    let dir = scratch("missing");
    let missing = dir.join("absent.parquet");
    let error = connector(&missing).connect().unwrap_err();
    let location = missing.to_str().unwrap();
    assert!(
        matches!(error, Error::Connection { ref target, .. } if target == location),
        "{error:?}"
    );
    assert!(error.to_string().contains(location), "{error}");
    assert!(error.to_string().contains("no such file"), "{error}");

    let directory = dir.join("folder.csv");
    fs::create_dir(&directory).unwrap();
    let error = connector(&directory).connect().unwrap_err();
    assert!(
        matches!(error, Error::Connection { .. }) && error.to_string().contains("folder.csv"),
        "{error:?}"
    );

    let broken = dir.join("broken.parquet");
    fs::write(&broken, b"not a parquet file").unwrap();
    let error = connector(&broken).connect().unwrap_err();
    assert!(
        matches!(error, Error::Connection { .. }) && error.to_string().contains("broken.parquet"),
        "{error:?}"
    );
}

#[test]
fn non_select_and_multi_statement_sql_is_refused_before_it_runs() {
    let mut connection = connect(&data("users.csv"));

    for sql in [
        "CREATE TABLE probe AS SELECT 1 AS a",
        "CREATE TABLE probe AS SELECT 1 AS a; SELECT 1",
        "SELECT 1; SELECT 2",
        "",
    ] {
        let error = connection.execute(sql, &QueryOptions::default()).err();
        assert!(
            matches!(error, Some(Error::ReadOnly { .. })),
            "{sql:?}: {error:?}"
        );
    }
    // The first statement of the multi-statement string did not run.
    let error = connection
        .execute("SELECT * FROM probe", &QueryOptions::default())
        .err();
    assert!(matches!(error, Some(Error::Query { .. })), "{error:?}");

    let error = connection
        .execute("SELEC 1", &QueryOptions::default())
        .err();
    assert!(matches!(error, Some(Error::Query { .. })), "{error:?}");
}

#[test]
fn check_statement_refuses_what_execute_refuses_and_runs_nothing() {
    let mut connection = connect(&data("users.csv"));

    for sql in [
        "CREATE TABLE probe AS SELECT 1 AS a",
        "CREATE TABLE probe AS SELECT 1 AS a; SELECT 1",
        "SELECT 1; SELECT 2",
        "",
    ] {
        let error = connection.check_statement(sql).err();
        assert!(
            matches!(error, Some(Error::ReadOnly { .. })),
            "{sql:?}: {error:?}"
        );
    }
    let error = connection.check_statement("SELEC 1").err();
    assert!(matches!(error, Some(Error::Query { .. })), "{error:?}");
    assert!(
        connection
            .check_statement("SELECT count(*) FROM users")
            .is_ok()
    );

    // No statement of the refused SQL ran, and the session still reads.
    let error = connection
        .execute("SELECT * FROM probe", &QueryOptions::default())
        .err();
    assert!(matches!(error, Some(Error::Query { .. })), "{error:?}");
    let batch = single_batch(&mut connection, "SELECT count(*) AS n FROM users");
    assert_eq!(ints(&batch, "n"), some([5]));
}

#[test]
fn capabilities_match_behavior() {
    let connector = connector(&data("users.csv"));
    let report = connector.capabilities();
    let connection = connector.connect().unwrap();
    assert_eq!(connection.capabilities(), report);

    assert_eq!(
        report.get(Capability::MetadataDiscovery),
        Support::Supported
    );
    assert_eq!(report.get(Capability::QueryExecution), Support::Supported);
    assert_eq!(report.get(Capability::ResultStreaming), Support::Supported);
    assert_eq!(report.get(Capability::Cancellation), Support::Supported);
    assert_eq!(report.get(Capability::Writes), Support::Unsupported);
    assert_eq!(
        report.get(Capability::MultipleCatalogs),
        Support::Unsupported
    );

    let discover = connection.discover();
    match report.get(Capability::MetadataDiscovery) {
        Support::Supported => assert!(discover.is_ok(), "{discover:?}"),
        Support::Unsupported => assert!(
            matches!(
                discover,
                Err(Error::Unsupported {
                    capability: Capability::MetadataDiscovery,
                    ref connector,
                }) if connector == "duckdb"
            ),
            "{discover:?}"
        ),
    }

    let cancel = connection.cancel_handle();
    match report.get(Capability::Cancellation) {
        Support::Supported => assert!(cancel.is_ok()),
        Support::Unsupported => assert!(
            matches!(
                cancel,
                Err(Error::Unsupported {
                    capability: Capability::Cancellation,
                    ref connector,
                }) if connector == "duckdb"
            ),
            "{:?}",
            cancel.err()
        ),
    }

    // Query execution and result streaming: rows arrive in bounded batches.
    let mut connection = connection;
    assert_bounded(&mut connection, "SELECT * FROM users ORDER BY id", 2);
    // Writes are unsupported: every write is refused before it runs.
    let write = connection
        .execute("DELETE FROM users", &QueryOptions::default())
        .err();
    assert!(matches!(write, Some(Error::ReadOnly { .. })), "{write:?}");

    // A database file session reports the same and behaves the same.
    let database = DuckDbConnector::from_config(config(
        SourceKind::DuckDb,
        fixture("warehouse.duckdb").to_str().unwrap(),
    ))
    .unwrap();
    assert_eq!(database.capabilities(), report);
    let mut connection = database.connect().unwrap();
    assert_eq!(connection.capabilities(), report);
    assert!(connection.discover().is_ok());
    assert!(connection.cancel_handle().is_ok());
    let write = connection
        .execute("DELETE FROM orders", &QueryOptions::default())
        .err();
    assert!(matches!(write, Some(Error::ReadOnly { .. })), "{write:?}");
}

/// Every relation of `metadata` as `(schema, relation, columns)`, with each
/// column as `(name, declared type, nullable, ordinal)`.
type Relation = (String, String, Vec<(String, String, bool, usize)>);

fn relations(metadata: &SourceMetadata) -> Vec<Relation> {
    metadata
        .schemas
        .iter()
        .flat_map(|schema| {
            schema.tables.iter().map(|table| {
                assert_eq!(table.id.schema(), &schema.id);
                assert!(table.constraints.is_empty(), "{:?}", table.constraints);
                let columns = table
                    .columns
                    .iter()
                    .map(
                        |ColumnMetadata {
                             name,
                             declared_type,
                             nullable,
                             ordinal,
                         }| {
                            (
                                name.clone(),
                                declared_type.clone().unwrap(),
                                *nullable,
                                *ordinal,
                            )
                        },
                    )
                    .collect();
                (
                    schema.id.name().to_string(),
                    table.id.name().to_string(),
                    columns,
                )
            })
        })
        .collect()
}

/// The expected relation `table` in `main` with `columns` as
/// `(name, type, nullable)`, numbered from 0.
fn relation(table: &str, columns: &[(&str, &str, bool)]) -> Relation {
    (
        "main".to_string(),
        table.to_string(),
        columns
            .iter()
            .enumerate()
            .map(|(ordinal, (name, data_type, nullable))| {
                (name.to_string(), data_type.to_string(), *nullable, ordinal)
            })
            .collect(),
    )
}

#[test]
fn several_files_are_queried_together() {
    let users = data("users.csv");
    let payments = data("payments.csv");
    let orders = fixture("orders.parquet");
    let products = fixture("products.json");
    let before = [&users, &payments, &orders, &products].map(|path| fs::read(path).unwrap());

    let mut connection = connect_files(&[&users, &payments]);
    let batch = single_batch(
        &mut connection,
        "SELECT u.name, count(*) AS payments FROM users u JOIN payments p ON p.user_id = u.id \
         GROUP BY u.name ORDER BY u.name",
    );
    assert_eq!(names(&batch.schema()), ["name", "payments"]);
    assert_eq!(texts(&batch, "name"), strings(&["Alice", "Carol", "Erin"]));
    assert_eq!(ints(&batch, "payments"), some([3, 3, 2]));

    // A CSV, a Parquet and a JSON file in one session.
    let mut connection = connect_files(&[&users, &orders, &products]);
    let batch = single_batch(
        &mut connection,
        "SELECT (SELECT count(*) FROM users) AS users, (SELECT count(*) FROM orders) AS orders, \
         (SELECT count(*) FROM products) AS products",
    );
    assert_eq!(ints(&batch, "users"), [Some(5)]);
    assert_eq!(ints(&batch, "orders"), [Some(6)]);
    assert_eq!(ints(&batch, "products"), [Some(6)]);
    let batch = single_batch(
        &mut connection,
        "SELECT u.name, count(*) AS orders, sum(o.amount) AS total FROM users u \
         JOIN orders o ON o.customer = u.name GROUP BY u.name ORDER BY u.name",
    );
    assert_eq!(
        texts(&batch, "name"),
        strings(&["Alice", "Bob", "Carol", "Dan", "Erin"])
    );
    assert_eq!(ints(&batch, "orders"), some([2, 1, 1, 1, 1]));
    assert_eq!(
        reals(&batch, "total"),
        [Some(97.5), Some(18.0), Some(99.99), None, Some(7.25)]
    );

    drop(connection);
    assert_eq!(
        [&users, &payments, &orders, &products].map(|path| fs::read(path).unwrap()),
        before,
        "a fixture changed"
    );
}

#[test]
fn colliding_file_names_are_config_errors() {
    // The same stem in different directories and formats.
    let error = config_error(vec![
        config(SourceKind::File, "a/users.csv"),
        config(SourceKind::File, "b/users.parquet"),
    ]);
    assert!(
        matches!(
            error,
            Error::Config { ref field, ref message }
                if field == "location"
                    && message.contains("`a/users.csv`")
                    && message.contains("`b/users.parquet`")
                    && message.contains("`users`")
        ),
        "{error:?}"
    );

    // Stems that differ only in case, in different directories; DuckDB would
    // resolve both names to one view.
    let upper = scratch("collision-upper").join("Users.csv");
    let lower = scratch("collision-lower").join("users.csv");
    fs::copy(data("users.csv"), &upper).unwrap();
    fs::copy(data("users.csv"), &lower).unwrap();
    let (upper, lower) = (upper.to_str().unwrap(), lower.to_str().unwrap());
    let error = config_error(vec![
        config(SourceKind::File, upper),
        config(SourceKind::File, lower),
    ]);
    assert!(
        matches!(
            error,
            Error::Config { ref field, ref message }
                if field == "location"
                    && message.contains(upper)
                    && message.contains(lower)
                    && message.contains("`Users`")
                    && message.contains("`users`")
        ),
        "{error:?}"
    );

    // The same file given twice.
    let users = data("users.csv");
    let users = users.to_str().unwrap();
    let error = config_error(vec![
        config(SourceKind::File, users),
        config(SourceKind::File, users),
    ]);
    assert!(
        matches!(
            error,
            Error::Config { ref field, ref message }
                if field == "location" && message.contains(users) && message.contains("`users`")
        ),
        "{error:?}"
    );

    // Different stems are fine, whatever their directories.
    assert!(
        DuckDbConnector::from_configs(vec![
            config(SourceKind::File, "a/users.csv"),
            config(SourceKind::File, "a/users_2024.csv"),
        ])
        .is_ok()
    );
}

#[test]
fn an_invalid_file_name_is_a_config_error() {
    let dir = scratch("invalid-name");
    let users = data("users.csv");
    for (name, stem) in [("daily sales.csv", "daily sales"), ("2024.csv", "2024")] {
        // The file exists and is a valid CSV; only its name is refused.
        let path = dir.join(name);
        fs::copy(&users, &path).unwrap();
        for configs in [
            vec![config(SourceKind::File, path.to_str().unwrap())],
            vec![
                config(SourceKind::File, users.to_str().unwrap()),
                config(SourceKind::File, path.to_str().unwrap()),
            ],
        ] {
            let error = config_error(configs);
            assert!(
                matches!(
                    error,
                    Error::Config { ref field, ref message }
                        if field == "location" && message.contains(&format!("`{stem}`"))
                ),
                "{name}: {error:?}"
            );
        }
    }
}

#[test]
fn database_file_answers_tables_and_views() {
    let path = fixture("warehouse.duckdb");
    let before = fs::read(&path).unwrap();
    let mut connection = connect_database(&path);

    let batch = single_batch(&mut connection, "SELECT * FROM orders ORDER BY order_id");
    let schema = batch.schema();
    assert_eq!(
        names(&schema),
        ["order_id", "customer", "amount", "ordered_on", "shipped"]
    );
    assert_eq!(
        data_types(&schema),
        [
            DataType::Int64,
            DataType::Utf8,
            DataType::Float64,
            DataType::Date32,
            DataType::Boolean,
        ]
    );
    assert_eq!(ints(&batch, "order_id"), some(1001..=1006));
    assert_eq!(
        texts(&batch, "customer"),
        strings(&["Alice", "Bob", "Carol", "Dan", "Erin", "Alice"])
    );
    assert_eq!(
        reals(&batch, "amount"),
        [
            Some(42.5),
            Some(18.0),
            Some(99.99),
            None,
            Some(7.25),
            Some(55.0)
        ]
    );
    let ordered_on: Vec<Option<i32>> = column::<Date32Array>(&batch, "ordered_on").iter().collect();
    assert_eq!(ordered_on, some([20456, 20457, 20457, 20458, 20459, 20460]));
    let shipped: Vec<Option<bool>> = column::<BooleanArray>(&batch, "shipped").iter().collect();
    assert_eq!(shipped, some([true, false, true, false, true, true]));

    let batch = single_batch(
        &mut connection,
        "SELECT * FROM shipped_orders ORDER BY order_id",
    );
    assert_eq!(names(&batch.schema()), ["order_id", "customer", "amount"]);
    assert_eq!(ints(&batch, "order_id"), some([1001, 1003, 1005, 1006]));
    assert_eq!(reals(&batch, "amount"), some([42.5, 99.99, 7.25, 55.0]));

    // The stored schema qualifies the names too.
    let batch = single_batch(
        &mut connection,
        "SELECT count(*) AS n FROM main.orders JOIN main.shipped_orders USING (order_id)",
    );
    assert_eq!(ints(&batch, "n"), [Some(4)]);

    drop(connection);
    assert_eq!(fs::read(&path).unwrap(), before, "warehouse.duckdb changed");
}

#[test]
fn database_file_stays_byte_identical_without_sidecars() {
    // The committed fixture, read in place, and a scratch copy alone in its
    // directory.
    let committed = fixture("warehouse.duckdb");
    let dir = scratch("database-sidecars");
    let copy = dir.join("warehouse.duckdb");
    fs::copy(&committed, &copy).unwrap();

    for path in [committed, copy] {
        let parent = path.parent().unwrap();
        let before = fs::read(&path).unwrap();
        let listing = entries(parent);

        let mut connection = connect_database(&path);
        single_batch(&mut connection, "SELECT count(*) FROM orders");
        single_batch(&mut connection, "SELECT * FROM shipped_orders");
        connection.discover().unwrap();
        for sql in [
            "INSERT INTO orders VALUES (1, 'Mallory', 1.0, DATE '2026-01-01', true)",
            "CREATE TABLE probe (a INTEGER)",
            "CHECKPOINT",
        ] {
            let error = connection.execute(sql, &QueryOptions::default()).err();
            assert!(
                matches!(error, Some(Error::ReadOnly { .. })),
                "{sql}: {error:?}"
            );
        }
        // No sidecar appears while the session is open either.
        assert_eq!(entries(parent), listing, "{}", path.display());
        drop(connection);

        assert_eq!(fs::read(&path).unwrap(), before, "{}", path.display());
        assert_eq!(entries(parent), listing, "{}", path.display());
    }
    assert_eq!(entries(&dir), ["warehouse.duckdb"]);
}

#[test]
fn database_file_with_a_misleading_extension_opens() {
    let dir = scratch("database-extension");
    for name in [
        "warehouse.db",
        "warehouse.csv",
        "warehouse.sqlite",
        "warehouse",
    ] {
        let path = dir.join(name);
        fs::copy(fixture("warehouse.duckdb"), &path).unwrap();
        let before = fs::read(&path).unwrap();

        let mut connection = connect_database(&path);
        let batch = single_batch(
            &mut connection,
            "SELECT (SELECT count(*) FROM orders) AS orders, \
             (SELECT count(*) FROM shipped_orders) AS shipped",
        );
        assert_eq!(ints(&batch, "orders"), [Some(6)], "{name}");
        assert_eq!(ints(&batch, "shipped"), [Some(4)], "{name}");
        let tables: Vec<String> = connection
            .discover()
            .unwrap()
            .tables()
            .map(|table| table.id.name().to_string())
            .collect();
        assert_eq!(tables, ["orders", "shipped_orders"], "{name}");

        drop(connection);
        assert_eq!(fs::read(&path).unwrap(), before, "{name}");
    }

    // A file that is not a DuckDB database is a connection error naming it.
    let csv = data("users.csv");
    let location = csv.to_str().unwrap();
    let error = DuckDbConnector::from_config(config(SourceKind::DuckDb, location))
        .unwrap()
        .connect()
        .unwrap_err();
    assert!(
        matches!(error, Error::Connection { ref target, .. } if target == location),
        "{error:?}"
    );
}

#[test]
fn discover_lists_file_relations_with_duckdb_types() {
    let users = data("users.csv");
    let orders = fixture("orders.parquet");
    let products = fixture("products.json");
    let configs = vec![
        SourceConfig::new("people", SourceKind::File, users.to_str().unwrap()).unwrap(),
        SourceConfig::new("sales", SourceKind::File, orders.to_str().unwrap()).unwrap(),
        SourceConfig::new("catalog", SourceKind::File, products.to_str().unwrap()).unwrap(),
    ];
    let connection = DuckDbConnector::from_configs(configs)
        .unwrap()
        .connect()
        .unwrap();

    let metadata = connection.discover().unwrap();
    // The session is named after its first configuration.
    assert_eq!(metadata.source.as_str(), "people");
    assert_eq!(metadata.schemas.len(), 1);
    assert_eq!(metadata.schemas[0].id.source(), &metadata.source);
    assert_eq!(
        relations(&metadata),
        [
            relation(
                "orders",
                &[
                    ("order_id", "BIGINT", true),
                    ("customer", "VARCHAR", true),
                    ("amount", "DOUBLE", true),
                    ("ordered_on", "DATE", true),
                    ("shipped", "BOOLEAN", true),
                ]
            ),
            relation(
                "products",
                &[
                    ("id", "BIGINT", true),
                    ("name", "VARCHAR", true),
                    ("price", "DOUBLE", true),
                    ("category", "VARCHAR", true),
                    ("stock", "BIGINT", true),
                ]
            ),
            relation(
                "users",
                &[
                    ("id", "BIGINT", true),
                    ("name", "VARCHAR", true),
                    ("plan", "VARCHAR", true),
                ]
            ),
        ]
    );

    // A single file is one relation, and discovery is repeatable.
    let single = connect(&users).discover().unwrap();
    assert_eq!(relations(&single), relations(&metadata)[2..]);
    assert_eq!(connection.discover().unwrap(), metadata);
}

#[test]
fn discover_lists_database_tables_and_views() {
    let path = fixture("warehouse.duckdb");
    let before = fs::read(&path).unwrap();
    let connection = connect_database(&path);

    let metadata = connection.discover().unwrap();
    assert_eq!(metadata.source.as_str(), "data");
    // Only the stored table and view: no internal relation, and nothing of the
    // `system` or `temp` databases.
    assert_eq!(
        relations(&metadata),
        [
            relation(
                "orders",
                &[
                    ("order_id", "BIGINT", false),
                    ("customer", "VARCHAR", false),
                    ("amount", "DOUBLE", true),
                    ("ordered_on", "DATE", false),
                    ("shipped", "BOOLEAN", false),
                ]
            ),
            relation(
                "shipped_orders",
                &[
                    ("order_id", "BIGINT", true),
                    ("customer", "VARCHAR", true),
                    ("amount", "DOUBLE", true),
                ]
            ),
        ]
    );

    drop(connection);
    assert_eq!(fs::read(&path).unwrap(), before, "warehouse.duckdb changed");
}

/// What the worker of `cancel_interrupts_a_long_query` reports.
enum Report {
    Handle(noetaxis_core::CancelHandle),
    /// The first error of the long query, or `None` if it finished.
    Long(Option<Error>),
    /// The rows of the query that follows, or its error.
    Next(Result<Vec<Option<i64>>, Error>),
}

#[test]
fn cancel_interrupts_a_long_query() {
    const LIMIT: Duration = Duration::from_secs(30);
    let path = data("users.csv");
    let (reports, received) = mpsc::channel();
    let (go, wait) = mpsc::channel::<()>();

    let worker = thread::spawn(move || {
        let mut connection = connect(&path);
        reports
            .send(Report::Handle(connection.cancel_handle().unwrap()))
            .unwrap();
        // About 10^14 rows: hours, far beyond the limit, unless cancelled.
        let long = match connection.execute(
            "SELECT sum(a.i * b.i) AS total FROM range(10000000) a(i), range(10000000) b(i)",
            &QueryOptions::default(),
        ) {
            Err(error) => Some(error),
            Ok(mut stream) => stream.find_map(Result::err),
        };
        reports.send(Report::Long(long)).unwrap();

        // The test cancels while nothing runs, then lets the next query start.
        wait.recv().unwrap();
        let next = connection
            .execute("SELECT 1::BIGINT AS one", &QueryOptions::default())
            .and_then(|stream| stream.collect::<Result<Vec<_>, Error>>())
            .map(|batches| {
                batches
                    .iter()
                    .flat_map(|batch| ints(batch, "one"))
                    .collect()
            });
        reports.send(Report::Next(next)).unwrap();
    });

    let Ok(Report::Handle(handle)) = received.recv_timeout(LIMIT) else {
        panic!("the worker did not connect within {LIMIT:?}");
    };
    // Give the query time to be running inside the engine, so the interrupt
    // stops DuckDB itself; it must not finish on its own meanwhile.
    assert!(matches!(
        received.recv_timeout(Duration::from_millis(500)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    let started = Instant::now();
    let long = loop {
        assert!(
            started.elapsed() < LIMIT,
            "the query was not cancelled within {LIMIT:?}"
        );
        handle.cancel();
        match received.recv_timeout(Duration::from_millis(5)) {
            Ok(Report::Long(long)) => break long,
            Ok(_) => panic!("unexpected report"),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => panic!("the worker stopped"),
        }
    };
    assert!(matches!(long, Some(Error::Cancelled)), "{long:?}");
    assert!(started.elapsed() < LIMIT);

    // Interrupts while nothing runs do not cancel the next query.
    for _ in 0..3 {
        handle.cancel();
    }
    go.send(()).unwrap();
    let Ok(Report::Next(next)) = received.recv_timeout(LIMIT) else {
        panic!("the next query did not answer within {LIMIT:?}");
    };
    assert_eq!(next.unwrap(), [Some(1)]);
    worker.join().unwrap();
}
