//! Query execution on the read-only SQLite connector: Arrow types and values,
//! bounded lazy batches, the read-only check and cancellation.
//!
//! These tests never open `fixtures/sample.db` read-write; every path they create
//! lives under `CARGO_TARGET_TMPDIR`.

#![cfg(feature = "sqlite")]

use std::fs;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use noetaxis_core::arrow::array::{
    Array, BinaryArray, Float64Array, Int64Array, RecordBatch, StringArray,
};
use noetaxis_core::sqlite::{SqliteConnection, SqliteConnector};
use noetaxis_core::{
    Connection, Connector, DataType, Error, QueryOptions, SchemaRef, SourceConfig, SourceKind,
};

/// Counts upwards from 1 without end.
const ENDLESS: &str =
    "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n) SELECT x FROM n";

/// The SQL statements that write, refused before SQLite's own read-only failure.
const WRITES: [&str; 6] = [
    "INSERT INTO Customers (email) VALUES ('probe@example.com')",
    "UPDATE Customers SET email = 'probe@example.com' WHERE \"Customer ID\" = 1",
    "DELETE FROM Customers",
    "CREATE TABLE probe (a INTEGER)",
    "DROP TABLE Shipments",
    "INSERT INTO Customers (email) VALUES ('probe@example.com') RETURNING \"Customer ID\"",
];

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample.db")
}

/// A fresh path under the target tmp dir, with any leftover from a previous run removed.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("noetaxis-core-sqlite-query");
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

fn rows(max: usize) -> QueryOptions {
    QueryOptions::with_max_batch_rows(NonZeroUsize::new(max).unwrap())
}

/// Runs `sql` and collects the schema and every batch, or the first error.
fn run(
    connection: &mut SqliteConnection,
    sql: &str,
    options: &QueryOptions,
) -> Result<(SchemaRef, Vec<RecordBatch>), Error> {
    let stream = connection.execute(sql, options)?;
    let schema = stream.schema();
    let batches = stream.collect::<Result<Vec<_>, Error>>()?;
    Ok((schema, batches))
}

/// Runs `sql` on the fixture and returns its single batch.
fn single_batch(sql: &str) -> RecordBatch {
    let (schema, batches) = run(&mut connect(&fixture()), sql, &QueryOptions::default()).unwrap();
    assert_eq!(batches.len(), 1, "{sql}");
    let batch = batches.into_iter().next().unwrap();
    assert_eq!(batch.schema(), schema);
    batch
}

fn ints(batch: &RecordBatch, column: usize) -> &Int64Array {
    batch
        .column(column)
        .as_any()
        .downcast_ref::<Int64Array>()
        .unwrap()
}

fn reals(batch: &RecordBatch, column: usize) -> &Float64Array {
    batch
        .column(column)
        .as_any()
        .downcast_ref::<Float64Array>()
        .unwrap()
}

fn texts(batch: &RecordBatch, column: usize) -> &StringArray {
    batch
        .column(column)
        .as_any()
        .downcast_ref::<StringArray>()
        .unwrap()
}

fn blobs(batch: &RecordBatch, column: usize) -> &BinaryArray {
    batch
        .column(column)
        .as_any()
        .downcast_ref::<BinaryArray>()
        .unwrap()
}

/// Whether cell `index` is null, including in a `Null` array, which has no validity
/// buffer and so reports its nulls only as logical nulls.
fn logically_null(array: &dyn Array, index: usize) -> bool {
    array
        .logical_nulls()
        .is_some_and(|nulls| nulls.is_null(index))
}

fn data_types(schema: &SchemaRef) -> Vec<DataType> {
    schema
        .fields()
        .iter()
        .map(|field| field.data_type().clone())
        .collect()
}

