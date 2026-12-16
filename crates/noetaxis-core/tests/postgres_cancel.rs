//! Server-side cancellation through the PostgreSQL connector's `CancelHandle`,
//! against the fixture server.
//!
//! `postgres_support` describes the server and when these tests skip or fail.
//! A query to cancel carries a marker comment unique to the test run, so a
//! second connection can see in `pg_stat_activity` whether a backend still
//! runs it.

#![cfg(feature = "postgres")]

mod postgres_support;

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use noetaxis_core::arrow::array::{Array, Int32Array, Int64Array};
use noetaxis_core::postgres::{PostgresConnection, PostgresConnector};
use noetaxis_core::{CancelHandle, Connection, Connector, Error, QueryOptions, RecordBatch};

use postgres_support::{Server, Url, server};

/// How long a test waits for the server to show a query start or end.
const SERVER_DEADLINE: Duration = Duration::from_secs(10);

/// How soon after the cancel request a cancelled query must have ended, far
/// below the 60 seconds it would otherwise sleep.
const CANCEL_BOUND: Duration = Duration::from_secs(5);

/// How many cancel requests are sent while the session is idle, per TLS mode.
const IDLE_CANCELS: usize = 300;

/// How many short queries race the cancel requests at least.
const RACING_QUERIES: usize = 300;

/// How long the short queries go on past [`RACING_QUERIES`] while no cancel
/// request has landed on one yet.
/// Only a few percent of the requests land on a running statement (5 to 11 of
/// 300 queries on a local run), so a fixed number of rounds can end with none
/// on a slower host, as it did on a GitHub runner with 147 requests sent.
const RACING_DEADLINE: Duration = Duration::from_secs(60);

fn connect(url: &Url) -> PostgresConnection {
    PostgresConnector::from_url("fixture", &url.build())
        .unwrap()
        .connect()
        .unwrap()
}

