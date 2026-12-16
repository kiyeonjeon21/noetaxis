//! Profiling and relationship discovery run natively on the read-only SQLite
//! connector: column kinds from the first non-null value of each column, counts
//! and ranges, BLOB top values in hexadecimal, a column of mixed storage classes,
//! a column that cannot be read reported as an observation, a table over the
//! row budget read through a bounded sample, and a profile stopped by its
//! statement timeout or by cancellation.
//!
//! These tests read `fixtures/sample.db`; every database they build lives under
//! `CARGO_TARGET_TMPDIR`.

#![cfg(feature = "sqlite")]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use noetaxis_core::intelligence::sql::Sampling;
use noetaxis_core::intelligence::{
    ColumnExactness, ColumnKind, ColumnProfile, Exactness, ObservationKind, ProfileOptions,
    ProfileReport, Scalar, TableProfile, TopValue, profile, profile_tables,
};
use noetaxis_core::sqlite::{SqliteConnection, SqliteConnector};
use noetaxis_core::{
    CancelHandle, Capabilities, Connection, Connector, Error, QueryOptions, RecordBatchStream,
    Result, SourceConfig, SourceKind, SourceMetadata, SqlDialect,
};

/// How long a profile that is expected to stop may take before the test fails.
const PROMPT: Duration = Duration::from_secs(10);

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

/// A scratch database with one table of 400,000 rows, built once per test
/// process, so that profiling it takes far longer than a few milliseconds.
fn large() -> &'static Path {
    static LARGE: OnceLock<PathBuf> = OnceLock::new();
    LARGE.get_or_init(|| {
        build(
            "large.db",
            "CREATE TABLE large (id INTEGER PRIMARY KEY, label TEXT NOT NULL, amount REAL);
             INSERT INTO large (id, label, amount)
               WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 400000)
               SELECT i, 'label ' || (i * 7919 % 100003), i * 0.5 FROM n;",
        )
    })
}