/// Asserts the fixture still has the bytes it had before and no sidecar file.
fn assert_fixture_untouched(before: &[u8]) {
    let path = fixture();
    assert_eq!(fs::read(&path).unwrap(), before, "the fixture changed");
    for suffix in ["-journal", "-wal", "-shm"] {
        let mut sidecar = path.clone().into_os_string();
        sidecar.push(suffix);
        assert!(
            !Path::new(&sidecar).exists(),
            "{} exists",
            Path::new(&sidecar).display()
        );
    }
}

#[test]
fn literals_map_each_storage_class_to_its_arrow_type() {
    let batch = single_batch(
        "SELECT 42 AS i, -2.5 AS r, 'naïve' AS t, x'00ff10' AS b, NULL AS n, '' AS e, 0 AS z",
    );
    let schema = batch.schema();

    assert_eq!(
        data_types(&schema),
        [
            DataType::Int64,
            DataType::Float64,
            DataType::Utf8,
            DataType::Binary,
            DataType::Null,
            DataType::Utf8,
            DataType::Int64,
        ]
    );
    assert!(schema.fields().iter().all(|field| field.is_nullable()));
    assert_eq!(batch.num_rows(), 1);

    assert_eq!(ints(&batch, 0).value(0), 42);
    assert_eq!(reals(&batch, 1).value(0), -2.5);
    assert_eq!(texts(&batch, 2).value(0), "naïve");
    assert_eq!(blobs(&batch, 3).value(0), [0x00, 0xff, 0x10]);
    // A `Null` array has no validity buffer, so Arrow reports its nulls as
    // logical nulls rather than through `is_null`.
    assert!(logically_null(batch.column(4).as_ref(), 0));
    assert_eq!(batch.column(4).logical_null_count(), 1);
    assert!(!batch.column(5).is_null(0));
    assert_eq!(texts(&batch, 5).value(0), "");
    assert!(!batch.column(6).is_null(0));
    assert_eq!(ints(&batch, 6).value(0), 0);
}

#[test]
fn fixture_text_and_integer_columns_keep_null_apart_from_empty_and_zero() {
    let batch = single_batch(
        "SELECT \"Customer ID\", \"Display Name\", is_active FROM Customers ORDER BY \"Customer ID\"",
    );
    let schema = batch.schema();

    assert_eq!(
        data_types(&schema),
        [DataType::Int64, DataType::Utf8, DataType::Int64]
    );
    assert!(schema.field(1).is_nullable());

    assert_eq!(ints(&batch, 0).values(), &[1, 2, 3, 4]);

    let names = texts(&batch, 1);
    assert_eq!(names.value(0), "Ada Lovelace");
    assert!(names.is_null(1), "Display Name of customer 2 is NULL");
    assert!(!names.is_null(2), "an empty Display Name is not NULL");
    assert_eq!(names.value(2), "");
    assert_eq!(names.value(3), "Edsger Dijkstra");
    assert_eq!(names.null_count(), 1);

    let active = ints(&batch, 2);
    assert!(!active.is_null(2), "is_active 0 is not NULL");
    assert_eq!(active.values(), &[1, 1, 0, 1]);
    assert_eq!(active.null_count(), 0);
}

#[test]
fn fixture_real_and_blob_columns_decode_with_their_nulls() {
    let batch = single_batch("SELECT sku, price, thumbnail FROM Products ORDER BY sku");
    assert_eq!(
        data_types(&batch.schema()),
        [DataType::Utf8, DataType::Float64, DataType::Binary]
    );

    let skus = texts(&batch, 0);
    assert_eq!(
        (0..skus.len()).map(|i| skus.value(i)).collect::<Vec<_>>(),
        ["SKU-1", "SKU-2", "SKU-3"]
    );
    assert_eq!(reals(&batch, 1).values(), &[4.5, 1.25, 39.95]);

    let thumbnails = blobs(&batch, 2);
    assert_eq!(
        thumbnails.value(0),
        [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]
    );
    assert!(thumbnails.is_null(1));
    assert_eq!(thumbnails.value(2), [0x00, 0xff, 0x10]);

    let totals = single_batch("SELECT id, total FROM Orders ORDER BY id");
    assert_eq!(totals.schema().field(1).data_type(), &DataType::Float64);
    let total = reals(&totals, 1);
    assert_eq!(total.value(0), 48.95);
    // SQLite stores 12.0 in the DECIMAL column as INTEGER 12.
    assert_eq!(total.value(1), 12.0);
    assert!(total.is_null(2));
    assert_eq!(total.value(3), 43.7);
}

