//! Query limits on the PostgreSQL connector, against the fixture server: the row
//! limit and its explicit signal, and the statement timeout, kept apart from
//! cancellation and never leaking into a later query.
//!
//! `postgres_support` describes the server and when these tests skip or fail.

#![cfg(feature = "postgres")]

mod postgres_support;

use std::num::NonZeroUsize;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use noetaxis_core::arrow::array::{Array, Int32Array, Int64Array, StringArray};
use noetaxis_core::postgres::{PostgresConnection, PostgresConnector};
use noetaxis_core::{Connection, Connector, Error, QueryOptions, RecordBatch};

use postgres_support::{READER_PASSWORD, Url, server};

/// How long a query that is expected to stop may take before the test fails.
const PROMPT: Duration = Duration::from_secs(3);

/// How long a test waits for the server to show a query start or end.
const SERVER_DEADLINE: Duration = Duration::from_secs(10);

/// A result far too long to read: `generate_series` in the select list yields its
/// rows one by one as the portal fetches them, so only the rows fetched are made.
const HUGE: &str = "SELECT generate_series(1, 1000000000) AS g";

fn connect(url: &Url) -> PostgresConnection {
    PostgresConnector::from_url("fixture", &url.build())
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
    format!("SELECT g FROM generate_series(1, {count}) AS g")
}

fn column<T: 'static>(batch: &RecordBatch, index: usize) -> &T {
    batch.column(index).as_any().downcast_ref::<T>().unwrap()
}

/// Asserts that `error` holds no form of the read-only role's password.
fn assert_no_password(error: &Error) {
    let text = format!("{error} {error:?}");
    for leak in [READER_PASSWORD, "pw:42", "noetaxis/pw"] {
        assert!(!text.contains(leak), "{text}");
    }
}

/// Every item of a stream until its end: the batches before the first error, and
/// that error.
fn drain(
    connection: &mut PostgresConnection,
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
                assert_no_password(&error);
                assert!(stream.next().is_none(), "the stream goes on after {error}");
                return (batches, Some(error));
            }
        }
    }
}

/// The first column of every batch, which must be `integer`, and every batch's
/// size.
fn values(batches: &[RecordBatch]) -> (Vec<i32>, Vec<usize>) {
    let values = batches
        .iter()
        .flat_map(|batch| column::<Int32Array>(batch, 0).values().to_vec())
        .collect();
    let sizes = batches.iter().map(RecordBatch::num_rows).collect();
    (values, sizes)
}

/// Runs `sql` with `options` and returns how it ended: `Ok` with every batch, or
/// the first error, from `execute` or from the stream.
fn outcome(
    connection: &mut PostgresConnection,
    sql: &str,
    options: &QueryOptions,
) -> Result<Vec<RecordBatch>, Error> {
    let result = connection
        .execute(sql, options)
        .and_then(|stream| stream.collect::<Result<Vec<_>, _>>());
    if let Err(error) = &result {
        assert_no_password(error);
    }
    result
}

/// The one text value of a one-row, one-column result.
fn single_text(connection: &mut PostgresConnection, sql: &str, options: &QueryOptions) -> String {
    let batches = outcome(connection, sql, options).unwrap();
    assert_eq!(batches.len(), 1, "{sql}");
    assert_eq!(batches[0].num_rows(), 1, "{sql}");
    column::<StringArray>(&batches[0], 0).value(0).to_string()
}

/// Asserts that the connection runs a query and gets its exact result.
fn assert_usable(connection: &mut PostgresConnection) {
    let (batches, error) = drain(connection, "SELECT 1 AS one", &QueryOptions::default());
    assert!(error.is_none(), "{error:?}");
    assert_eq!(values(&batches), (vec![1], vec![1]));
}

