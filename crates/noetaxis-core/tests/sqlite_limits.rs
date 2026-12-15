//! Query limits on the read-only SQLite connector: the row limit and its explicit
//! signal, and the statement timeout, kept apart from cancellation and never
//! leaking into a later query.
//!
//! These tests only read `fixtures/sample.db`; any path they create would live
//! under `CARGO_TARGET_TMPDIR`.

#![cfg(feature = "sqlite")]

use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use noetaxis_core::arrow::array::{Array, Int64Array, RecordBatch, StringArray};
use noetaxis_core::sqlite::{SqliteConnection, SqliteConnector};
use noetaxis_core::{Connection, Connector, Error, QueryOptions, SourceConfig, SourceKind};

/// Counts upwards from 1 without end.
const ENDLESS: &str =
    "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n) SELECT x FROM n";

/// Counts an endless result, so it only ends when it is interrupted.
const NEVER_ENDS: &str =
    "WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM r) SELECT count(*) FROM r";

/// How long a query that is expected to stop may take before the test fails.
const PROMPT: Duration = Duration::from_secs(5);

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample.db")
}

fn connect() -> SqliteConnection {
    let config =
        SourceConfig::new("sample", SourceKind::Sqlite, fixture().to_str().unwrap()).unwrap();
    SqliteConnector::from_config(config)
        .unwrap()
        .connect()
        .unwrap()
}

fn non_zero(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).unwrap()
}

/// Options with batches of `batch` rows and at most `max` result rows.
fn limited(batch: usize, max: usize) -> QueryOptions {
    QueryOptions::with_max_batch_rows(non_zero(batch)).max_rows(non_zero(max))
}

fn timed(timeout: Duration) -> QueryOptions {
    QueryOptions::default().statement_timeout(timeout)
}

/// The integers 1 to `count`, one per row.
fn counting(count: usize) -> String {
    format!(
        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < {count}) \
         SELECT x FROM n"
    )
}

fn ints(batch: &RecordBatch, column: usize) -> &Int64Array {
    batch
        .column(column)
        .as_any()
        .downcast_ref::<Int64Array>()
        .unwrap()
}

fn texts(batch: &RecordBatch, column: usize) -> &StringArray {
    batch
        .column(column)
        .as_any()
        .downcast_ref::<StringArray>()
        .unwrap()
}

/// Every item of a stream until its end: the batches before the first error, and
/// that error.
fn drain(
    connection: &mut SqliteConnection,
    sql: &str,
    options: &QueryOptions,
) -> (Vec<RecordBatch>, Option<Error>) {
    let mut stream = connection.execute(sql, options).unwrap();
    let mut batches = Vec::new();
    loop {
        match stream.next() {
            None => return (batches, None),
            Some(Ok(batch)) => batches.push(batch),
            Some(Err(error)) => {
                assert!(stream.next().is_none(), "the stream goes on after {error}");
                return (batches, Some(error));
            }
        }
    }
}

/// The first column of every batch, which must be integers, and every batch's size.
fn values(batches: &[RecordBatch]) -> (Vec<i64>, Vec<usize>) {
    let values = batches
        .iter()
        .flat_map(|batch| ints(batch, 0).values().iter().copied())
        .collect();
    let sizes = batches.iter().map(RecordBatch::num_rows).collect();
    (values, sizes)
}

/// Runs `sql` to its end and returns the single integer it yields.
fn single_int(connection: &mut SqliteConnection, sql: &str, options: &QueryOptions) -> i64 {
    let (batches, error) = drain(connection, sql, options);
    assert!(error.is_none(), "{sql}: {error:?}");
    assert_eq!(batches.len(), 1, "{sql}");
    assert_eq!(batches[0].num_rows(), 1, "{sql}");
    ints(&batches[0], 0).value(0)
}

/// Runs `sql` with `options` and returns how it ended: `Ok` when every batch
/// arrived, or the first error, from `execute` or from the stream.
fn outcome(
    connection: &mut SqliteConnection,
    sql: &str,
    options: &QueryOptions,
) -> Result<(), Error> {
    let mut stream = connection.execute(sql, options)?;
    stream.try_for_each(|batch| batch.map(|_| ()))
}