#[test]
fn a_declared_fractional_column_is_real_whatever_its_first_values() {
    // The first batch holds only order 2, whose total SQLite stored as INTEGER 12.
    let (schema, batches) = run(
        &mut connect(&fixture()),
        "SELECT total FROM Orders WHERE total IS NOT NULL ORDER BY id = 2 DESC, id",
        &rows(1),
    )
    .unwrap();
    assert_eq!(schema.field(0).data_type(), &DataType::Float64);
    let values: Vec<f64> = batches
        .iter()
        .flat_map(|batch| reals(batch, 0).values().to_vec())
        .collect();
    assert_eq!(values, [12.0, 48.95, 43.7]);

    // A declared column that is NULL in the whole first batch is still REAL.
    let batch = single_batch("SELECT total FROM Orders WHERE total IS NULL");
    assert_eq!(batch.schema().field(0).data_type(), &DataType::Float64);
    assert!(reals(&batch, 0).is_null(0));

    // An expression has no declared type, so its first value still fixes it.
    let batch = single_batch("SELECT total + 0 AS t FROM Orders WHERE id = 2");
    assert_eq!(batch.schema().field(0).data_type(), &DataType::Int64);
}

#[test]
fn declared_types_decide_which_columns_take_integers_as_reals() {
    let path = scratch("declared-types.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE t (n NUMERIC, f FLOAT, b BOOLEAN, d DATETIME, big DECIMAL(30,0));
         INSERT INTO t VALUES (7, 3, 1, '2024-01-01', 9007199254740992),
                              (7.25, 3.5, 0, 1700000000, 9007199254740993);",
    )
    .unwrap();
    drop(db);
    let mut connection = connect(&path);

    let (schema, batches) = run(
        &mut connection,
        "SELECT n, f, b FROM t",
        &QueryOptions::default(),
    )
    .unwrap();
    assert_eq!(
        data_types(&schema),
        [DataType::Float64, DataType::Float64, DataType::Int64]
    );
    assert_eq!(reals(&batches[0], 0).values(), &[7.0, 7.25]);
    assert_eq!(reals(&batches[0], 1).values(), &[3.0, 3.5]);
    assert_eq!(ints(&batches[0], 2).values(), &[1, 0]);

    // DATETIME fixes nothing, so text then an integer is still a mixed column.
    match connection.execute("SELECT d FROM t", &QueryOptions::default()) {
        Err(Error::Conversion { column, message }) => {
            assert_eq!(column, "d");
            assert!(
                message.contains("expected TEXT values, found INTEGER"),
                "{message}"
            );
        }
        other => panic!("expected a conversion error, got {:?}", other.map(|_| ())),
    }

    // 2^53 is exact in a REAL; 2^53 + 1 is not, so it is refused rather than rounded.
    match connection.execute("SELECT big FROM t", &QueryOptions::default()) {
        Err(Error::Conversion { column, message }) => {
            assert_eq!(column, "big");
            assert!(
                message.contains("INTEGER 9007199254740993 at result row 2"),
                "{message}"
            );
            assert!(message.contains("CAST the column AS TEXT"), "{message}");
        }
        other => panic!("expected a conversion error, got {:?}", other.map(|_| ())),
    }
    let batch = run(
        &mut connection,
        "SELECT CAST(big AS TEXT) AS big FROM t",
        &QueryOptions::default(),
    )
    .unwrap()
    .1
    .remove(0);
    let big = texts(&batch, 0);
    assert_eq!(big.value(0), "9007199254740992");
    assert_eq!(big.value(1), "9007199254740993");
}