#[test]
fn a_cut_off_result_yields_exactly_max_rows_then_the_row_limit() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.reader());

    let (batches, error) = drain(&mut connection, &counting(100), &limited(3, 7));
    let (numbers, sizes) = values(&batches);
    assert_eq!(numbers, (1..=7).collect::<Vec<i32>>());
    assert_eq!(sizes, [3, 3, 1]);
    assert!(sizes.iter().all(|&size| size <= 3), "{sizes:?}");
    assert!(
        matches!(error, Some(Error::RowLimit { max_rows: 7 })),
        "expected the row limit, got {error:?}"
    );

    // A limit that falls on a batch boundary is still reported.
    let (batches, error) = drain(&mut connection, &counting(100), &limited(3, 6));
    assert_eq!(values(&batches), ((1..=6).collect(), vec![3, 3]));
    assert!(
        matches!(error, Some(Error::RowLimit { max_rows: 6 })),
        "{error:?}"
    );

    // A result too long to read is cut off promptly: dropping the stream stops
    // the query on the server.
    let started = Instant::now();
    let (batches, error) = drain(&mut connection, HUGE, &limited(4, 10));
    assert_eq!(values(&batches), ((1..=10).collect(), vec![4, 4, 2]));
    assert!(
        matches!(error, Some(Error::RowLimit { max_rows: 10 })),
        "{error:?}"
    );
    assert_usable(&mut connection);
    assert!(started.elapsed() < PROMPT, "took {:?}", started.elapsed());

    // Table rows keep their values and columns.
    let (batches, error) = drain(
        &mut connection,
        "SELECT id, sku FROM shop.products ORDER BY id",
        &limited(1, 2),
    );
    assert_eq!(values(&batches), (vec![1, 2], vec![1, 1]));
    let skus: Vec<&str> = batches
        .iter()
        .map(|batch| column::<StringArray>(batch, 1).value(0))
        .collect();
    assert_eq!(skus, ["KB-01", "MS-01"]);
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
    let batches = outcome(
        &mut connection,
        "SELECT count(*) AS n FROM shop.products",
        &QueryOptions::default(),
    )
    .unwrap();
    assert_eq!(column::<Int64Array>(&batches[0], 0).value(0), 3);
}

#[test]
fn a_row_past_the_limit_is_never_converted() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.reader());
    // Row 3 holds `infinity`, which has no Arrow Date32 value.
    let sql = "SELECT i, d FROM (VALUES (1, DATE '2024-01-01'), (2, DATE '2024-01-02'), \
               (3, 'infinity'::date)) AS t(i, d) ORDER BY i";

    let error = outcome(&mut connection, sql, &QueryOptions::default()).unwrap_err();
    assert!(matches!(error, Error::Conversion { .. }), "{error:?}");

    // The first two rows convert, and row 3 lies past the limit, so the query
    // yields them and ends with the row limit, with the default batch bound and
    // with smaller ones.
    for options in [
        QueryOptions::default().max_rows(non_zero(2)),
        limited(1, 2),
        limited(2, 2),
        limited(3, 2),
    ] {
        let (batches, error) = drain(&mut connection, sql, &options);
        assert!(
            matches!(error, Some(Error::RowLimit { max_rows: 2 })),
            "{options:?}: expected the row limit, got {error:?}"
        );
        assert_eq!(values(&batches).0, [1, 2], "{options:?}: the allowed rows");
        assert!(
            batches
                .iter()
                .all(|batch| batch.num_rows() <= options.max_batch_rows.get()),
            "{options:?}"
        );
        assert_usable(&mut connection);
    }

    // Row 3 is an allowed row, so it is converted and fails.
    let error = outcome(&mut connection, sql, &limited(8192, 3)).unwrap_err();
    assert!(matches!(error, Error::Conversion { .. }), "{error:?}");
    assert_usable(&mut connection);
}

#[test]
fn a_result_within_the_row_limit_ends_cleanly() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.reader());

    // Exactly the limit, ending inside the last batch.
    let (batches, error) = drain(&mut connection, &counting(7), &limited(3, 7));
    assert!(error.is_none(), "{error:?}");
    assert_eq!(values(&batches), ((1..=7).collect(), vec![3, 3, 1]));

    // Exactly the limit, ending on a batch boundary.
    let (batches, error) = drain(&mut connection, &counting(6), &limited(3, 6));
    assert!(error.is_none(), "{error:?}");
    assert_eq!(values(&batches), ((1..=6).collect(), vec![3, 3]));

    // Exactly the limit in one batch, from a table.
    let (batches, error) = drain(
        &mut connection,
        "SELECT id FROM shop.products ORDER BY id",
        &limited(8192, 3),
    );
    assert!(error.is_none(), "{error:?}");
    assert_eq!(values(&batches), (vec![1, 2, 3], vec![3]));

    // Fewer rows than the limit.
    let (batches, error) = drain(&mut connection, &counting(5), &limited(2, 10));
    assert!(error.is_none(), "{error:?}");
    assert_eq!(values(&batches), ((1..=5).collect(), vec![2, 2, 1]));

    // No rows at all.
    let (batches, error) = drain(
        &mut connection,
        "SELECT id FROM shop.products WHERE false",
        &limited(2, 1),
    );
    assert!(error.is_none(), "{error:?}");
    assert!(batches.is_empty());
}