#[test]
fn a_cut_off_result_yields_exactly_max_rows_then_the_row_limit() {
    let mut connection = connect();

    let (batches, error) = drain(&mut connection, &counting(100), &limited(3, 7));
    let (numbers, sizes) = values(&batches);
    assert_eq!(numbers, (1..=7).collect::<Vec<i64>>());
    assert_eq!(sizes, [3, 3, 1]);
    assert!(sizes.iter().all(|&size| size <= 3), "{sizes:?}");
    assert!(
        matches!(error, Some(Error::RowLimit { max_rows: 7 })),
        "expected the row limit, got {error:?}"
    );

    // A limit that falls on a batch boundary is still reported.
    let (batches, error) = drain(&mut connection, &counting(100), &limited(3, 6));
    assert_eq!(values(&batches), ((1..=6).collect(), vec![3, 3]));
    assert!(matches!(error, Some(Error::RowLimit { max_rows: 6 })));

    // An endless result is cut off as well: nothing reads past the limit.
    let (batches, error) = drain(&mut connection, ENDLESS, &limited(4, 10));
    assert_eq!(values(&batches), ((1..=10).collect(), vec![4, 4, 2]));
    assert!(matches!(error, Some(Error::RowLimit { max_rows: 10 })));

    // Table rows keep their values and columns.
    let (batches, error) = drain(
        &mut connection,
        "SELECT \"Customer ID\", email FROM Customers ORDER BY \"Customer ID\"",
        &limited(1, 2),
    );
    assert_eq!(values(&batches), (vec![1, 2], vec![1, 1]));
    let emails: Vec<&str> = batches
        .iter()
        .map(|batch| texts(batch, 1).value(0))
        .collect();
    assert_eq!(emails, ["ada@example.com", "grace@example.com"]);
    let error = error.expect("the result was cut off without a signal");
    assert!(
        matches!(error, Error::RowLimit { max_rows: 2 }),
        "{error:?}"
    );
    assert!(!matches!(error, Error::Cancelled | Error::Timeout { .. }));
    assert_eq!(
        error.to_string(),
        "row limit of 2 reached: the result was cut off"
    );

    // The connection runs another query after a cut-off result.
    assert_eq!(
        single_int(
            &mut connection,
            "SELECT count(*) FROM Customers",
            &QueryOptions::default()
        ),
        4
    );
}

#[test]
fn a_row_past_the_limit_is_never_converted() {
    let mut connection = connect();
    let sql = "SELECT * FROM Customers ORDER BY \"Customer ID\"";

    // Unbounded, `notes` is NULL, TEXT and then INTEGER in row 3, which fails.
    let error = outcome(&mut connection, sql, &QueryOptions::default()).unwrap_err();
    assert!(matches!(error, Error::Conversion { .. }), "{error:?}");

    // The first two rows convert, and row 3 lies past the limit, so the query
    // yields them and ends with the row limit, with the default batch bound and
    // with a batch bound on or above the limit.
    // (With one row per batch, the first batch would fix `notes` as NULL.)
    for options in [
        QueryOptions::default().max_rows(non_zero(2)),
        limited(2, 2),
        limited(3, 2),
    ] {
        let (batches, error) = drain(&mut connection, sql, &options);
        assert!(
            matches!(error, Some(Error::RowLimit { max_rows: 2 })),
            "{options:?}: expected the row limit, got {error:?}"
        );
        assert_eq!(values(&batches).0, [1, 2], "{options:?}: the allowed rows");
        let notes: Vec<Option<&str>> = batches
            .iter()
            .flat_map(|batch| texts(batch, 5).iter())
            .collect();
        assert_eq!(notes, [None, Some("prefers email")], "{options:?}");
        let emails: Vec<&str> = batches
            .iter()
            .flat_map(|batch| texts(batch, 1).iter().flatten())
            .collect();
        assert_eq!(emails, ["ada@example.com", "grace@example.com"]);
    }

    // Row 3 is an allowed row, so it is converted and fails.
    let error = outcome(&mut connection, sql, &limited(8192, 3)).unwrap_err();
    assert!(matches!(error, Error::Conversion { .. }), "{error:?}");
}

#[test]
fn a_result_within_the_row_limit_ends_cleanly() {
    let mut connection = connect();

    // Exactly the limit, ending inside the last batch.
    let (batches, error) = drain(&mut connection, &counting(7), &limited(3, 7));
    assert!(error.is_none(), "{error:?}");
    assert_eq!(values(&batches), ((1..=7).collect(), vec![3, 3, 1]));

    // Exactly the limit, ending on a batch boundary.
    let (batches, error) = drain(&mut connection, &counting(6), &limited(3, 6));
    assert!(error.is_none(), "{error:?}");
    assert_eq!(values(&batches), ((1..=6).collect(), vec![3, 3]));

    // Exactly the limit in one batch.
    let (batches, error) = drain(
        &mut connection,
        "SELECT \"Customer ID\" FROM Customers ORDER BY \"Customer ID\"",
        &limited(8192, 4),
    );
    assert!(error.is_none(), "{error:?}");
    assert_eq!(values(&batches), (vec![1, 2, 3, 4], vec![4]));

    // Fewer rows than the limit.
    let (batches, error) = drain(&mut connection, &counting(5), &limited(2, 10));
    assert!(error.is_none(), "{error:?}");
    assert_eq!(values(&batches), ((1..=5).collect(), vec![2, 2, 1]));

    // No rows at all.
    let (batches, error) = drain(
        &mut connection,
        "SELECT \"Customer ID\" FROM Customers WHERE 0",
        &limited(2, 1),
    );
    assert!(error.is_none(), "{error:?}");
    assert!(batches.is_empty());
}