#[test]
fn leading_nulls_are_kept_when_a_later_value_fixes_the_type() {
    let batch = single_batch("VALUES (NULL), (NULL), (7)");
    assert_eq!(batch.schema().field(0).data_type(), &DataType::Int64);
    let column = ints(&batch, 0);
    assert!(column.is_null(0));
    assert!(column.is_null(1));
    assert_eq!(column.value(2), 7);
}

#[test]
fn a_mixed_storage_class_column_is_a_conversion_error() {
    // In "Customer ID" order, notes holds NULL, TEXT, INTEGER and REAL.
    let sql = "SELECT notes FROM Customers ORDER BY \"Customer ID\"";
    let mut connection = connect(&fixture());

    // All four rows fit the first batch: TEXT fixes the type, and the INTEGER
    // in row 3 fails while `execute` steps that batch.
    match connection.execute(sql, &QueryOptions::default()) {
        Err(Error::Conversion { column, message }) => {
            assert_eq!(column, "notes");
            assert!(
                message.contains("expected TEXT values, found INTEGER at result row 3"),
                "{message}"
            );
            assert!(message.contains("CAST(... AS TEXT)"), "{message}");
        }
        Err(other) => panic!("expected a conversion error, got {other:?}"),
        Ok(_) => panic!("expected a conversion error, got a stream"),
    }

    // A first batch of two rows yields them, then the stream ends with the error.
    let mut stream = connection.execute(sql, &rows(2)).unwrap();
    assert_eq!(stream.schema().field(0).data_type(), &DataType::Utf8);
    let first = stream.next().unwrap().unwrap();
    assert!(first.column(0).is_null(0));
    assert_eq!(texts(&first, 0).value(1), "prefers email");
    assert!(matches!(
        stream.next(),
        Some(Err(Error::Conversion { ref column, .. })) if column == "notes"
    ));
    assert!(stream.next().is_none());
    drop(stream);

    // A first batch holding only NULL fixes the column to Null.
    let mut stream = connection.execute(sql, &rows(1)).unwrap();
    assert_eq!(stream.schema().field(0).data_type(), &DataType::Null);
    assert_eq!(stream.next().unwrap().unwrap().num_rows(), 1);
    match stream.next() {
        Some(Err(Error::Conversion { column, message })) => {
            assert_eq!(column, "notes");
            assert!(
                message.contains("expected only NULL values") && message.contains("found TEXT"),
                "{message}"
            );
            assert!(message.contains("ORDER BY \"notes\" IS NULL"), "{message}");
            assert!(!message.contains("batch size"), "{message}");
        }
        other => panic!("expected a conversion error, got {other:?}"),
    }
    assert!(stream.next().is_none());
}

/// The CAST target the conversion error of `sql` suggests.
fn suggested_cast(sql: &str) -> String {
    match connect(&fixture()).execute(sql, &QueryOptions::default()) {
        Err(Error::Conversion { message, .. }) => {
            let (_, target) = message
                .split_once("CAST(... AS ")
                .unwrap_or_else(|| panic!("no CAST suggested: {message}"));
            target.trim_end_matches(')').to_string()
        }
        Err(other) => panic!("expected a conversion error for {sql}, got {other:?}"),
        Ok(_) => panic!("expected a conversion error for {sql}, got a stream"),
    }
}

#[test]
fn the_suggested_cast_does_not_truncate() {
    for (sql, target) in [
        ("SELECT 1 AS a UNION ALL SELECT 2.5", "REAL"),
        ("SELECT 2.5 AS a UNION ALL SELECT 1", "REAL"),
        ("SELECT 1 AS a UNION ALL SELECT 'one'", "TEXT"),
        ("SELECT 'one' AS a UNION ALL SELECT 2.5", "TEXT"),
        ("SELECT 'one' AS a UNION ALL SELECT x'ff'", "BLOB"),
        ("SELECT x'ff' AS a UNION ALL SELECT 1", "BLOB"),
    ] {
        assert_eq!(suggested_cast(sql), target, "{sql}");
    }

    // Following the suggestion keeps 2.5 rather than truncating it to 2.
    let batch =
        single_batch("SELECT CAST(a AS REAL) AS a FROM (SELECT 1 AS a UNION ALL SELECT 2.5)");
    assert_eq!(reals(&batch, 0).values(), &[1.0, 2.5]);
}