#[test]
fn a_statement_past_its_timeout_fails_with_the_timeout() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.reader());
    let timeout = Duration::from_millis(200);

    // `pg_sleep` returns `void`, which has no Arrow mapping, so it is called in
    // the FROM clause.
    let started = Instant::now();
    let result = outcome(
        &mut connection,
        "SELECT true AS slept FROM pg_sleep(5)",
        &timed(timeout),
    );
    let elapsed = started.elapsed();

    let error = result.expect_err("a five-second sleep ended within its timeout");
    assert!(
        matches!(error, Error::Timeout { timeout: reported } if reported == timeout),
        "expected the timeout, got {error:?}"
    );
    assert!(!matches!(error, Error::Cancelled));
    assert_eq!(error.to_string(), "statement timeout of 200 ms exceeded");
    assert!(elapsed >= timeout, "stopped after {elapsed:?}");
    assert!(elapsed < PROMPT, "stopped only after {elapsed:?}");

    // A later batch that runs past the timeout ends the stream with it.
    let options = QueryOptions::with_max_batch_rows(non_zero(1)).statement_timeout(timeout);
    let (batches, error) = drain(
        &mut connection,
        "SELECT g, (SELECT g FROM pg_sleep(CASE WHEN g = 1 THEN 0 ELSE 5 END)) AS slept \
         FROM generate_series(1, 2) AS g",
        &options,
    );
    assert_eq!(values(&batches), (vec![1], vec![1]));
    assert!(
        matches!(error, Some(Error::Timeout { timeout: reported }) if reported == timeout),
        "expected the timeout, got {error:?}"
    );

    assert_usable(&mut connection);
}

#[test]
fn a_timeout_does_not_leak_into_later_queries() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.reader());
    let timeout = Duration::from_millis(200);
    let default = single_text(
        &mut connection,
        "SHOW statement_timeout",
        &QueryOptions::default(),
    );

    // A query that finishes within its timeout, and sees it in effect.
    assert_eq!(
        single_text(&mut connection, "SHOW statement_timeout", &timed(timeout)),
        "200ms"
    );

    // A query that times out.
    let result = outcome(
        &mut connection,
        "SELECT true AS slept FROM pg_sleep(5)",
        &timed(timeout),
    );
    assert!(
        matches!(result, Err(Error::Timeout { .. })),
        "expected the timeout, got {result:?}"
    );

    // A query whose stream is dropped while its transaction is open, with a
    // timeout that its prepare, bind and first fetch each stay within on a
    // busy machine: with 200 ms, CI run 50463302541 saw its bind run out.
    let dropped_timeout = Duration::from_secs(2);
    let mut stream = connection
        .execute(
            HUGE,
            &QueryOptions::with_max_batch_rows(non_zero(2)).statement_timeout(dropped_timeout),
        )
        .unwrap();
    assert_eq!(stream.next().unwrap().unwrap().num_rows(), 2);
    drop(stream);

    // A query without a timeout that sleeps longer than both earlier
    // timeouts returns its row.
    let slept = dropped_timeout + Duration::from_millis(200);
    let started = Instant::now();
    let batches = outcome(
        &mut connection,
        &format!("SELECT 7 AS slept FROM pg_sleep({})", slept.as_secs_f64()),
        &QueryOptions::default(),
    )
    .unwrap();
    assert!(started.elapsed() >= slept);
    assert_eq!(values(&batches), (vec![7], vec![1]));

    // The session's own setting is untouched.
    assert_eq!(
        single_text(
            &mut connection,
            "SHOW statement_timeout",
            &QueryOptions::default()
        ),
        default
    );
}

