//! The execution host on SQLite and DuckDB, inside a multi-thread Tokio
//! runtime: running a query to completion, streaming it in several batches,
//! cancelling it, the per-daemon and per-source limits with their queued state,
//! the read-only refusal, routing errors and dropped executions, and the
//! executing mark: set for a statement handed to the engine, whether it then
//! completes, fails or is cancelled, and never for one refused before it runs
//! (a write, several statements, a source that does not open, a routing
//! error) or cancelled while it waits for a slot.
//!
//! Every test goes through `ExecutionHost` and the router, never a connector.
//! The core fixtures are opened read-only by path and compared before and
//! after; every path a test creates lives under `CARGO_TARGET_TMPDIR`.
//! Every wait that could hang is bounded by `DEADLINE`, and no test sleeps to
//! prove a state: states are read from the execution.

use std::fs;
use std::future::Future;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use noetaxis_core::arrow::array::{Array, Int64Array, RecordBatch};
use noetaxis_core::{Error, QueryOptions, Secret, SourceConfig, SourceKind, route};
use noetaxis_daemon::execution::{Execution, ExecutionHost, ExecutionState, Limits, QueryRequest};
use tokio::runtime::Handle;

/// How long any one wait may take before the test fails instead of hanging.
const DEADLINE: Duration = Duration::from_secs(60);

/// Counts from 1 to 50 million, one row each: far more rows than any test
/// reads, and finite, so a query that is not cancelled ends.
const COUNTING: &str = "WITH RECURSIVE n(x) AS \
     (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 50000000) SELECT x FROM n";

/// Counts the same rows inside SQLite, returning nothing until it is done:
/// several seconds of engine work, finite, so a missed cancel completes it.
const SQLITE_LONG: &str = "WITH RECURSIVE n(x) AS \
     (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 50000000) SELECT count(*) FROM n";

/// A cross join of 10^5 by 10^5 rows summed inside DuckDB: many seconds of
/// engine work, finite, so a missed cancel completes it.
const DUCKDB_LONG: &str =
    "SELECT sum(a.i * b.i) AS total FROM range(100000) a(i), range(100000) b(i)";

/// A fixture of the core crate, read in place and never written.
fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../noetaxis-core/tests/fixtures")
        .join(name)
}

/// A fresh path under the target tmp dir that does not exist.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("noetaxis-daemon-execution");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    if path.exists() {
        fs::remove_file(&path).unwrap();
    }
    path
}

fn source(name: &str, kind: SourceKind, path: &Path) -> SourceConfig {
    SourceConfig::new(name, kind, path.to_str().unwrap()).unwrap()
}

/// The SQLite fixture as a source named `name`, which is its slot key.
fn sample(name: &str) -> SourceConfig {
    source(name, SourceKind::Sqlite, &fixture("sample.db"))
}

/// The DuckDB database fixture as a source named `warehouse`.
fn warehouse() -> SourceConfig {
    source(
        "warehouse",
        SourceKind::DuckDb,
        &fixture("warehouse.duckdb"),
    )
}