#[test]
fn cast_gives_a_mixed_column_one_type() {
    let batch =
        single_batch("SELECT CAST(notes AS TEXT) AS notes FROM Customers ORDER BY \"Customer ID\"");
    assert_eq!(batch.schema().field(0).data_type(), &DataType::Utf8);
    let notes = texts(&batch, 0);
    assert!(notes.is_null(0));
    assert_eq!(notes.value(1), "prefers email");
    assert_eq!(notes.value(2), "42");
    assert_eq!(notes.value(3), "3.5");
}

#[test]
fn an_all_null_column_and_an_empty_result_are_null_typed() {
    let batch = single_batch("SELECT id, shipped_at FROM Shipments WHERE shipped_at IS NULL");
    assert_eq!(
        data_types(&batch.schema()),
        [DataType::Int64, DataType::Null]
    );
    assert_eq!(batch.num_rows(), 1);
    assert!(logically_null(batch.column(1).as_ref(), 0));
    assert_eq!(ints(&batch, 0).value(0), 2);

    let (schema, batches) = run(
        &mut connect(&fixture()),
        "SELECT \"Customer ID\", email FROM Customers WHERE 0",
        &QueryOptions::default(),
    )
    .unwrap();
    assert_eq!(data_types(&schema), [DataType::Null, DataType::Null]);
    assert_eq!(schema.field(0).name(), "Customer ID");
    assert!(batches.is_empty(), "an empty result yields no batch");
}

#[test]
fn field_names_keep_their_case_and_spaces() {
    let batch = single_batch(
        "SELECT \"Customer ID\", \"Display Name\", email AS \"eMail Address\", \
         is_active AS IsActive FROM Customers",
    );
    let names: Vec<&str> = batch
        .schema_ref()
        .fields()
        .iter()
        .map(|field| field.name().as_str())
        .collect();
    assert_eq!(
        names,
        ["Customer ID", "Display Name", "eMail Address", "IsActive"]
    );
}

#[test]
fn a_large_result_arrives_in_bounded_batches() {
    for (total, bound, sizes) in [
        (25, 4, vec![4, 4, 4, 4, 4, 4, 1]),
        (12, 4, vec![4, 4, 4]),
        (3, 10, vec![3]),
    ] {
        let sql = format!(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < {total}) \
             SELECT x FROM n"
        );
        let (schema, batches) = run(&mut connect(&fixture()), &sql, &rows(bound)).unwrap();

        let mut values = Vec::new();
        for batch in &batches {
            assert!(batch.num_rows() <= bound, "a batch exceeds the bound");
            assert!(batch.num_rows() > 0, "an empty batch");
            assert_eq!(batch.schema(), schema);
            values.extend(ints(batch, 0).values().iter().copied());
        }
        assert_eq!(
            batches
                .iter()
                .map(RecordBatch::num_rows)
                .collect::<Vec<_>>(),
            sizes
        );
        assert_eq!(values, (1..=total).collect::<Vec<i64>>());
    }
}

#[test]
fn an_endless_result_is_stepped_on_demand() {
    let mut connection = connect(&fixture());
    let mut stream = connection.execute(ENDLESS, &rows(100)).unwrap();

    let first = stream.next().unwrap().unwrap();
    let second = stream.next().unwrap().unwrap();
    assert_eq!(first.num_rows(), 100);
    assert_eq!(second.num_rows(), 100);
    let values: Vec<i64> = [&first, &second]
        .iter()
        .flat_map(|batch| ints(batch, 0).values().iter().copied())
        .collect();
    assert_eq!(values, (1..=200).collect::<Vec<i64>>());
    drop(stream);

    let batch = run(&mut connection, "SELECT 1", &QueryOptions::default())
        .unwrap()
        .1;
    assert_eq!(ints(&batch[0], 0).value(0), 1);
}