/// A connection that records every statement it runs.
struct Recording {
    inner: SqliteConnection,
    executed: Vec<String>,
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
        self.inner.dialect()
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

#[test]
fn the_connection_speaks_the_sqlite_dialect() {
    assert_eq!(connect(&fixture()).dialect(), SqlDialect::Sqlite);
}

#[test]
fn sample_db_is_profiled_natively_with_kinds_counts_and_ranges() {
    let mut connection = connect(&fixture());
    let report = profile(
        &mut connection,
        &QueryOptions::default(),
        &ProfileOptions::default(),
    )
    .unwrap();
    assert!(report.observations.is_empty(), "{report:?}");
    let names: Vec<&str> = report.profiles.iter().map(|p| p.table.name()).collect();
    assert_eq!(
        names,
        ["Customers", "OrderItems", "Orders", "Products", "Shipments"]
    );
    // Under the default budget, every table is read whole and exactly.
    for profile in &report.profiles {
        assert_eq!(profile.row_count_exactness, Exactness::Exact);
        assert_eq!((profile.sample_size, profile.sampling), (None, None));
        assert!(
            profile
                .columns
                .iter()
                .all(|column| column.exactness == ColumnExactness::all(Exactness::Exact))
        );
    }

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
    let report = profile(
        &mut connection,
        &QueryOptions::default(),
        &ProfileOptions::default(),
    )
    .unwrap();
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
    let report = profile(
        &mut connection,
        &QueryOptions::default(),
        &ProfileOptions::default(),
    )
    .unwrap();
    let notes = column(table(&report, "Customers"), "notes");
    assert_eq!(notes.kind, ColumnKind::Text);
    assert_eq!(notes.declared_type, None);
    assert_eq!((notes.null_count, notes.distinct_count), (1, 3));
    assert_eq!(
        notes.top_values,
        top(&[("3.5", 1), ("42", 1), ("prefers email", 1)])
    );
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
    let report = profile(
        &mut connection,
        &QueryOptions::default(),
        &ProfileOptions::default(),
    )
    .unwrap();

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

/// AC-4: a table over a lowered budget is read through `LIMIT` alone: its row
/// count is the lower bound, its sample holds the budget's rows, every
/// statistic is sampled and describes the sample, and every statement that
/// reads it is the bounded count or reads the sample; a table within the
/// budget is still read whole.
#[test]
fn a_table_over_the_budget_is_read_through_a_bounded_sample() {
    let path = build(
        "over-budget.db",
        "CREATE TABLE big (id INTEGER PRIMARY KEY, label TEXT, note TEXT);
         INSERT INTO big (id, label, note)
           WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 10)
           SELECT i, 'label ' || (i % 3), CASE WHEN i % 2 = 0 THEN NULL ELSE 'odd' END FROM n;
         CREATE TABLE small (id INTEGER PRIMARY KEY);
         INSERT INTO small (id) VALUES (1), (2), (3), (4);",
    );
    let mut connection = Recording {
        inner: connect(&path),
        executed: Vec::new(),
    };
    let report = profile(
        &mut connection,
        &QueryOptions::default(),
        &ProfileOptions { row_budget: 4 },
    )
    .unwrap();
    assert!(report.observations.is_empty(), "{report:?}");

    let big = table(&report, "big");
    assert_eq!(big.row_count_exactness, Exactness::Estimated);
    assert_eq!(big.row_count, 5);
    assert_eq!(big.sample_size, Some(4));
    assert_eq!(big.sampling, Some(Sampling::Limit { rows: 4 }));
    assert_eq!((big.column_count, big.columns.len()), (3, 3));
    for column in &big.columns {
        assert_eq!(column.exactness, ColumnExactness::all(Exactness::Sampled));
        assert!(column.distinct_count <= 4, "{column:?}");
    }
    let id = column(big, "id");
    assert_eq!(id.kind, ColumnKind::Numeric);
    assert_eq!(id.distinct_count, 4);
    // The null percent divides by the sample size.
    let note = column(big, "note");
    assert_eq!(note.null_percent, note.null_count as f64 / 4.0 * 100.0);

    let small = table(&report, "small");
    assert_eq!(
        (small.row_count, small.row_count_exactness),
        (4, Exactness::Exact)
    );
    assert_eq!(small.sample_size, None);

    let reference = "\"main\".\"big\"";
    let mut reads = 0;
    for statement in &connection.executed {
        for (at, _) in statement.match_indices(reference) {
            let rest = &statement[at + reference.len()..];
            assert!(
                rest.starts_with(" LIMIT 5) AS bounded")
                    || rest.starts_with(" LIMIT 4) AS sampled"),
                "{statement}"
            );
            reads += 1;
        }
    }
    assert!(reads > 2, "{:?}", connection.executed);
}

/// AC-8: a profiling statement past its timeout fails the whole run with
/// [`Error::Timeout`], not with an observation or a partial report.
#[test]
fn a_profile_past_its_statement_timeout_fails_with_the_timeout() {
    let mut connection = connect(large());
    let timeout = Duration::from_millis(5);
    let started = Instant::now();
    let result = profile(
        &mut connection,
        &QueryOptions::default().statement_timeout(timeout),
        &ProfileOptions::default(),
    );
    let elapsed = started.elapsed();
    assert!(
        matches!(result, Err(Error::Timeout { timeout: reported }) if reported == timeout),
        "expected the timeout, got {result:?}"
    );
    assert!(elapsed < PROMPT, "stopped only after {elapsed:?}");

    // The timeout does not leak into a later statement.
    let mut rows = connection
        .execute("SELECT COUNT(*) FROM large", &QueryOptions::default())
        .unwrap();
    assert_eq!(rows.next().unwrap().unwrap().num_rows(), 1);
}

/// AC-8: a profile cancelled through the connection's [`CancelHandle`] from
/// another thread fails with [`Error::Cancelled`], not with an observation, a
/// partial report or the timeout it runs under.
#[test]
fn a_profile_cancelled_from_another_thread_fails_with_the_cancellation() {
    let mut connection = connect(large());
    // Discovered first, so every interrupt below can only meet a profiling
    // statement.
    let metadata = connection.discover().unwrap();
    let handle = connection.cancel_handle().unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let canceller = {
        let done = Arc::clone(&done);
        thread::spawn(move || {
            // An interrupt while no statement runs is a no-op, so keep sending
            // it until the profile has ended.
            while !done.load(Ordering::SeqCst) {
                handle.cancel();
                thread::yield_now();
            }
        })
    };
    let started = Instant::now();
    let result = profile_tables(
        &mut connection,
        metadata.tables(),
        &QueryOptions::default().statement_timeout(Duration::from_secs(60)),
        &ProfileOptions::default(),
    );
    done.store(true, Ordering::SeqCst);
    canceller.join().unwrap();
    assert!(
        matches!(result, Err(Error::Cancelled)),
        "expected a cancellation, got {result:?}"
    );
    assert!(started.elapsed() < PROMPT, "took {:?}", started.elapsed());

    // The connection runs another statement after the cancellation.
    let mut rows = connection
        .execute("SELECT 1 AS one", &QueryOptions::default())
        .unwrap();
    assert_eq!(rows.next().unwrap().unwrap().num_rows(), 1);
}