/// The Parquet fixture as a file source, which DuckDB names `orders`.
fn orders_file() -> SourceConfig {
    source("orders", SourceKind::File, &fixture("orders.parquet"))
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

fn request(sources: Vec<SourceConfig>, sql: &str) -> QueryRequest {
    QueryRequest::new(sources, sql)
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

/// Submits a long streaming query on the SQLite fixture named `name` and
/// waits for its first batch, so it is provably running; it is never drained,
/// so it keeps its slots until it is cancelled or dropped.
async fn hold(host: &ExecutionHost, name: &str) -> Execution {
    let mut execution = host.submit(request(vec![sample(name)], COUNTING).with_options(rows(1)));
    let first = within("the first batch", execution.next_batch()).await;
    assert_eq!(first.unwrap().unwrap().num_rows(), 1);
    assert!(
        matches!(execution.state(), ExecutionState::Running),
        "{:?}",
        execution.state()
    );
    execution
}

/// Runs a short query on `host` and asserts it completes: the host still has
/// free slots.
async fn assert_host_runs(host: &ExecutionHost) {
    let outcome = run(
        host,
        request(vec![sample("shop")], "SELECT count(*) FROM Orders"),
    )
    .await;
    assert_completed(&outcome);
    assert_eq!(ints(&outcome.batches, 0), [4]);
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlite_runs_a_query_to_completion() {
    let before = fs::read(fixture("sample.db")).unwrap();
    let host = host(2, 2);

    let mut execution = host.submit(request(
        vec![sample("shop")],
        "SELECT id, order_number FROM Orders ORDER BY id",
    ));
    let schema = within("the schema", execution.schema()).await.unwrap();
    assert_eq!(schema.field(0).name(), "id");
    assert_eq!(schema.field(1).name(), "order_number");

    let outcome = drain(&mut execution).await;
    assert_completed(&outcome);
    assert_eq!(ints(&outcome.batches, 0), [1, 2, 3, 4]);
    assert_eq!(ints(&outcome.batches, 1), [1001, 1001, 1002, 1001]);
    assert!(matches!(execution.state(), ExecutionState::Completed));

    assert_eq!(fs::read(fixture("sample.db")).unwrap(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn duckdb_runs_a_query_to_completion() {
    let before = fs::read(fixture("warehouse.duckdb")).unwrap();
    let host = host(2, 2);

    let outcome = run(
        &host,
        request(
            vec![warehouse()],
            "SELECT order_id FROM orders WHERE shipped ORDER BY order_id",
        ),
    )
    .await;
    assert_completed(&outcome);
    assert_eq!(ints(&outcome.batches, 0), [1001, 1003, 1005, 1006]);

    assert_eq!(fs::read(fixture("warehouse.duckdb")).unwrap(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn duckdb_runs_a_query_over_several_files_to_completion() {
    let products = fixture("products.json");
    let before = [fixture("orders.parquet"), products.clone()].map(|path| fs::read(path).unwrap());
    let host = host(2, 2);

    let outcome = run(
        &host,
        request(
            vec![
                orders_file(),
                source("products", SourceKind::File, &products),
            ],
            "SELECT (SELECT count(*) FROM orders) AS orders, \
             (SELECT count(*) FROM products) AS products",
        ),
    )
    .await;
    assert_completed(&outcome);
    assert_eq!(ints(&outcome.batches, 0), [6]);
    assert_eq!(ints(&outcome.batches, 1), [6]);

    assert_eq!(
        [fixture("orders.parquet"), products].map(|path| fs::read(path).unwrap()),
        before
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlite_streams_a_result_in_several_batches() {
    let host = host(2, 2);

    let outcome = run(
        &host,
        request(
            vec![sample("shop")],
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 1000) \
             SELECT x FROM n",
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
async fn duckdb_streams_a_result_in_several_batches() {
    let host = host(2, 2);

    let outcome = run(
        &host,
        request(
            vec![orders_file()],
            "SELECT range AS n FROM range(5000) ORDER BY n",
        )
        .with_options(rows(777)),
    )
    .await;
    assert_completed(&outcome);
    assert!(
        outcome.batches.len() > 1,
        "{} batches",
        outcome.batches.len()
    );
    assert!(outcome.batches.iter().all(|batch| batch.num_rows() <= 777));
    assert_eq!(outcome.total_rows(), 5000);
    assert_eq!(ints(&outcome.batches, 0), (0..5000).collect::<Vec<_>>());
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlite_cancels_a_query_between_batches() {
    // One slot, so the query after the cancelled one shows the slot was freed.
    let host = host(1, 1);
    let mut execution = hold(&host, "shop").await;

    // The producer fills the hand-off and waits on it; cancelling wakes it
    // without anyone reading.
    execution.cancel_handle().cancel();
    let outcome = drain(&mut execution).await;
    assert_cancelled(&outcome);

    assert_host_runs(&host).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn duckdb_cancels_a_query_between_batches() {
    let host = host(1, 1);
    let mut execution = host.submit(
        request(
            vec![orders_file()],
            "SELECT range AS n FROM range(100000000)",
        )
        .with_options(rows(10)),
    );
    let first = within("the first batch", execution.next_batch()).await;
    assert_eq!(first.unwrap().unwrap().num_rows(), 10);

    let cancel = execution.cancel_handle();
    within(
        "cancelling from another task",
        tokio::spawn(async move { cancel.cancel() }),
    )
    .await
    .unwrap();
    let outcome = drain(&mut execution).await;
    assert_cancelled(&outcome);

    let outcome = run(
        &host,
        request(vec![orders_file()], "SELECT count(*) FROM orders"),
    )
    .await;
    assert_completed(&outcome);
    assert_eq!(ints(&outcome.batches, 0), [6]);
}

/// Submits `sql`, which runs long inside the engine before it returns any
/// row, checks it is running and does not end on its own for a moment, so the
/// statement is inside the engine, then cancels it and returns the outcome.
async fn cancel_in_the_engine(host: &ExecutionHost, source: SourceConfig, sql: &str) -> Outcome {
    let mut execution = host.submit(request(vec![source], sql));
    assert!(
        matches!(
            within("the start", execution.started()).await,
            ExecutionState::Running
        ),
        "{:?}",
        execution.state()
    );
    // The query must still be running after a moment: this only gives the
    // statement time to enter the engine, it proves no state.
    let early = tokio::time::timeout(Duration::from_millis(300), execution.finished()).await;
    assert!(early.is_err(), "the query ended on its own: {early:?}");
    assert!(matches!(execution.state(), ExecutionState::Running));

    execution.cancel();
    drain(&mut execution).await
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlite_cancels_a_query_running_in_the_engine() {
    let host = host(1, 1);

    let outcome = cancel_in_the_engine(&host, sample("shop"), SQLITE_LONG).await;
    assert_cancelled(&outcome);
    assert!(outcome.batches.is_empty());

    assert_host_runs(&host).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn duckdb_cancels_a_query_running_in_the_engine() {
    let host = host(1, 1);

    let outcome = cancel_in_the_engine(&host, warehouse(), DUCKDB_LONG).await;
    assert_cancelled(&outcome);
    assert!(outcome.batches.is_empty());

    let outcome = run(
        &host,
        request(vec![warehouse()], "SELECT count(*) FROM orders"),
    )
    .await;
    assert_completed(&outcome);
    assert_eq!(ints(&outcome.batches, 0), [6]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_daemon_limit_queues_an_execution_until_a_slot_frees() {
    let host = host(2, 8);
    let first = hold(&host, "a").await;
    let second = hold(&host, "b").await;

    // A third source has free slots, but the daemon has none.
    let mut third = host.submit(request(vec![sample("c")], "SELECT count(*) FROM Orders"));
    assert!(
        matches!(third.state(), ExecutionState::Queued),
        "{:?}",
        third.state()
    );
    // The two held executions run while the third stays queued.
    assert!(matches!(first.state(), ExecutionState::Running));
    assert!(matches!(second.state(), ExecutionState::Running));
    assert!(matches!(third.state(), ExecutionState::Queued));

    drop(first);
    assert!(
        matches!(
            within("the queued execution to start", third.started()).await,
            ExecutionState::Running | ExecutionState::Completed
        ),
        "{:?}",
        third.state()
    );
    let outcome = drain(&mut third).await;
    assert_completed(&outcome);
    assert_eq!(ints(&outcome.batches, 0), [4]);
    assert!(matches!(second.state(), ExecutionState::Running));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_source_limit_queues_only_executions_on_the_busy_source() {
    let host = host(4, 1);
    let busy = hold(&host, "shop").await;

    let mut queued = host.submit(request(vec![sample("shop")], "SELECT count(*) FROM Orders"));
    assert!(
        matches!(queued.state(), ExecutionState::Queued),
        "{:?}",
        queued.state()
    );

    // Another source starts at once, and runs to its end while the busy
    // source's second execution waits.
    let mut other = host.submit(request(
        vec![sample("other")],
        "SELECT count(*) FROM Orders",
    ));
    assert!(
        matches!(other.state(), ExecutionState::Running),
        "{:?}",
        other.state()
    );
    let outcome = drain(&mut other).await;
    assert_completed(&outcome);
    assert_eq!(ints(&outcome.batches, 0), [4]);
    assert!(matches!(queued.state(), ExecutionState::Queued));

    busy.cancel();
    assert!(
        matches!(
            within("the queued execution to start", queued.started()).await,
            ExecutionState::Running | ExecutionState::Completed
        ),
        "{:?}",
        queued.state()
    );
    let outcome = drain(&mut queued).await;
    assert_completed(&outcome);
    assert_eq!(ints(&outcome.batches, 0), [4]);
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_a_queued_execution_never_opens_its_source() {
    let host = host(1, 1);
    let held = hold(&host, "shop").await;

    // Opening this source would fail: it does not exist.
    let missing = scratch("missing.db");
    let mut queued = host.submit(request(
        vec![source("missing", SourceKind::Sqlite, &missing)],
        "SELECT 1",
    ));
    assert!(
        matches!(queued.state(), ExecutionState::Queued),
        "{:?}",
        queued.state()
    );

    queued.cancel();
    let outcome = drain(&mut queued).await;
    assert_cancelled(&outcome);
    assert!(outcome.batches.is_empty());
    assert!(!missing.exists());

    // The same request, once it runs, does open the source and fails.
    drop(held);
    let outcome = run(
        &host,
        request(
            vec![source("missing", SourceKind::Sqlite, &missing)],
            "SELECT 1",
        ),
    )
    .await;
    assert!(matches!(*failure(&outcome), Error::Connection { .. }));
    assert!(!missing.exists());

    assert_host_runs(&host).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlite_refuses_a_write_and_releases_its_slots() {
    let before = fs::read(fixture("sample.db")).unwrap();
    let host = host(1, 1);

    let outcome = run(&host, request(vec![sample("shop")], "DELETE FROM Orders")).await;
    assert!(matches!(*failure(&outcome), Error::ReadOnly { .. }));
    assert!(outcome.batches.is_empty());

    assert_host_runs(&host).await;
    assert_eq!(fs::read(fixture("sample.db")).unwrap(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn duckdb_refuses_a_write_and_releases_its_slots() {
    let before = fs::read(fixture("warehouse.duckdb")).unwrap();
    let host = host(1, 1);

    let outcome = run(
        &host,
        request(vec![warehouse()], "CREATE TABLE probe (a INTEGER)"),
    )
    .await;
    assert!(matches!(*failure(&outcome), Error::ReadOnly { .. }));

    let outcome = run(
        &host,
        request(vec![warehouse()], "SELECT count(*) FROM orders"),
    )
    .await;
    assert_completed(&outcome);
    assert_eq!(fs::read(fixture("warehouse.duckdb")).unwrap(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_routing_error_surfaces_unchanged() {
    let host = host(1, 1);
    let mixed = vec![sample("shop"), orders_file()];
    let expected = route(&mixed).unwrap_err().to_string();

    let outcome = run(&host, request(mixed, "SELECT 1")).await;
    let error = failure(&outcome);
    assert!(matches!(*error, Error::Routing { .. }), "{error:?}");
    assert_eq!(error.to_string(), expected);

    let outcome = run(&host, request(Vec::new(), "SELECT 1")).await;
    assert_eq!(
        failure(&outcome).to_string(),
        "cannot route the query: no source was given"
    );

    assert_host_runs(&host).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dropping_an_undrained_execution_frees_its_slot() {
    let host = host(1, 1);
    let held = hold(&host, "shop").await;
    let cancel = held.cancel_handle();
    drop(held);

    // The handle outlives the execution and cancelling again changes nothing.
    cancel.cancel();
    assert_host_runs(&host).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_default_limits_are_the_documented_ones() {
    let limits = Limits::default();
    assert_eq!(limits.per_daemon(), Limits::DEFAULT_PER_DAEMON);
    assert_eq!(limits.per_source(), Limits::DEFAULT_PER_SOURCE);
    assert_eq!(limits.per_daemon().get(), 8);
    assert_eq!(limits.per_source().get(), 4);
    assert_eq!(host(3, 2).limits(), Limits::new(limit(3), limit(2)));
    // A zero limit cannot be written: `Limits` only takes `NonZeroUsize`.
    assert!(NonZeroUsize::new(0).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_connection_never_shows_the_credential() {
    const PASSWORD: &str = "hunter2-s3cret";
    // Nothing listens on port 1, so connecting fails at once.
    let config = SourceConfig::new(
        "pg",
        SourceKind::Postgres,
        "postgres://reader@127.0.0.1:1/shop",
    )
    .unwrap()
    .with_credential(Secret::new(PASSWORD));
    let request = request(vec![config], "SELECT 1");
    assert!(!format!("{request:?}").contains(PASSWORD));

    let host = host(1, 1);
    let mut execution = host.submit(request);
    let outcome = drain(&mut execution).await;
    let error = failure(&outcome);
    assert!(matches!(*error, Error::Connection { .. }), "{error:?}");
    for text in [
        error.to_string(),
        format!("{error:?}"),
        format!("{:?}", outcome.state),
        format!("{execution:?}"),
    ] {
        assert!(!text.contains(PASSWORD), "{text}");
    }
}

/// Waits until `execution` is marked executing or ended, and answers the
/// state then and whether it executed.
async fn reach_executing(execution: &Execution) -> (ExecutionState, bool) {
    let state = within("executing or the end", execution.executing()).await;
    (state, execution.executed())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_statement_refused_before_it_runs_ends_without_executing() {
    let missing = scratch("never-opened.db");
    let host = host(2, 2);
    for (sources, sql) in [
        (vec![sample("shop")], "DELETE FROM Orders"),
        (vec![sample("shop")], "SELECT 1; SELECT 2"),
        (vec![warehouse()], "CREATE TABLE probe (a INTEGER)"),
        (vec![orders_file()], "SELECT 1; SELECT 2"),
    ] {
        let execution = host.submit(request(sources, sql));
        let (state, executed) = reach_executing(&execution).await;
        let ExecutionState::Failed(error) = &state else {
            panic!("{sql}: expected a failure, got {state:?}");
        };
        assert!(
            matches!(**error, Error::ReadOnly { .. }),
            "{sql}: {error:?}"
        );
        assert!(!executed, "{sql}");
    }

    // A source that does not open and a request no engine routes are
    // refused before anything executes too.
    let execution = host.submit(request(
        vec![source("missing", SourceKind::Sqlite, &missing)],
        "SELECT 1",
    ));
    let (state, executed) = reach_executing(&execution).await;
    assert!(
        matches!(&state, ExecutionState::Failed(error) if matches!(**error, Error::Connection { .. })),
        "{state:?}"
    );
    assert!(!executed);
    let execution = host.submit(request(vec![sample("shop"), orders_file()], "SELECT 1"));
    let (state, executed) = reach_executing(&execution).await;
    assert!(
        matches!(&state, ExecutionState::Failed(error) if matches!(**error, Error::Routing { .. })),
        "{state:?}"
    );
    assert!(!executed);

    assert_host_runs(&host).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_statement_that_fails_or_is_cancelled_while_it_runs_was_executing() {
    let host = host(2, 2);

    // A long statement is marked executing while it still runs, and stays
    // marked once it is cancelled.
    let mut execution = host.submit(request(vec![sample("shop")], SQLITE_LONG));
    let (state, executed) = reach_executing(&execution).await;
    assert!(matches!(state, ExecutionState::Running), "{state:?}");
    assert!(executed);
    execution.cancel();
    assert_cancelled(&drain(&mut execution).await);
    assert!(execution.executed());

    // A row limit and a statement timeout fail the statement once it runs.
    let counting =
        request(vec![sample("shop")], COUNTING).with_options(rows(10).max_rows(limit(3)));
    let mut execution = host.submit(counting);
    let outcome = drain(&mut execution).await;
    assert!(matches!(*failure(&outcome), Error::RowLimit { .. }));
    assert!(execution.executed());
    let timed = request(vec![sample("shop")], SQLITE_LONG)
        .with_options(QueryOptions::default().statement_timeout(Duration::from_millis(100)));
    let mut execution = host.submit(timed);
    let outcome = drain(&mut execution).await;
    assert!(matches!(*failure(&outcome), Error::Timeout { .. }));
    assert!(execution.executed());

    // A read that completes was executing too, on both engines.
    for (source, sql) in [
        (sample("shop"), "SELECT count(*) FROM Orders"),
        (warehouse(), "SELECT count(*) FROM orders"),
    ] {
        let mut execution = host.submit(request(vec![source], sql));
        let (state, executed) = reach_executing(&execution).await;
        assert!(
            matches!(state, ExecutionState::Running | ExecutionState::Completed),
            "{sql}: {state:?}"
        );
        assert!(executed, "{sql}");
        assert_completed(&drain(&mut execution).await);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_queued_execution_cancelled_before_it_starts_never_executes() {
    let host = host(1, 1);
    let held = hold(&host, "shop").await;
    assert!(held.executed());

    let queued = host.submit(request(vec![sample("shop")], "SELECT 1"));
    assert!(matches!(queued.state(), ExecutionState::Queued));
    assert!(!queued.executed());
    queued.cancel();
    let (state, executed) = reach_executing(&queued).await;
    assert!(matches!(state, ExecutionState::Cancelled), "{state:?}");
    assert!(!executed);

    drop(held);
    assert_host_runs(&host).await;
}