#[test]
fn write_statements_are_refused_as_read_only() {
    let before = fs::read(fixture()).unwrap();
    let mut connection = connect(&fixture());

    for sql in WRITES {
        match connection.execute(sql, &QueryOptions::default()) {
            Err(error @ Error::ReadOnly { .. }) => {
                assert!(error.to_string().contains("read-only"), "{error}");
            }
            Err(other) => panic!("expected a read-only error for {sql}, got {other:?}"),
            Ok(_) => panic!("{sql} was not refused"),
        }
    }
    drop(connection);

    assert_fixture_untouched(&before);
}

#[test]
fn check_statement_refuses_what_execute_refuses_and_runs_nothing() {
    let before = fs::read(fixture()).unwrap();
    let attached = scratch("checked-attached.db");
    let mut connection = connect(&fixture());

    let attach = format!("ATTACH DATABASE '{}' AS x", attached.display());
    for sql in WRITES
        .into_iter()
        .chain(["SELECT 1; DELETE FROM Customers", "PRAGMA user_version = 7"])
        .chain([attach.as_str()])
    {
        match connection.check_statement(sql) {
            Err(error @ Error::ReadOnly { .. }) => {
                assert!(error.to_string().contains("read-only"), "{error}");
            }
            other => panic!("expected a read-only error for {sql}, got {other:?}"),
        }
    }
    // SQL SQLite cannot prepare is a query error, as from execute.
    assert!(matches!(
        connection.check_statement("SELECT * FROM no_such_table"),
        Err(Error::Query { .. })
    ));
    assert!(
        connection
            .check_statement("SELECT count(*) FROM Customers")
            .is_ok()
    );

    // Nothing ran: the connection still reads, and no file was made.
    let (_, batches) = run(
        &mut connection,
        "SELECT count(*) FROM Customers",
        &QueryOptions::default(),
    )
    .unwrap();
    assert_eq!(ints(&batches[0], 0).value(0), 4);
    drop(connection);
    assert!(!attached.exists(), "ATTACH created {}", attached.display());
    assert_fixture_untouched(&before);
}

#[test]
fn statements_that_change_files_or_the_connection_are_refused() {
    let before = fs::read(fixture()).unwrap();
    let attached = scratch("attached.db");
    let vacuumed = scratch("vacuumed.db");
    let mut connection = connect(&fixture());

    for sql in [
        format!("ATTACH DATABASE '{}' AS x", attached.display()),
        format!("VACUUM INTO '{}'", vacuumed.display()),
        "SELECT 1; DELETE FROM Customers".to_string(),
        "SELECT 1; SELECT 2".to_string(),
        "PRAGMA user_version = 7".to_string(),
        "PRAGMA journal_mode = WAL".to_string(),
        "PRAGMA query_only = 0".to_string(),
        "DETACH DATABASE x".to_string(),
        "BEGIN IMMEDIATE".to_string(),
        "VACUUM".to_string(),
        // Setter pragmas that echo the value they set, so they return a column.
        "PRAGMA locking_mode=EXCLUSIVE".to_string(),
        "PRAGMA main.LOCKING_MODE = 'exclusive'".to_string(),
        "PRAGMA soft_heap_limit=1".to_string(),
        "PRAGMA hard_heap_limit=1".to_string(),
        "PRAGMA mmap_size=0".to_string(),
        "PRAGMA busy_timeout=1".to_string(),
        "PRAGMA journal_size_limit(0)".to_string(),
        "PRAGMA max_page_count = 1".to_string(),
        // Pragmas that act without a value, directly and behind a table-valued
        // function.
        "PRAGMA optimize".to_string(),
        "SELECT * FROM pragma_optimize".to_string(),
        "PRAGMA shrink_memory".to_string(),
        "PRAGMA wal_checkpoint".to_string(),
        "PRAGMA incremental_vacuum".to_string(),
    ] {
        match connection.execute(&sql, &QueryOptions::default()) {
            Err(error @ Error::ReadOnly { .. }) => {
                assert!(error.to_string().contains("read-only"), "{error}");
            }
            Err(other) => panic!("expected a read-only error for {sql}, got {other:?}"),
            Ok(_) => panic!("{sql} was not refused"),
        }
    }

    // The refused statements left the connection as it was.
    let (_, batches) = run(
        &mut connection,
        "SELECT count(*) FROM Customers",
        &QueryOptions::default(),
    )
    .unwrap();
    assert_eq!(ints(&batches[0], 0).value(0), 4);
    let mut setting = |pragma: &str| {
        run(
            &mut connection,
            &format!("PRAGMA {pragma}"),
            &QueryOptions::default(),
        )
        .unwrap()
        .1
        .remove(0)
    };
    assert_eq!(texts(&setting("locking_mode"), 0).value(0), "normal");
    assert_eq!(ints(&setting("soft_heap_limit"), 0).value(0), 0);
    assert_eq!(ints(&setting("hard_heap_limit"), 0).value(0), 0);
    drop(connection);

    assert!(!attached.exists(), "ATTACH created {}", attached.display());
    assert!(
        !vacuumed.exists(),
        "VACUUM INTO created {}",
        vacuumed.display()
    );
    assert_fixture_untouched(&before);
}

