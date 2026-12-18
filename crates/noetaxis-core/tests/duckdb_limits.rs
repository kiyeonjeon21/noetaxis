//! Query and session limits on the contained DuckDB connector: the row limit and
//! its explicit signal, the statement timeout, kept apart from cancellation and
//! never leaking into a later query, and the memory and thread limits every
//! session opens with.
//!
//! These tests read the frozen files in `/fixtures/data` and the DuckDB database
//! fixture in `tests/fixtures` in place, and write nothing.

#![cfg(feature = "duckdb")]

use std::num::{NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use noetaxis_core::arrow::array::{Array, Int64Array, RecordBatch, StringArray};
use noetaxis_core::duckdb::{DuckDbConnection, DuckDbConnector, DuckDbLimits};
use noetaxis_core::{Connection, Connector, Error, QueryOptions, SourceConfig, SourceKind};

/// Counts the rows of a range far too large to finish: about 10^11 rows, many
/// minutes of work, unless it is interrupted.
const NEVER_ENDS: &str = "SELECT count(*) FROM range(100000000000) t(i) WHERE i % 7 = 3";

/// Streams the integers from 0 upwards, far more of them than any test reads.
const ENDLESS: &str = "SELECT i FROM range(100000000000) t(i)";

/// How long a query that is expected to stop may take before the test fails.
const PROMPT: Duration = Duration::from_secs(5);

/// A timeout that a step expected to succeed under it stays well within, even
/// on a busy machine.
/// The short timeouts of these tests only bound queries that must time out:
/// a query on the fixture or the first chunk of a stream can take longer than
/// 150 ms when other tests load the CPU, as on a GitHub runner, and would then
/// time out where the test expects a result.
const AMPLE: Duration = Duration::from_secs(2);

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

fn connector(kind: SourceKind, path: &Path) -> DuckDbConnector {
    let config = SourceConfig::new("data", kind, path.to_str().unwrap()).unwrap();
    DuckDbConnector::from_config(config).unwrap()
}

/// A session over `fixtures/data/events.csv`, ten rows with ids 1 to 10.
fn events() -> DuckDbConnection {
    connector(SourceKind::File, &data("events.csv"))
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
    connection: &mut DuckDbConnection,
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
fn single_int(connection: &mut DuckDbConnection, sql: &str, options: &QueryOptions) -> i64 {
    let (batches, error) = drain(connection, sql, options);
    assert!(error.is_none(), "{sql}: {error:?}");
    assert_eq!(batches.len(), 1, "{sql}");
    assert_eq!(batches[0].num_rows(), 1, "{sql}");
    ints(&batches[0], 0).value(0)
}

/// Runs `sql` with `options` and returns how it ended: `Ok` when every batch
/// arrived, or the first error, from `execute` or from the stream.
fn outcome(
    connection: &mut DuckDbConnection,
    sql: &str,
    options: &QueryOptions,
) -> Result<(), Error> {
    let mut stream = connection.execute(sql, options)?;
    stream.try_for_each(|batch| batch.map(|_| ()))
}

#[test]
fn a_cut_off_result_yields_exactly_max_rows_then_the_row_limit() {
    let mut connection = events();

    let (batches, error) = drain(
        &mut connection,
        "SELECT id, event_type FROM events ORDER BY id",
        &limited(2, 3),
    );
    let (ids, sizes) = values(&batches);
    assert_eq!(ids, [1, 2, 3]);
    assert_eq!(sizes, [2, 1]);
    assert!(sizes.iter().all(|&size| size <= 2), "{sizes:?}");
    let kinds: Vec<&str> = batches
        .iter()
        .flat_map(|batch| texts(batch, 1).iter().map(Option::unwrap))
        .collect();
    assert_eq!(kinds, ["login", "login", "view"]);
    let error = error.expect("the result was cut off without a signal");
    assert!(
        matches!(error, Error::RowLimit { max_rows: 3 }),
        "expected the row limit, got {error:?}"
    );
    assert!(!matches!(error, Error::Cancelled | Error::Timeout { .. }));
    assert_eq!(
        error.to_string(),
        "row limit of 3 reached: the result was cut off"
    );

    // The connection answers another query after a cut-off result.
    assert_eq!(
        single_int(
            &mut connection,
            "SELECT count(*) FROM events",
            &QueryOptions::default()
        ),
        10
    );
}

#[test]
fn the_row_limit_cuts_inside_an_engine_chunk() {
    const SQL: &str = "SELECT i FROM range(10000) t(i) ORDER BY i";
    const MAX: usize = 3001;
    let mut connection = events();

    // With the default bound each batch is one engine chunk; the limit must fall
    // inside one of them for this test to mean anything.
    let (chunks, error) = drain(&mut connection, SQL, &QueryOptions::default());
    assert!(error.is_none(), "{error:?}");
    let (_, chunk_sizes) = values(&chunks);
    assert!(chunk_sizes.len() > 2, "{chunk_sizes:?}");
    let mut boundary = 0;
    for size in &chunk_sizes {
        boundary += size;
        assert_ne!(boundary, MAX, "the limit falls on a chunk boundary");
    }

    for bound in [8192, 1000, 7] {
        let (batches, error) = drain(&mut connection, SQL, &limited(bound, MAX));
        let (numbers, sizes) = values(&batches);
        assert_eq!(
            numbers,
            (0..MAX as i64).collect::<Vec<_>>(),
            "bound {bound}"
        );
        assert!(
            sizes.iter().all(|&size| size > 0 && size <= bound),
            "bound {bound}: {sizes:?}"
        );
        assert!(
            matches!(error, Some(Error::RowLimit { max_rows: MAX })),
            "bound {bound}: expected the row limit, got {error:?}"
        );
    }

    // An endless result is cut off as well: nothing reads past the limit.
    let started = Instant::now();
    let (batches, error) = drain(&mut connection, ENDLESS, &limited(4, 10));
    assert_eq!(values(&batches), ((0..10).collect(), vec![4, 4, 2]));
    assert!(matches!(error, Some(Error::RowLimit { max_rows: 10 })));
    assert!(started.elapsed() < PROMPT, "took {:?}", started.elapsed());

    assert_eq!(
        single_int(
            &mut connection,
            "SELECT count(*) FROM events",
            &QueryOptions::default()
        ),
        10
    );
}

#[test]
fn a_result_within_the_row_limit_ends_cleanly() {
    let mut connection = events();
    let sql = "SELECT id FROM events ORDER BY id";

    // Exactly the limit, and one row fewer than the limit.
    for max in [10, 11] {
        for bound in [3, 8192] {
            let (batches, error) = drain(&mut connection, sql, &limited(bound, max));
            assert!(error.is_none(), "max {max}, bound {bound}: {error:?}");
            let (ids, sizes) = values(&batches);
            assert_eq!(ids, (1..=10).collect::<Vec<i64>>(), "max {max}");
            assert!(
                sizes.iter().all(|&size| size <= bound),
                "max {max}, bound {bound}: {sizes:?}"
            );
        }
    }

    // Exactly the limit, ending on a batch boundary.
    let (batches, error) = drain(&mut connection, sql, &limited(5, 10));
    assert!(error.is_none(), "{error:?}");
    assert_eq!(values(&batches), ((1..=10).collect(), vec![5, 5]));

    // No rows at all.
    let (batches, error) = drain(
        &mut connection,
        "SELECT id FROM events WHERE id > 100",
        &limited(2, 1),
    );
    assert!(error.is_none(), "{error:?}");
    assert!(batches.is_empty());
}

#[test]
fn a_statement_past_its_timeout_fails_with_the_timeout() {
    let mut connection = events();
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

    // A large cross join stops the same way.
    let started = Instant::now();
    let result = outcome(
        &mut connection,
        "SELECT sum(a.i * b.i) FROM range(10000000) a(i), range(10000000) b(i)",
        &timed(timeout),
    );
    assert!(
        matches!(result, Err(Error::Timeout { timeout: reported }) if reported == timeout),
        "expected the timeout, got {result:?}"
    );
    assert!(started.elapsed() < PROMPT, "took {:?}", started.elapsed());
}

#[test]
fn the_timeout_counts_the_time_between_chunks() {
    let mut connection = events();
    // The first chunk has to arrive within the timeout, so it is ample.
    let timeout = AMPLE;

    // With the default bound each batch is a whole engine chunk, so the next
    // batch needs a fetch, which sees the expired timeout first.
    // The timeout runs from the start of the statement, so a sleep of the whole
    // timeout after the first chunk is past it.
    let mut stream = connection.execute(ENDLESS, &timed(timeout)).unwrap();
    let first = stream.next().unwrap().unwrap();
    assert_eq!(ints(&first, 0).value(0), 0);
    thread::sleep(timeout + timeout / 4);

    let next = stream.next();
    assert!(
        matches!(next, Some(Err(Error::Timeout { timeout: reported })) if reported == timeout),
        "expected the timeout, got {next:?}"
    );
    assert!(stream.next().is_none(), "a timed out stream stays ended");
}

#[test]
fn a_timeout_does_not_leak_into_later_queries() {
    let mut connection = events();
    let timeout = Duration::from_millis(150);

    // A query that finishes within its timeout.
    assert_eq!(
        single_int(
            &mut connection,
            "SELECT count(*) FROM events",
            &timed(AMPLE)
        ),
        10
    );

    // A finished query stops its timer at once instead of waiting for it.
    let started = Instant::now();
    assert_eq!(
        single_int(
            &mut connection,
            "SELECT max(id) FROM events",
            &timed(Duration::from_secs(60))
        ),
        10
    );
    assert!(started.elapsed() < PROMPT, "took {:?}", started.elapsed());

    // A query that times out.
    let result = outcome(&mut connection, NEVER_ENDS, &timed(timeout));
    assert!(
        matches!(result, Err(Error::Timeout { .. })),
        "expected the timeout, got {result:?}"
    );

    // Past every earlier timeout, a query without a timeout returns its exact
    // result.
    thread::sleep(AMPLE + timeout);
    let (batches, error) = drain(
        &mut connection,
        "SELECT count(*), sum(i)::BIGINT FROM range(10000000) t(i)",
        &QueryOptions::default(),
    );
    assert!(error.is_none(), "{error:?}");
    assert_eq!(ints(&batches[0], 0).value(0), 10_000_000);
    assert_eq!(ints(&batches[0], 1).value(0), 49_999_995_000_000);

    // A streamed query is not interrupted between its chunks either.
    let mut stream = connection
        .execute(ENDLESS, &QueryOptions::default())
        .unwrap();
    let first = stream.next().unwrap().unwrap();
    let after = first.num_rows() as i64;
    thread::sleep(timeout * 2);
    let batch = stream.next().unwrap().unwrap();
    assert_eq!(ints(&batch, 0).value(0), after);
    drop(stream);

    let (batches, error) = drain(
        &mut connection,
        "SELECT id FROM events ORDER BY id",
        &timed(Duration::from_secs(60)),
    );
    assert!(error.is_none(), "{error:?}");
    assert_eq!(values(&batches).0, (1..=10).collect::<Vec<i64>>());
}

#[test]
fn a_cancel_under_a_long_timeout_is_still_a_cancellation() {
    // About 10^14 rows: hours, unless cancelled.
    const LONG: &str = "SELECT sum(a.i * b.i) FROM range(10000000) a(i), range(10000000) b(i)";

    let mut connection = events();
    let handle = connection.cancel_handle().unwrap();
    let options = timed(Duration::from_secs(60));
    let done = Arc::new(AtomicBool::new(false));

    let canceller = {
        let done = Arc::clone(&done);
        thread::spawn(move || {
            // `execute` clears a request made before it started, and DuckDB
            // ignores an interrupt while nothing runs, so keep cancelling until
            // the query has observed it.
            while !done.load(Ordering::SeqCst) {
                handle.cancel();
                thread::sleep(Duration::from_millis(1));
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

    // Between chunks as well.
    let handle = connection.cancel_handle().unwrap();
    let mut stream = connection.execute(ENDLESS, &options).unwrap();
    assert!(stream.next().unwrap().is_ok());
    thread::spawn(move || handle.cancel()).join().unwrap();
    assert!(matches!(stream.next(), Some(Err(Error::Cancelled))));
    assert!(stream.next().is_none());
    drop(stream);

    assert_eq!(
        single_int(
            &mut connection,
            "SELECT 1::BIGINT",
            &QueryOptions::default()
        ),
        1
    );
}

/// The value of setting `name` as the session reports it.
fn setting(connection: &mut DuckDbConnection, name: &str) -> String {
    let (batches, error) = drain(
        connection,
        &format!("SELECT current_setting('{name}')::VARCHAR"),
        &QueryOptions::default(),
    );
    assert!(error.is_none(), "{name}: {error:?}");
    texts(&batches[0], 0).value(0).to_string()
}

/// The bytes of a size as DuckDB prints it, such as `512.0 MiB` or `1000 bytes`.
///
/// DuckDB prints one decimal of the largest binary unit, so the value is exact
/// only for a size that is a multiple of a tenth of that unit; the tests use such
/// sizes.
fn rendered_bytes(text: &str) -> u64 {
    let (number, unit) = text.split_once(' ').unwrap();
    let multiplier: u64 = match unit {
        "byte" | "bytes" => 1,
        "KiB" => 1 << 10,
        "MiB" => 1 << 20,
        "GiB" => 1 << 30,
        "TiB" => 1 << 40,
        other => panic!("unexpected unit in {text:?}: {other}"),
    };
    let (whole, tenths) = number.split_once('.').unwrap_or((number, "0"));
    let whole: u64 = whole.parse().unwrap();
    let tenths: u64 = tenths.parse().unwrap();
    whole * multiplier + tenths * multiplier / 10
}

/// The thread count and memory limit in bytes the session reports.
fn reported_limits(connection: &mut DuckDbConnection) -> (usize, u64) {
    let threads = setting(connection, "threads").parse().unwrap();
    let memory = rendered_bytes(&setting(connection, "memory_limit"));
    (threads, memory)
}

#[test]
fn rendered_bytes_reads_duckdb_sizes() {
    assert_eq!(rendered_bytes("1000 bytes"), 1000);
    assert_eq!(rendered_bytes("512.0 MiB"), 512 << 20);
    assert_eq!(rendered_bytes("1.5 GiB"), 3 << 29);
    assert_eq!(rendered_bytes("4.0 GiB"), 4 << 30);
}

#[test]
fn a_session_reports_the_configured_memory_limit_and_threads() {
    let limits = DuckDbLimits {
        memory_limit_bytes: NonZeroU64::new(512 << 20).unwrap(),
        threads: non_zero(2),
    };

    let file = connector(SourceKind::File, &data("events.csv")).with_limits(limits);
    assert_eq!(file.limits(), limits);
    let mut connection = file.connect().unwrap();
    assert_eq!(setting(&mut connection, "memory_limit"), "512.0 MiB");
    assert_eq!(reported_limits(&mut connection), (2, 512 << 20));
    // The limits leave queries working.
    assert_eq!(
        single_int(
            &mut connection,
            "SELECT count(*) FROM events",
            &QueryOptions::default()
        ),
        10
    );

    // The same on a session over several files, opened through `from_configs`.
    let configs = ["events.csv", "users.csv"]
        .iter()
        .map(|name| SourceConfig::new("data", SourceKind::File, data(name).to_str().unwrap()))
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let limits = DuckDbLimits {
        memory_limit_bytes: NonZeroU64::new(3 << 29).unwrap(),
        threads: non_zero(3),
    };
    let mut connection = DuckDbConnector::from_configs(configs)
        .unwrap()
        .with_limits(limits)
        .connect()
        .unwrap();
    assert_eq!(setting(&mut connection, "memory_limit"), "1.5 GiB");
    assert_eq!(reported_limits(&mut connection), (3, 3 << 29));

    // And on the DuckDB database file.
    let limits = DuckDbLimits {
        memory_limit_bytes: NonZeroU64::new(256 << 20).unwrap(),
        threads: non_zero(1),
    };
    let mut connection = connector(SourceKind::DuckDb, &fixture("warehouse.duckdb"))
        .with_limits(limits)
        .connect()
        .unwrap();
    assert_eq!(reported_limits(&mut connection), (1, 256 << 20));
    assert_eq!(
        single_int(
            &mut connection,
            "SELECT count(*) FROM orders",
            &QueryOptions::default()
        ),
        6
    );
}

#[test]
fn a_session_without_limits_reports_the_defaults() {
    assert_eq!(
        DuckDbLimits::default(),
        DuckDbLimits {
            memory_limit_bytes: DuckDbLimits::DEFAULT_MEMORY_LIMIT_BYTES,
            threads: DuckDbLimits::DEFAULT_THREADS,
        }
    );
    assert_eq!(DuckDbLimits::DEFAULT_MEMORY_LIMIT_BYTES.get(), 4 << 30);
    assert_eq!(DuckDbLimits::DEFAULT_THREADS.get(), 4);

    let defaults = (
        DuckDbLimits::DEFAULT_THREADS.get(),
        DuckDbLimits::DEFAULT_MEMORY_LIMIT_BYTES.get(),
    );
    for connector in [
        connector(SourceKind::File, &data("events.csv")),
        connector(SourceKind::DuckDb, &fixture("warehouse.duckdb")),
    ] {
        assert_eq!(connector.limits(), DuckDbLimits::default());
        let mut connection = connector.connect().unwrap();
        assert_eq!(setting(&mut connection, "memory_limit"), "4.0 GiB");
        assert_eq!(reported_limits(&mut connection), defaults);
    }
}

#[test]
fn sql_cannot_change_the_memory_limit_or_threads() {
    let limits = DuckDbLimits {
        memory_limit_bytes: NonZeroU64::new(512 << 20).unwrap(),
        threads: non_zero(2),
    };
    for connector in [
        connector(SourceKind::File, &data("events.csv")),
        connector(SourceKind::DuckDb, &fixture("warehouse.duckdb")),
    ] {
        let mut connection = connector.with_limits(limits).connect().unwrap();
        for sql in [
            "SET memory_limit = '1TB'",
            "SET GLOBAL memory_limit = '1TB'",
            "SET threads = 64",
            "SET GLOBAL threads = 64",
            "RESET memory_limit",
            "RESET threads",
            "PRAGMA memory_limit = '1TB'",
            "PRAGMA threads = 64",
        ] {
            let result = outcome(&mut connection, sql, &QueryOptions::default());
            assert!(result.is_err(), "{sql} ran");
        }
        assert_eq!(reported_limits(&mut connection), (2, 512 << 20));
    }
}