#[test]
fn a_statement_past_its_timeout_fails_with_the_timeout() {
    let mut connection = connect();
    let timeout = Duration::from_millis(150);

    let started = Instant::now();
    let result = outcome(&mut connection, NEVER_ENDS, &timed(timeout));
    let elapsed = started.elapsed();

    let error = result.expect_err("an endless query ended");
    assert!(
        matches!(error, Error::Timeout { timeout: reported } if reported == timeout),
        "expected the timeout, got {error:?}"
    );
    assert!(!matches!(error, Error::Cancelled));
    assert_eq!(error.to_string(), "statement timeout of 150 ms exceeded");
    assert!(elapsed >= timeout, "stopped after {elapsed:?}");
    assert!(elapsed < PROMPT, "stopped only after {elapsed:?}");
}

#[test]
fn the_timeout_counts_the_time_between_batches() {
    let mut connection = connect();
    let timeout = Duration::from_millis(150);
    let options = QueryOptions::with_max_batch_rows(non_zero(10)).statement_timeout(timeout);

    let mut stream = connection.execute(ENDLESS, &options).unwrap();
    assert_eq!(stream.next().unwrap().unwrap().num_rows(), 10);
    thread::sleep(timeout * 2);

    let next = stream.next();
    assert!(
        matches!(next, Some(Err(Error::Timeout { timeout: reported })) if reported == timeout),
        "expected the timeout, got {next:?}"
    );
    assert!(stream.next().is_none(), "a timed out stream stays ended");
}

#[test]
fn a_timeout_does_not_leak_into_later_queries() {
    let mut connection = connect();
    let timeout = Duration::from_millis(150);

    // A query that finishes within its timeout.
    assert_eq!(
        single_int(
            &mut connection,
            "SELECT count(*) FROM Customers",
            &timed(timeout)
        ),
        4
    );

    // A finished query stops its timer at once instead of waiting for it.
    let started = Instant::now();
    assert_eq!(
        single_int(
            &mut connection,
            "SELECT count(*) FROM Orders",
            &timed(Duration::from_secs(60))
        ),
        4
    );
    assert!(started.elapsed() < PROMPT, "took {:?}", started.elapsed());

    // A query that times out.
    let result = outcome(&mut connection, NEVER_ENDS, &timed(timeout));
    assert!(
        matches!(result, Err(Error::Timeout { .. })),
        "expected the timeout, got {result:?}"
    );

    // Past both earlier timeouts, a query without a timeout that itself runs
    // longer than they did returns its exact result.
    thread::sleep(timeout * 3);
    let count = 3_000_000_i64;
    let started = Instant::now();
    let (batches, error) = drain(
        &mut connection,
        &format!(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < {count}) \
             SELECT count(*), sum(x) FROM n"
        ),
        &QueryOptions::default(),
    );
    let elapsed = started.elapsed();
    assert!(error.is_none(), "{error:?}");
    assert_eq!(ints(&batches[0], 0).value(0), count);
    assert_eq!(ints(&batches[0], 1).value(0), count * (count + 1) / 2);
    assert!(
        elapsed > timeout,
        "the further query took only {elapsed:?}, so it cannot show a stale timer"
    );

    // A streamed query is not interrupted between its batches either.
    let mut stream = connection
        .execute(ENDLESS, &QueryOptions::with_max_batch_rows(non_zero(100)))
        .unwrap();
    assert_eq!(stream.next().unwrap().unwrap().num_rows(), 100);
    thread::sleep(timeout * 2);
    let batch = stream.next().unwrap().unwrap();
    assert_eq!(ints(&batch, 0).value(0), 101);
}

#[test]
fn a_cancel_under_a_long_timeout_is_still_a_cancellation() {
    // Finite, so the test ends even if cancellation did not work: the query
    // completes and the assertion below fails.
    const LONG: &str = "WITH RECURSIVE n(x) AS \
         (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 50000000) \
         SELECT count(*) FROM n";

    let mut connection = connect();
    let handle = connection.cancel_handle().unwrap();
    let options = timed(Duration::from_secs(60));
    let done = Arc::new(AtomicBool::new(false));

    let canceller = {
        let done = Arc::clone(&done);
        thread::spawn(move || {
            // An interrupt while no statement runs is a no-op, so keep sending it
            // until the query has observed one.
            while !done.load(Ordering::SeqCst) {
                handle.cancel();
                thread::yield_now();
            }
        })
    };
    let started = Instant::now();
    let result = outcome(&mut connection, LONG, &options);
    done.store(true, Ordering::SeqCst);
    canceller.join().unwrap();

    assert!(
        matches!(result, Err(Error::Cancelled)),
        "expected a cancellation, got {result:?}"
    );
    assert!(started.elapsed() < PROMPT, "took {:?}", started.elapsed());

    // Between batches as well.
    let handle = connection.cancel_handle().unwrap();
    let options =
        QueryOptions::with_max_batch_rows(non_zero(10)).statement_timeout(Duration::from_secs(60));
    let mut stream = connection.execute(ENDLESS, &options).unwrap();
    assert_eq!(stream.next().unwrap().unwrap().num_rows(), 10);
    thread::spawn(move || handle.cancel()).join().unwrap();
    assert!(matches!(stream.next(), Some(Err(Error::Cancelled))));
    assert!(stream.next().is_none());
    drop(stream);

    assert_eq!(
        single_int(&mut connection, "SELECT 1", &QueryOptions::default()),
        1
    );
}