#[test]
fn pragmas_that_read_still_run() {
    let before = fs::read(fixture()).unwrap();
    let mut connection = connect(&fixture());

    for (sql, rows) in [
        ("PRAGMA table_info(Customers)", 6),
        ("PRAGMA main.table_xinfo = 'Customers'", 6),
        ("PRAGMA index_list(Customers)", 1),
        ("PRAGMA foreign_key_list(Orders)", 1),
        ("PRAGMA foreign_key_check(Orders)", 0),
        ("PRAGMA integrity_check(5)", 1),
        ("PRAGMA quick_check", 1),
        ("PRAGMA user_version", 1),
        ("PRAGMA locking_mode", 1),
        ("PRAGMA soft_heap_limit", 1),
        ("SELECT name FROM pragma_table_info('Customers')", 6),
        ("SELECT * FROM pragma_index_list('Customers', 'main')", 1),
    ] {
        match run(&mut connection, sql, &QueryOptions::default()) {
            Ok((_, batches)) => assert_eq!(
                batches.iter().map(RecordBatch::num_rows).sum::<usize>(),
                rows,
                "{sql}"
            ),
            Err(error) => panic!("{sql} was refused: {error:?}"),
        }
    }

    // Discovery reads the schema through the same pragmas.
    assert!(!connection.discover().unwrap().schemas[0].tables.is_empty());
    drop(connection);

    assert_fixture_untouched(&before);
}

#[test]
fn a_pragma_sqlite_does_not_count_as_read_only_points_to_its_table_valued_form() {
    let before = fs::read(fixture()).unwrap();
    let mut connection = connect(&fixture());

    // The authorizer allows a pragma without a value, but SQLite does not count
    // journal_mode as read-only, so the statement check refuses it.
    for sql in [
        "PRAGMA journal_mode",
        "  /* setting */ pragma main.journal_mode",
    ] {
        match connection.execute(sql, &QueryOptions::default()) {
            Err(Error::ReadOnly { message }) => assert!(
                message.contains("PRAGMA journal_mode")
                    && message.contains("SELECT * FROM pragma_journal_mode"),
                "{sql}: {message}"
            ),
            other => panic!(
                "{sql}: expected a read-only error, got {:?}",
                other.map(|_| ())
            ),
        }
    }

    // The form the message names runs and reads the setting.
    let (_, batches) = run(
        &mut connection,
        "SELECT * FROM pragma_journal_mode",
        &QueryOptions::default(),
    )
    .unwrap();
    assert_eq!(texts(&batches[0], 0).value(0), "delete");

    // A refused statement that is not a PRAGMA keeps the general message.
    match connection.execute("DELETE FROM Customers", &QueryOptions::default()) {
        Err(Error::ReadOnly { message }) => {
            assert!(!message.contains("pragma_"), "{message}");
        }
        other => panic!("expected a read-only error, got {:?}", other.map(|_| ())),
    }
    drop(connection);

    assert_fixture_untouched(&before);
}

