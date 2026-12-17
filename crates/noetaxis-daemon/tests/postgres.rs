//! The execution host on PostgreSQL, against the fixture server, inside a
//! multi-thread Tokio runtime: running a query to completion, streaming it in
//! several batches, cancelling it, and failing without showing the password.
//!
//! `postgres_support` describes the server and when these tests skip or fail.
//! Every test goes through `ExecutionHost` and the router, never a connector:
//! a request carries a `SourceConfig` whose location holds no password and
//! whose credential is a redacted `Secret`, as the daemon receives it.
//! Every wait that could hang is bounded by `DEADLINE`, and no test sleeps to
//! prove a state: states are read from the execution.

#[path = "../../noetaxis-core/tests/postgres_support/mod.rs"]
mod postgres_support;

use std::future::Future;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::{Duration, Instant};

use noetaxis_core::arrow::array::{Array, Int64Array, RecordBatch, StringArray};
use noetaxis_core::postgres::PostgresConnector;
use noetaxis_core::{Error, QueryOptions, SourceConfig};
use noetaxis_daemon::execution::{Execution, ExecutionHost, ExecutionState, Limits, QueryRequest};
use tokio::runtime::Handle;

use postgres_support::{Server, Url, server};

/// How long any one wait may take before the test fails instead of hanging.
const DEADLINE: Duration = Duration::from_secs(60);

/// How soon after the cancel a cancelled query must have ended, far below the
/// time it would otherwise run.
const CANCEL_BOUND: Duration = Duration::from_secs(10);

/// Sleeps in the server for longer than `DEADLINE`, returning nothing until it
/// is done, so only a cancel ends it in time.
const SLEEPING: &str = "SELECT CAST(pg_sleep(120) AS text) AS slept";

/// Counts from 1 to 100 million, one row each, handed over as the server
/// produces them: far more rows than any test reads.
const COUNTING: &str = "SELECT generate_series(1::bigint, 100000000) AS n";

/// The fixture server, or `None` when the tests skip.
///
/// [`server`] loads the fixture on a runtime of its own, which must not start
/// on a worker thread of the test's runtime, so it runs on a plain thread,
/// itself waited for on a blocking thread.
/// A panic there, such as the one under CI without the URL, fails the test
/// with the same message.
async fn fixture() -> Option<&'static Server> {
    let resolved = tokio::task::spawn_blocking(|| std::thread::spawn(server).join())
        .await
        .unwrap();
    resolved.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// The source `name` that `url` describes, as the daemon receives it: the
/// location without the password, which is the redacted credential.
fn source(name: &str, url: &Url) -> SourceConfig {
    PostgresConnector::from_url(name, &url.build())
        .unwrap()
        .config()
        .clone()
}

fn limit(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).unwrap()
}

/// A host on the test's runtime with the given limits.
fn host(per_daemon: usize, per_source: usize) -> ExecutionHost {
    ExecutionHost::new(
        Limits::new(limit(per_daemon), limit(per_source)),
        Handle::current(),
    )
}

fn rows(max_batch_rows: usize) -> QueryOptions {
    QueryOptions::with_max_batch_rows(limit(max_batch_rows))
}

fn request(source: SourceConfig, sql: &str) -> QueryRequest {
    QueryRequest::new(vec![source], sql)
}

/// Awaits `future`, failing the test with `what` if it takes longer than
/// `DEADLINE`.
async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    match tokio::time::timeout(DEADLINE, future).await {
        Ok(output) => output,
        Err(_) => panic!("{what} did not happen within {DEADLINE:?}"),
    }
}

/// Everything an execution handed over, the error its stream ended with and
/// its terminal state.
struct Outcome {
    batches: Vec<RecordBatch>,
    error: Option<Arc<Error>>,
    state: ExecutionState,
}

impl Outcome {
    fn total_rows(&self) -> usize {
        self.batches.iter().map(RecordBatch::num_rows).sum()
    }
}