#[test]
fn the_timeout_bounds_each_fetch_of_the_portal_not_the_whole_result() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.reader());
    let timeout = Duration::from_millis(500);
    // Each row sleeps 100 ms on the server, so a fetch of 2 rows takes about
    // 200 ms and the 8 rows about 800 ms in total.
    // The sleep's argument depends on the row: a function scan whose arguments
    // do not change is not run again for the next row.
    let sql = "SELECT g, (SELECT g FROM pg_sleep(0.1 + g * 0)) AS slept \
               FROM generate_series(1, 8) AS g";

    // The server's time over all fetches exceeds the timeout, while each fetch
    // stays well within it.
    let options = QueryOptions::with_max_batch_rows(non_zero(2)).statement_timeout(timeout);
    let started = Instant::now();
    let batches = outcome(&mut connection, sql, &options).unwrap();
    let elapsed = started.elapsed();
    assert!(elapsed > timeout + timeout / 2, "took only {elapsed:?}");
    assert_eq!(values(&batches), ((1..=8).collect(), vec![2, 2, 2, 2]));

    // The time the consumer spends between batches does not count either.
    let options = QueryOptions::with_max_batch_rows(non_zero(1)).statement_timeout(timeout);
    let mut stream = connection.execute(&counting(3), &options).unwrap();
    let mut batches = Vec::new();
    for item in stream.by_ref() {
        batches.push(item.unwrap());
        thread::sleep(timeout + timeout / 5);
    }
    drop(stream);
    assert_eq!(values(&batches), ((1..=3).collect(), vec![1, 1, 1]));

    // One fetch of all 8 rows runs past the timeout.
    let options = QueryOptions::with_max_batch_rows(non_zero(8)).statement_timeout(timeout);
    let started = Instant::now();
    let result = outcome(&mut connection, sql, &options);
    let elapsed = started.elapsed();
    assert!(
        matches!(result, Err(Error::Timeout { timeout: reported }) if reported == timeout),
        "expected the timeout, got {result:?}"
    );
    assert!(elapsed < Duration::from_millis(800), "took {elapsed:?}");

    assert_usable(&mut connection);
}

#[test]
fn a_cancel_under_a_long_timeout_is_still_a_cancellation() {
    let Some(server) = server() else { return };
    let mut observer = connect(&server.admin());
    let mut connection = connect(&server.reader());
    let cancel = connection.cancel_handle().unwrap();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let marker = format!("noetaxis-limits-cancel-{}-{nanos}", std::process::id());
    let sql = format!("SELECT /* {marker} */ true AS slept FROM pg_sleep(60)");
    // Longer than the server's largest statement_timeout, which it is cut to.
    let options = timed(Duration::from_secs(365 * 24 * 60 * 60));

    let (sender, receiver) = mpsc::channel();
    let query = thread::spawn(move || {
        let result = outcome(&mut connection, &sql, &options).map(drop);
        drop(sender.send((result, connection)));
    });
    let running = format!(
        "SELECT count(*) AS n FROM pg_stat_activity \
         WHERE state = 'active' AND pid <> pg_backend_pid() AND query LIKE '%{marker}%'"
    );
    let deadline = Instant::now() + SERVER_DEADLINE;
    loop {
        let batches = outcome(&mut observer, &running, &QueryOptions::default()).unwrap();
        if column::<Int64Array>(&batches[0], 0).value(0) == 1 {
            break;
        }
        assert!(Instant::now() < deadline, "the query never started");
        thread::sleep(Duration::from_millis(20));
    }

    let cancelled_at = Instant::now();
    cancel.cancel();
    let (result, mut connection) = receiver
        .recv_timeout(PROMPT)
        .unwrap_or_else(|_| panic!("the query still ran {PROMPT:?} after cancel"));
    assert!(cancelled_at.elapsed() < PROMPT);
    assert!(
        matches!(result, Err(Error::Cancelled)),
        "expected a cancellation, got {result:?}"
    );
    query.join().unwrap();

    assert_usable(&mut connection);
}