#[test]
fn a_syntax_error_is_a_query_error() {
    let mut connection = connect(&fixture());
    for sql in [
        "SELEC 1",
        "SELECT * FROM NoSuchTable",
        "SELECT 1; SELEC 2",
        "",
    ] {
        match connection.execute(sql, &QueryOptions::default()) {
            Err(Error::Query { message, .. }) => assert!(!message.is_empty()),
            Err(other) => panic!("expected a query error for {sql:?}, got {other:?}"),
            Ok(_) => panic!("{sql:?} ran"),
        }
    }
}

#[test]
fn cancel_between_batches_ends_the_stream_as_cancelled() {
    let mut connection = connect(&fixture());
    let handle = connection.cancel_handle().unwrap();

    let mut stream = connection.execute(ENDLESS, &rows(10)).unwrap();
    assert_eq!(stream.next().unwrap().unwrap().num_rows(), 10);

    std::thread::spawn(move || handle.cancel()).join().unwrap();

    assert!(matches!(stream.next(), Some(Err(Error::Cancelled))));
    assert!(stream.next().is_none(), "a cancelled stream stays ended");
    drop(stream);

    let (_, batches) = run(&mut connection, "SELECT 1", &QueryOptions::default()).unwrap();
    assert_eq!(ints(&batches[0], 0).value(0), 1);
}

#[test]
fn cancel_interrupts_a_query_blocked_in_execute() {
    // Finite, so the test ends even if cancellation did not work: the query
    // completes and the assertion below fails.
    const LONG: &str = "WITH RECURSIVE n(x) AS \
         (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 50000000) \
         SELECT count(*) FROM n";

    let mut connection = connect(&fixture());
    let handle = connection.cancel_handle().unwrap();
    let done = Arc::new(AtomicBool::new(false));

    let canceller = {
        let done = Arc::clone(&done);
        std::thread::spawn(move || {
            // An interrupt while no statement runs is a no-op, so keep sending it
            // until the query has observed one.
            while !done.load(Ordering::SeqCst) {
                handle.cancel();
                std::thread::yield_now();
            }
        })
    };

    let outcome = connection
        .execute(LONG, &QueryOptions::default())
        .map(|mut stream| stream.next().map(|batch| batch.map(|_| ())));
    done.store(true, Ordering::SeqCst);
    canceller.join().unwrap();

    assert!(
        matches!(outcome, Err(Error::Cancelled)),
        "expected a cancellation, got {outcome:?}"
    );

    let (_, batches) = run(&mut connection, "SELECT 1", &QueryOptions::default()).unwrap();
    assert_eq!(ints(&batches[0], 0).value(0), 1);
}

#[test]
fn cancel_before_any_query_does_not_affect_the_next_query() {
    let mut connection = connect(&fixture());
    let handle = connection.cancel_handle().unwrap();

    handle.cancel();
    handle.cancel();

    let (_, batches) = run(
        &mut connection,
        "SELECT count(*) FROM Orders",
        &QueryOptions::default(),
    )
    .unwrap();
    assert_eq!(ints(&batches[0], 0).value(0), 4);

    // Cancelling after a query finished does not reach the next one either.
    handle.cancel();
    let mut stream = connection.execute(ENDLESS, &rows(5)).unwrap();
    assert_eq!(stream.next().unwrap().unwrap().num_rows(), 5);
    assert_eq!(stream.next().unwrap().unwrap().num_rows(), 5);
}