/// Reads `execution` to its end.
async fn drain(execution: &mut Execution) -> Outcome {
    let mut batches = Vec::new();
    let error = within("draining the execution", async {
        loop {
            match execution.next_batch().await {
                Some(Ok(batch)) => batches.push(batch),
                Some(Err(error)) => return Some(error),
                None => return None,
            }
        }
    })
    .await;
    assert!(
        execution.next_batch().await.is_none(),
        "an ended stream stays ended"
    );
    let state = within("the terminal state", execution.finished()).await;
    Outcome {
        batches,
        error,
        state,
    }
}

/// Runs `request` on `host` to its end.
async fn run(host: &ExecutionHost, request: QueryRequest) -> Outcome {
    drain(&mut host.submit(request)).await
}

/// The values of the BIGINT column `column` across `batches`.
fn ints(batches: &[RecordBatch], column: usize) -> Vec<i64> {
    batches
        .iter()
        .flat_map(|batch| {
            let values = batch
                .column(column)
                .as_any()
                .downcast_ref::<Int64Array>()
                .unwrap();
            (0..values.len())
                .map(|row| values.value(row))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The values of the text column `column` across `batches`.
fn texts(batches: &[RecordBatch], column: usize) -> Vec<String> {
    batches
        .iter()
        .flat_map(|batch| {
            let values = batch
                .column(column)
                .as_any()
                .downcast_ref::<StringArray>()
                .unwrap();
            (0..values.len())
                .map(|row| values.value(row).to_string())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Asserts that `outcome` completed with no error.
fn assert_completed(outcome: &Outcome) {
    assert!(
        matches!(outcome.state, ExecutionState::Completed),
        "{:?}",
        outcome.state
    );
    assert!(outcome.error.is_none(), "{:?}", outcome.error);
}

/// Asserts that `outcome` was cancelled and its stream ended with
/// `Error::Cancelled`.
fn assert_cancelled(outcome: &Outcome) {
    assert!(
        matches!(outcome.state, ExecutionState::Cancelled),
        "{:?}",
        outcome.state
    );
    assert!(
        matches!(outcome.error.as_deref(), Some(Error::Cancelled)),
        "{:?}",
        outcome.error
    );
}

/// The error `outcome` failed with, failing the test if it did not fail.
fn failure(outcome: &Outcome) -> Arc<Error> {
    let ExecutionState::Failed(error) = &outcome.state else {
        panic!("expected a failure, got {:?}", outcome.state);
    };
    let streamed = outcome
        .error
        .as_ref()
        .expect("the stream ends with the error");
    assert!(
        Arc::ptr_eq(error, streamed),
        "the state and the stream carry the same error"
    );
    Arc::clone(error)
}

/// Runs a short query on `host` as the reader and asserts it completes: the
/// host and the server still serve queries.
async fn assert_host_runs(host: &ExecutionHost, server: &Server) {
    let outcome = run(
        host,
        request(
            source("shop", &server.reader()),
            "SELECT count(*) AS n FROM shop.orders",
        ),
    )
    .await;
    assert_completed(&outcome);
    assert_eq!(ints(&outcome.batches, 0), [4]);
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_runs_a_query_to_completion() {
    let Some(server) = fixture().await else {
        return;
    };
    let host = host(2, 2);

    let mut execution = host.submit(request(
        source("shop", &server.reader()),
        "SELECT id, status FROM shop.orders ORDER BY id",
    ));
    let schema = within("the schema", execution.schema()).await.unwrap();
    assert_eq!(schema.field(0).name(), "id");
    assert_eq!(schema.field(1).name(), "status");

    let outcome = drain(&mut execution).await;
    assert_completed(&outcome);
    assert_eq!(ints(&outcome.batches, 0), [1001, 1002, 1003, 1004]);
    assert_eq!(
        texts(&outcome.batches, 1),
        ["shipped", "pending", "shipped", "cancelled"]
    );
    assert!(matches!(execution.state(), ExecutionState::Completed));
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_streams_a_result_in_several_batches() {
    let Some(server) = fixture().await else {
        return;
    };
    let host = host(2, 2);

    let outcome = run(
        &host,
        request(
            source("shop", &server.reader()),
            "SELECT generate_series(1::bigint, 1000) AS n",
        )
        .with_options(rows(64)),
    )
    .await;
    assert_completed(&outcome);
    assert!(
        outcome.batches.len() > 1,
        "{} batches",
        outcome.batches.len()
    );
    assert!(outcome.batches.iter().all(|batch| batch.num_rows() <= 64));
    assert_eq!(outcome.total_rows(), 1000);
    assert_eq!(ints(&outcome.batches, 0), (1..=1000).collect::<Vec<_>>());
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_cancels_a_running_query() {
    let Some(server) = fixture().await else {
        return;
    };
    // One slot, so the query after the cancelled one shows the slot was freed.
    let host = host(1, 1);

    let mut execution = host.submit(request(source("shop", &server.reader()), SLEEPING));
    assert!(
        matches!(
            within("the start", execution.started()).await,
            ExecutionState::Running
        ),
        "{:?}",
        execution.state()
    );
    // The query must still be running after a moment: this only gives the
    // statement time to reach the server, it proves no state.
    let early = tokio::time::timeout(Duration::from_millis(300), execution.finished()).await;
    assert!(early.is_err(), "the query ended on its own: {early:?}");
    assert!(matches!(execution.state(), ExecutionState::Running));

    let cancelled = Instant::now();
    execution.cancel();
    let outcome = drain(&mut execution).await;
    assert_cancelled(&outcome);
    assert!(outcome.batches.is_empty());
    assert!(
        cancelled.elapsed() < CANCEL_BOUND,
        "the cancelled query ended after {:?}",
        cancelled.elapsed()
    );

    assert_host_runs(&host, server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_cancels_a_query_between_batches() {
    let Some(server) = fixture().await else {
        return;
    };
    let host = host(1, 1);

    let mut execution =
        host.submit(request(source("shop", &server.reader()), COUNTING).with_options(rows(10)));
    let first = within("the first batch", execution.next_batch()).await;
    assert_eq!(
        ints(&[first.unwrap().unwrap()], 0),
        (1..=10).collect::<Vec<_>>()
    );
    assert!(matches!(execution.state(), ExecutionState::Running));

    let cancel = execution.cancel_handle();
    let cancelled = Instant::now();
    within(
        "cancelling from another task",
        tokio::spawn(async move { cancel.cancel() }),
    )
    .await
    .unwrap();
    let outcome = drain(&mut execution).await;
    assert_cancelled(&outcome);
    assert!(
        cancelled.elapsed() < CANCEL_BOUND,
        "the cancelled query ended after {:?}",
        cancelled.elapsed()
    );

    assert_host_runs(&host, server).await;
}

/// Percent-encodes everything but unreserved characters, as a URL holds a
/// password.
fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_failed_executions_never_show_the_password() {
    let Some(server) = fixture().await else {
        return;
    };
    let host = host(2, 2);
    let wrong_password = "wrong@noetaxis/pw:7% nope";
    let cases = [
        (
            "the superuser on a missing database",
            Url {
                dbname: "noetaxis_no_such_database".into(),
                ..server.admin()
            },
        ),
        (
            "the reader on a missing database",
            Url {
                dbname: "noetaxis_no_such_database".into(),
                ..server.reader()
            },
        ),
        (
            "the reader with a wrong password",
            Url {
                password: Some(wrong_password.into()),
                ..server.reader()
            },
        ),
    ];

    for (case, url) in cases {
        let password = url.password.clone().unwrap();
        let leaks = [password.clone(), encode(&password)];
        let request = request(source("shop", &url), "SELECT 1");
        let requested = format!("{request:?}");

        let mut execution = host.submit(request);
        let outcome = drain(&mut execution).await;
        let error = failure(&outcome);
        assert!(
            matches!(*error, Error::Connection { .. }),
            "{case}: {error:?}"
        );
        for text in [
            requested,
            error.to_string(),
            format!("{error:?}"),
            format!("{:?}", outcome.state),
            format!("{:?}", execution.state()),
            format!("{execution:?}"),
        ] {
            for leak in &leaks {
                assert!(!text.contains(leak.as_str()), "{case}: {text}");
            }
        }
    }

    assert_host_runs(&host, server).await;
}