/// The read-only role's URL with TLS (`verify-full`) and without it.
fn reader_urls(server: &Server) -> [(&'static str, Url); 2] {
    [
        ("verify-full", server.reader()),
        (
            "disable",
            Url {
                sslmode: Some("disable".into()),
                sslrootcert: None,
                ..server.reader()
            },
        ),
    ]
}

fn options(max_batch_rows: usize) -> QueryOptions {
    QueryOptions::with_max_batch_rows(NonZeroUsize::new(max_batch_rows).unwrap())
}

/// A comment text no other query of any test run holds.
fn marker(name: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("noetaxis-cancel-{name}-{}-{nanos}", std::process::id())
}

fn int64s(batch: &RecordBatch, index: usize) -> Vec<i64> {
    let array = batch.column(index).as_any();
    array
        .downcast_ref::<Int64Array>()
        .unwrap()
        .values()
        .to_vec()
}

fn int32s(batch: &RecordBatch, index: usize) -> Vec<i32> {
    let array = batch.column(index).as_any();
    array
        .downcast_ref::<Int32Array>()
        .unwrap()
        .values()
        .to_vec()
}

/// How many backends other than the observer's run a query holding `marker`.
fn running(observer: &mut PostgresConnection, marker: &str) -> i64 {
    let sql = format!(
        "SELECT count(*) AS n FROM pg_stat_activity \
         WHERE state = 'active' AND pid <> pg_backend_pid() AND query LIKE '%{marker}%'"
    );
    let batches: Vec<RecordBatch> = observer
        .execute(&sql, &QueryOptions::default())
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(batches.len(), 1);
    int64s(&batches[0], 0)[0]
}

/// Polls until `expected` backends run the query holding `marker`.
fn wait_for_running(observer: &mut PostgresConnection, marker: &str, expected: i64) {
    let deadline = Instant::now() + SERVER_DEADLINE;
    loop {
        let count = running(observer, marker);
        if count == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{count} backends, not {expected}, still run the query marked {marker} after \
             {SERVER_DEADLINE:?}"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

/// Asserts that the connection runs a query and gets its exact result.
fn assert_usable(connection: &mut PostgresConnection) {
    let batches: Vec<RecordBatch> = connection
        .execute("SELECT 1 AS one", &QueryOptions::default())
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(batches.len(), 1);
    assert_eq!(int32s(&batches[0], 0), [1]);
}

#[test]
fn a_running_query_is_cancelled_on_the_server_and_the_connection_stays_usable() {
    let Some(server) = server() else { return };
    let mut observer = connect(&server.admin());

    for (mode, url) in reader_urls(server) {
        let mut connection = connect(&url);
        let cancel = connection.cancel_handle().unwrap();
        let marker = marker("sleep");
        // A comment at the end would not be sent: the client-side check drops
        // whatever follows the statement.
        let sql = format!("SELECT /* {marker} */ true AS slept FROM pg_sleep(60)");

        let (sender, receiver) = mpsc::channel();
        let query = thread::spawn(move || {
            let outcome = connection.execute(&sql, &QueryOptions::default()).map(drop);
            drop(sender.send((outcome, connection)));
        });
        wait_for_running(&mut observer, &marker, 1);

        let cancelled_at = Instant::now();
        cancel.cancel();
        let (outcome, mut connection) = receiver.recv_timeout(CANCEL_BOUND).unwrap_or_else(|_| {
            panic!("{mode}: the query still ran {CANCEL_BOUND:?} after cancel")
        });
        let elapsed = cancelled_at.elapsed();
        assert!(
            matches!(outcome, Err(Error::Cancelled)),
            "{mode}: {outcome:?}"
        );
        assert!(elapsed < CANCEL_BOUND, "{mode}: {elapsed:?}");
        query.join().unwrap();

        wait_for_running(&mut observer, &marker, 0);
        assert_usable(&mut connection);
    }
}

#[test]
fn a_cancel_while_the_stream_waits_for_rows_ends_the_stream_with_cancelled() {
    let Some(server) = server() else { return };
    let mut observer = connect(&server.admin());
    let mut connection = connect(&server.reader());
    let cancel = connection.cancel_handle().unwrap();
    let marker = marker("stream");
    // The first row comes at once; each later row sleeps 60 seconds first.
    let sql = format!(
        "SELECT /* {marker} */ g, \
         CASE WHEN g = 1 THEN 0 ELSE (SELECT g * 0 FROM pg_sleep(60)) END AS waited \
         FROM generate_series(1, 3) AS g"
    );

    let (first_sender, first) = mpsc::channel();
    let (sender, receiver) = mpsc::channel();
    let query = thread::spawn(move || {
        let mut stream = connection.execute(&sql, &options(1)).unwrap();
        drop(
            first_sender.send(
                stream
                    .next()
                    .map(|item| item.map(|batch| int32s(&batch, 0))),
            ),
        );
        let rest: Vec<Result<RecordBatch, Error>> = stream.collect();
        drop(sender.send((rest, connection)));
    });

    let first = first.recv_timeout(SERVER_DEADLINE).unwrap();
    assert!(
        matches!(first, Some(Ok(ref rows)) if rows == &[1]),
        "{first:?}"
    );
    wait_for_running(&mut observer, &marker, 1);

    let cancelled_at = Instant::now();
    cancel.cancel();
    let (rest, mut connection) = receiver
        .recv_timeout(CANCEL_BOUND)
        .unwrap_or_else(|_| panic!("the stream still waited {CANCEL_BOUND:?} after cancel"));
    assert!(cancelled_at.elapsed() < CANCEL_BOUND);
    assert!(
        matches!(rest.as_slice(), [Err(Error::Cancelled)]),
        "{rest:?}"
    );
    query.join().unwrap();

    wait_for_running(&mut observer, &marker, 0);
    assert_usable(&mut connection);
}

#[test]
fn idle_cancels_do_not_reach_the_next_query() {
    let Some(server) = server() else { return };
    for (mode, url) in reader_urls(server) {
        let mut connection = connect(&url);
        let cancel = connection.cancel_handle().unwrap();
        // Each request has reached the server's session when `cancel`
        // returns, so the query right after it runs undisturbed.
        for round in 0..IDLE_CANCELS {
            cancel.cancel();
            let outcome = connection
                .execute("SELECT 1 AS one", &QueryOptions::default())
                .map(|stream| stream.collect::<Vec<_>>());
            assert!(
                matches!(outcome, Ok(ref items) if matches!(items.as_slice(), [Ok(_)])),
                "{mode}, round {round}: {outcome:?}"
            );
        }

        // Several requests in a row, from a clone and from a handle taken
        // later, change nothing either.
        let clone = cancel.clone();
        let later = connection.cancel_handle().unwrap();
        for _ in 0..5 {
            cancel.cancel();
            clone.cancel();
            later.cancel();
        }
        assert_usable(&mut connection);
    }
}

#[test]
fn cancels_racing_short_queries_never_leave_the_session_unusable() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.reader());
    let cancel = connection.cancel_handle().unwrap();

    // Cancel requests land on the transaction's start, the statement, a later
    // fetch and the rollback; each query either completes or is cancelled, and
    // never fails because an earlier one left its transaction open.
    // The queries go on until one was cancelled, so the race is exercised.
    let (outcomes, sent) = while_cancelling(&cancel, || {
        let started = Instant::now();
        let mut outcomes = Vec::new();
        let mut any_cancelled = false;
        while outcomes.len() < RACING_QUERIES
            || (!any_cancelled && started.elapsed() < RACING_DEADLINE)
        {
            let items =
                match connection.execute("SELECT n FROM generate_series(1, 5) AS n", &options(2)) {
                    Ok(stream) => stream.collect::<Vec<_>>(),
                    Err(error) => vec![Err(error)],
                };
            any_cancelled |= matches!(items.last(), Some(Err(Error::Cancelled)));
            outcomes.push(items);
        }
        outcomes
    });
    let mut cancelled = 0;
    for (round, items) in outcomes.iter().enumerate() {
        match items.last() {
            Some(Err(Error::Cancelled)) => cancelled += 1,
            Some(Ok(_)) if items.iter().all(Result::is_ok) => {
                let values: Vec<i32> = items
                    .iter()
                    .flatten()
                    .flat_map(|batch| int32s(batch, 0))
                    .collect();
                assert_eq!(values, [1, 2, 3, 4, 5], "round {round}");
            }
            _ => panic!("round {round}: {items:?}"),
        }
    }
    assert!(
        cancelled > 0,
        "{sent} sent over {} queries, none cancelled a query",
        outcomes.len()
    );

    assert_usable(&mut connection);
}

#[test]
fn cancels_racing_discovery_never_leave_the_session_unusable() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.reader());
    let cancel = connection.cancel_handle().unwrap();
    let expected = connection.discover().unwrap();

    // A cancelled discovery fails with the server's `query_canceled`, also when
    // the request lands on the rollback of its transaction, and the next one
    // starts afresh rather than in the failed transaction (SQLSTATE 25P02).
    let (outcomes, sent) = while_cancelling(&cancel, || {
        (0..200).map(|_| connection.discover()).collect::<Vec<_>>()
    });
    let mut failed = 0;
    for (round, outcome) in outcomes.iter().enumerate() {
        match outcome {
            Ok(metadata) => assert_eq!(metadata, &expected, "round {round}"),
            Err(Error::Metadata { message, .. }) if message.contains("SQLSTATE 57014") => {
                failed += 1;
            }
            Err(other) => panic!("round {round}: {other:?}"),
        }
    }
    assert!(failed > 0, "{sent} sent, none cancelled a discovery");

    assert_eq!(connection.discover().unwrap(), expected);
    assert_usable(&mut connection);
}

/// Runs `work` while another thread sends cancel requests through `cancel` one
/// after another, and returns what it returned and how many requests were sent.
fn while_cancelling<T>(cancel: &CancelHandle, work: impl FnOnce() -> T) -> (T, usize) {
    /// Stops the sending thread when dropped, also when `work` panics, so the
    /// scope can end.
    struct Stop<'a>(&'a AtomicBool);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let stop = AtomicBool::new(false);
    thread::scope(|scope| {
        let sender = scope.spawn(|| {
            let mut sent = 0_usize;
            while !stop.load(Ordering::SeqCst) {
                cancel.cancel();
                sent += 1;
            }
            sent
        });
        let stopping = Stop(&stop);
        let result = work();
        drop(stopping);
        (result, sender.join().unwrap())
    })
}
