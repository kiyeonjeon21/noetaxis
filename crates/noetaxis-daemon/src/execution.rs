//! Execution of routed read-only queries for async callers.
//!
//! An [`ExecutionHost`] runs a [`QueryRequest`] on the engine that
//! [`noetaxis_core::route()`] picks for its sources, with the synchronous core
//! connectors, and hands the result to async callers as an [`Execution`].
//!
//! # Threads
//!
//! Every connector call of an execution, routing, building the connector,
//! `connect`, `cancel_handle`, `check_statement`, `execute` and reading the
//! batches, runs inside one
//! [`tokio::task::spawn_blocking`] closure, so it never blocks an async worker
//! thread and never starts a runtime inside one.
//! The connection and its stream stay on that thread from open to close: a
//! stream borrows its connection and need not be `Send`.
//! The connector's [`CancelHandle`] may block too (PostgreSQL sends a cancel
//! request over the network), so it is also called on a blocking thread.
//!
//! # Limits and the queued state
//!
//! [`Limits`] bounds how many executions run at once on the whole host and on
//! each source, keyed by [`SourceConfig::name`].
//! An execution takes one permit of each of its sources, in sorted name order,
//! then one permit of the host, so an execution waiting on a busy source does
//! not hold a host slot, and two executions never wait on each other's
//! permits.
//! [`ExecutionHost::submit`] takes every permit that is free at once, so the
//! execution it returns is [`ExecutionState::Running`] when nothing limits it
//! and [`ExecutionState::Queued`] only when it waits on a limit; an async
//! admission task then takes the rest, in the order executions start waiting
//! on each semaphore.
//! The permits are released when the blocking closure ends, on every path,
//! before the execution reaches its terminal state.
//!
//! # Executing
//!
//! [`ExecutionState::Running`] means the execution holds its slots, not that
//! its statement runs: the blocking closure first routes the request, opens
//! the source and asks the connector to check the statement
//! ([`Connection::check_statement`]), which refuses a write or several
//! statements before anything runs.
//! Only once the check accepted it, and the execution was not cancelled
//! meanwhile, does the execution mark itself executing and hand the statement
//! to the connector's `execute`.
//! [`Execution::executing`] waits for that mark or for a terminal state, and
//! [`Execution::executed`] tells which one came, so a caller can tell a
//! query refused before its statement reached the engine (by routing, by a
//! source that does not open, or by the connector's check) from one that
//! failed or was cancelled while it executed.
//! The mark is sticky: an execution that executed stays marked after it
//! ended.
//!
//! # Hand-off
//!
//! Batches reach the caller through a bounded channel of
//! [`HANDOFF_BATCHES`] batches: once it is full, the producer waits until the
//! caller reads one, so a caller that reads slowly holds back the engine
//! instead of growing memory.
//! The schema is published before the first batch.
//!
//! # Cancellation
//!
//! [`ExecutionCancel::cancel`], and dropping the [`Execution`], set a sticky
//! flag and close the hand-off:
//!
//! - a queued execution ends [`ExecutionState::Cancelled`] without ever opening
//!   a source;
//! - a running execution cancelled before its statement was handed to the
//!   engine, while the source opens or the connector checks the statement,
//!   ends [`ExecutionState::Cancelled`] without being marked executing and
//!   without calling `execute`;
//! - a producer waiting on a full hand-off is woken and stops, without the
//!   caller reading;
//! - a statement running in the engine is interrupted with the connector's
//!   [`CancelHandle`], called again every [`CANCEL_INTERVAL`] until the
//!   execution ends, because an interrupt that arrives while no statement runs
//!   is lost on SQLite.
//!
//! A cancelled execution ends [`ExecutionState::Cancelled`], and its batch
//! stream ends with [`Error::Cancelled`].
//! Only the engine's own cancellation becomes that outcome: a statement that
//! fails for another reason, such as [`Error::Timeout`], [`Error::RowLimit`] or
//! [`Error::ReadOnly`], ends [`ExecutionState::Failed`] with that error even if
//! it was cancelled meanwhile.
//!
//! # Errors
//!
//! Routing, opening and query errors pass through unchanged as
//! [`noetaxis_core::Error`], shared behind an [`Arc`] by the state and the
//! batch stream.
//! A PostgreSQL source opens with the password of its configuration or none:
//! the daemon's own `PGPASSWORD` is never read.
//! The core never formats a credential into an error, and this module adds
//! none: a connector that panics ends [`ExecutionState::Failed`] with a fixed
//! message that does not include the panic payload.

use std::collections::HashMap;
use std::future::{pending, poll_fn};
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use noetaxis_core::duckdb::DuckDbConnector;
use noetaxis_core::postgres::PostgresConnector;
use noetaxis_core::sqlite::SqliteConnector;
use noetaxis_core::{
    CancelHandle, Connection, Connector, Engine, Error, QueryOptions, RecordBatch, Result,
    SchemaRef, SourceConfig, route,
};
use tokio::runtime::Handle;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};

/// How many batches the hand-off between the engine and the caller holds.
///
/// Two let the engine produce the next batch while the caller reads one; the
/// memory an execution holds is bounded by this many times
/// [`QueryOptions::max_batch_rows`] rows.
pub const HANDOFF_BATCHES: usize = 2;

/// How long a cancelled execution waits before it calls the connector's
/// [`CancelHandle`] again.
pub const CANCEL_INTERVAL: Duration = Duration::from_millis(10);

/// How many executions may run at once.
///
/// Both limits are [`NonZeroUsize`], so a limit of zero, which would queue every
/// execution forever, cannot be written:
///
/// ```compile_fail
/// use noetaxis_daemon::execution::Limits;
///
/// let limits = Limits::new(0, 1);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    per_daemon: NonZeroUsize,
    per_source: NonZeroUsize,
}

impl Limits {
    /// The default limit on the whole daemon: 8 executions.
    ///
    /// Each running execution holds one blocking thread and one engine
    /// connection, and DuckDB runs a query on several threads, so 8 keeps the
    /// machine responsive while far below Tokio's blocking pool of 512 threads.
    pub const DEFAULT_PER_DAEMON: NonZeroUsize = non_zero(8);

    /// The default limit on each source: 4 executions, so one busy source never
    /// takes every slot of the daemon.
    pub const DEFAULT_PER_SOURCE: NonZeroUsize = non_zero(4);

    /// Limits of `per_daemon` executions on the whole host and `per_source`
    /// executions on each source.
    ///
    /// A per-source limit above the per-daemon limit is allowed and never
    /// reached.
    pub const fn new(per_daemon: NonZeroUsize, per_source: NonZeroUsize) -> Self {
        Self {
            per_daemon,
            per_source,
        }
    }

    /// How many executions may run at once on the whole host.
    pub const fn per_daemon(&self) -> NonZeroUsize {
        self.per_daemon
    }

    /// How many executions may run at once on one source.
    pub const fn per_source(&self) -> NonZeroUsize {
        self.per_source
    }
}

impl Default for Limits {
    /// [`Limits::DEFAULT_PER_DAEMON`] and [`Limits::DEFAULT_PER_SOURCE`].
    fn default() -> Self {
        Self::new(Self::DEFAULT_PER_DAEMON, Self::DEFAULT_PER_SOURCE)
    }
}

/// `value` as a [`NonZeroUsize`], for the constants above.
const fn non_zero(value: usize) -> NonZeroUsize {
    match NonZeroUsize::new(value) {
        Some(value) => value,
        None => NonZeroUsize::MIN,
    }
}

/// A query to run: its sources, its SQL and its limits.
///
/// A PostgreSQL source is a [`SourceConfig`] whose location holds no password
/// and whose credential is a [`Secret`](noetaxis_core::Secret), which the
/// `Debug` output redacts.
#[derive(Debug, Clone)]
pub struct QueryRequest {
    /// The sources the query reads, routed with [`noetaxis_core::route()`].
    pub sources: Vec<SourceConfig>,
    /// The SQL to run.
    pub sql: String,
    /// The batch size, row limit and statement timeout of the query.
    pub options: QueryOptions,
}

impl QueryRequest {
    /// A request to run `sql` on `sources` with the default [`QueryOptions`].
    pub fn new(sources: Vec<SourceConfig>, sql: impl Into<String>) -> Self {
        Self {
            sources,
            sql: sql.into(),
            options: QueryOptions::default(),
        }
    }

    /// This request with `options`.
    #[must_use]
    pub fn with_options(mut self, options: QueryOptions) -> Self {
        self.options = options;
        self
    }
}

/// Where an execution is.
///
/// It moves from [`Queued`](Self::Queued) to [`Running`](Self::Running) to one
/// terminal state, and stays there.
#[derive(Debug, Clone)]
pub enum ExecutionState {
    /// Waiting for a slot of the host or of one of its sources; nothing is
    /// opened yet.
    Queued,
    /// Holding its slots: opening the source, running the statement or handing
    /// over batches.
    Running,
    /// Every batch was handed over.
    Completed,
    /// Routing, opening or the query failed with this error.
    Failed(Arc<Error>),
    /// Cancelled before it ended; its stream ends with [`Error::Cancelled`].
    Cancelled,
}

impl ExecutionState {
    /// Whether this is a state an execution never leaves.
    pub fn is_terminal(&self) -> bool {
        match self {
            Self::Queued | Self::Running => false,
            Self::Completed | Self::Failed(_) | Self::Cancelled => true,
        }
    }

    /// The error this state ends with: the failure, or [`Error::Cancelled`].
    pub fn error(&self) -> Option<Arc<Error>> {
        match self {
            Self::Failed(error) => Some(Arc::clone(error)),
            Self::Cancelled => Some(Arc::new(Error::Cancelled)),
            Self::Queued | Self::Running | Self::Completed => None,
        }
    }
}

/// Runs queries for async callers within [`Limits`].
///
/// Cloning the host shares its limits: clones count against the same slots.
#[derive(Debug, Clone)]
pub struct ExecutionHost {
    host: Arc<Host>,
}

impl ExecutionHost {
    /// A host that runs at most `limits` executions at once, on the Tokio
    /// runtime of `runtime`.
    ///
    /// The runtime runs the admission of queued executions and owns the
    /// blocking threads every connector call runs on.
    pub fn new(limits: Limits, runtime: Handle) -> Self {
        Self {
            host: Arc::new(Host {
                limits,
                runtime,
                daemon: Arc::new(semaphore(limits.per_daemon)),
                sources: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// The limits of this host.
    pub fn limits(&self) -> Limits {
        self.host.limits
    }

    /// Starts running `request` and returns at once.
    ///
    /// The execution is [`ExecutionState::Running`] when a slot of the host
    /// and of each of its sources was free, and [`ExecutionState::Queued`]
    /// otherwise.
    /// Errors, such as a request no engine can run, end the execution
    /// [`ExecutionState::Failed`].
    pub fn submit(&self, request: QueryRequest) -> Execution {
        let names = source_names(&request.sources);
        let mut admission = self.host.admission(&names);
        let state = if admission.try_admit() {
            ExecutionState::Running
        } else {
            ExecutionState::Queued
        };
        let (progress, watcher) = watch::channel(Progress {
            state,
            executing: false,
            schema: None,
        });
        let (batches, handoff) = mpsc::channel(HANDOFF_BATCHES);
        let shared = Arc::new(Shared {
            progress,
            cancel: watch::Sender::new(false),
            handoff: Mutex::new(handoff),
            interrupt: Mutex::new(None),
        });
        let work = Work {
            host: Arc::clone(&self.host),
            names,
            admission,
            request,
            batches,
        };
        self.host
            .runtime
            .spawn(supervise(Settle(Arc::clone(&shared)), work));
        Execution {
            shared,
            progress: watcher,
            ended: false,
        }
    }
}

/// A running or finished query, its state and its batches.
///
/// Dropping it cancels the query, as [`ExecutionCancel::cancel`] does.
#[derive(Debug)]
pub struct Execution {
    shared: Arc<Shared>,
    progress: watch::Receiver<Progress>,
    /// Whether [`next_batch`](Self::next_batch) returned the end.
    ended: bool,
}

impl Execution {
    /// The current state.
    pub fn state(&self) -> ExecutionState {
        self.progress.borrow().state.clone()
    }

    /// Waits until the execution left [`ExecutionState::Queued`] and returns
    /// its state then.
    pub async fn started(&self) -> ExecutionState {
        self.wait(|state| !matches!(state, ExecutionState::Queued))
            .await
    }

    /// Waits until the execution was marked executing, its statement handed
    /// to the engine, or reached a terminal state without that, and returns
    /// its state then; see "Executing" in the module documentation.
    ///
    /// [`executed`](Self::executed) tells, once this returned, which of the
    /// two came: the state alone cannot, as an execution that executed can
    /// have ended by then.
    pub async fn executing(&self) -> ExecutionState {
        let mut progress = self.progress.clone();
        let state = progress
            .wait_for(|progress| progress.executing || progress.state.is_terminal())
            .await
            .map(|progress| progress.state.clone());
        // The sender lives as long as this execution, so the wait only ends
        // with the state it waited for.
        state.unwrap_or_else(|_| progress.borrow().state.clone())
    }

    /// Whether the statement was handed to the engine: the source opened, the
    /// connector's check accepted the statement and `execute` was called.
    ///
    /// It stays true once it is, also after the execution ended.
    pub fn executed(&self) -> bool {
        self.progress.borrow().executing
    }

    /// Waits until the execution reached a terminal state and returns it.
    pub async fn finished(&self) -> ExecutionState {
        self.wait(ExecutionState::is_terminal).await
    }

    /// Waits until the result schema is known, or the execution ended without
    /// one and returns its error.
    pub async fn schema(&self) -> Result<SchemaRef, Arc<Error>> {
        let mut progress = self.progress.clone();
        let reached = progress
            .wait_for(|progress| progress.schema.is_some() || progress.state.is_terminal())
            .await
            .map(|progress| progress.clone());
        let progress = reached.unwrap_or_else(|_| progress.borrow().clone());
        match (progress.schema, progress.state.error()) {
            (Some(schema), _) => Ok(schema),
            (None, Some(error)) => Err(error),
            (None, None) => Err(Arc::new(Error::Query {
                message: "the query ended without a result schema".into(),
                source: None,
            })),
        }
    }

    /// The next batch, the error the execution ended with, or `None` once the
    /// result is complete.
    ///
    /// After an error, it returns `None`.
    pub async fn next_batch(&mut self) -> Option<Result<RecordBatch, Arc<Error>>> {
        if self.ended {
            return None;
        }
        let shared = &self.shared;
        if let Some(batch) = poll_fn(|cx| lock(&shared.handoff).poll_recv(cx)).await {
            return Some(Ok(batch));
        }
        self.ended = true;
        self.finished().await.error().map(Err)
    }

    /// A handle that cancels this execution from anywhere.
    pub fn cancel_handle(&self) -> ExecutionCancel {
        ExecutionCancel {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Cancels this execution; see [`ExecutionCancel::cancel`].
    pub fn cancel(&self) {
        self.shared.cancel();
    }

    /// Waits until `reached` holds for the state and returns the state.
    async fn wait(&self, reached: impl Fn(&ExecutionState) -> bool) -> ExecutionState {
        let mut progress = self.progress.clone();
        let state = progress
            .wait_for(|progress| reached(&progress.state))
            .await
            .map(|progress| progress.state.clone());
        // The sender lives as long as this execution, so the wait only ends
        // with the state it waited for.
        state.unwrap_or_else(|_| progress.borrow().state.clone())
    }
}

impl Drop for Execution {
    fn drop(&mut self) {
        self.shared.cancel();
    }
}

/// A cloneable handle that cancels one [`Execution`] from any thread or task.
#[derive(Debug, Clone)]
pub struct ExecutionCancel {
    shared: Arc<Shared>,
}

impl ExecutionCancel {
    /// Cancels the execution, and returns without waiting for it to end.
    ///
    /// A queued execution ends without opening a source; a running one stops
    /// handing over batches and its statement is interrupted.
    /// Cancelling an execution that already ended changes nothing.
    pub fn cancel(&self) {
        self.shared.cancel();
    }
}

/// The state of an execution, whether it was marked executing, and its
/// result schema, once known.
#[derive(Debug, Clone)]
struct Progress {
    state: ExecutionState,
    /// Set once, right before the statement is handed to `execute`.
    executing: bool,
    schema: Option<SchemaRef>,
}

/// What an execution shares between its caller, its supervisor task and its
/// blocking closure.
#[derive(Debug)]
struct Shared {
    progress: watch::Sender<Progress>,
    /// The sticky cancellation flag.
    cancel: watch::Sender<bool>,
    /// The receiving end of the hand-off, here so cancelling can close it.
    handoff: Mutex<mpsc::Receiver<RecordBatch>>,
    /// The connector's cancel handle, once the source is open.
    interrupt: Mutex<Option<CancelHandle>>,
}

impl Shared {
    /// Sets the cancellation flag and closes the hand-off, which wakes a
    /// producer waiting on it.
    ///
    /// It makes no connector call: the supervisor interrupts the statement on
    /// a blocking thread.
    fn cancel(&self) {
        self.cancel.send_if_modified(|cancelled| {
            let changed = !*cancelled;
            *cancelled = true;
            changed
        });
        lock(&self.handoff).close();
    }

    fn is_cancelled(&self) -> bool {
        *self.cancel.borrow()
    }

    /// Returns once the execution is cancelled.
    async fn cancelled(&self) {
        let mut cancel = self.cancel.subscribe();
        let closed = cancel.wait_for(|cancelled| *cancelled).await.is_err();
        if closed {
            // The flag can no longer be set.
            pending::<()>().await;
        }
    }

    fn set_state(&self, state: ExecutionState) {
        self.progress.send_modify(|progress| progress.state = state);
    }

    /// Moves to the terminal `state`, unless the execution already ended.
    fn settle(&self, state: ExecutionState) {
        self.progress.send_if_modified(|progress| {
            if progress.state.is_terminal() {
                return false;
            }
            progress.state = state;
            true
        });
    }

    fn interrupt_handle(&self) -> Option<CancelHandle> {
        lock(&self.interrupt).clone()
    }
}

/// Ends the execution [`ExecutionState::Failed`] when dropped before it ended,
/// such as when the runtime shuts down, so no caller waits forever.
struct Settle(Arc<Shared>);

impl Drop for Settle {
    fn drop(&mut self) {
        self.0.settle(ExecutionState::Failed(Arc::new(stopped())));
    }
}

/// The host-wide part of an [`ExecutionHost`].
#[derive(Debug)]
struct Host {
    limits: Limits,
    runtime: Handle,
    daemon: Arc<Semaphore>,
    /// The semaphore of each source that has an execution, by source name.
    sources: Mutex<HashMap<String, Arc<Semaphore>>>,
}

impl Host {
    /// The semaphores an execution on `names` takes, in order: one per source,
    /// then the host's.
    fn admission(&self, names: &[String]) -> Admission {
        let mut sources = lock(&self.sources);
        let mut semaphores: Vec<Arc<Semaphore>> = names
            .iter()
            .map(|name| {
                Arc::clone(
                    sources
                        .entry(name.clone())
                        .or_insert_with(|| Arc::new(semaphore(self.limits.per_source))),
                )
            })
            .collect();
        semaphores.push(Arc::clone(&self.daemon));
        Admission {
            semaphores,
            permits: Vec::new(),
        }
    }

    /// Forgets the semaphores of `names` that no execution uses any more.
    ///
    /// A permit and an admission each hold their semaphore, so a semaphore
    /// held only by the map has none.
    fn prune(&self, names: &[String]) {
        let mut sources = lock(&self.sources);
        for name in names {
            if sources
                .get(name)
                .is_some_and(|semaphore| Arc::strong_count(semaphore) == 1)
            {
                sources.remove(name);
            }
        }
    }
}

/// A semaphore of `limit` permits, capped at what Tokio supports.
fn semaphore(limit: NonZeroUsize) -> Semaphore {
    Semaphore::new(limit.get().min(Semaphore::MAX_PERMITS))
}

/// The permits an execution needs and those it holds.
#[derive(Debug)]
struct Admission {
    semaphores: Vec<Arc<Semaphore>>,
    permits: Vec<OwnedSemaphorePermit>,
}

impl Admission {
    /// Takes the next permits that are free now, in order, and returns whether
    /// it holds all of them.
    fn try_admit(&mut self) -> bool {
        while let Some(semaphore) = self.semaphores.get(self.permits.len()) {
            match Arc::clone(semaphore).try_acquire_owned() {
                Ok(permit) => self.permits.push(permit),
                Err(_) => return false,
            }
        }
        true
    }

    fn is_admitted(&self) -> bool {
        self.permits.len() == self.semaphores.len()
    }

    /// Waits for the remaining permits, in order.
    ///
    /// Dropping the future leaves the queue of the semaphore it waits on, and
    /// dropping the admission releases the permits it holds.
    async fn admit(&mut self) -> Result<()> {
        while let Some(semaphore) = self.semaphores.get(self.permits.len()) {
            let permit = Arc::clone(semaphore)
                .acquire_owned()
                .await
                .map_err(|_| stopped())?;
            self.permits.push(permit);
        }
        Ok(())
    }
}

/// What the supervisor of one execution needs.
struct Work {
    host: Arc<Host>,
    names: Vec<String>,
    admission: Admission,
    request: QueryRequest,
    batches: mpsc::Sender<RecordBatch>,
}

/// Admits the execution, runs it on a blocking thread, interrupts it once it
/// is cancelled and settles its state.
///
/// `settle` is an argument, so it is dropped, and the execution settled, even
/// if the task is dropped before it first runs.
async fn supervise(settle: Settle, work: Work) {
    let shared = Arc::clone(&settle.0);
    let Work {
        host,
        names,
        mut admission,
        request,
        batches,
    } = work;

    if !admission.is_admitted() {
        let refused = tokio::select! {
            biased;
            () = shared.cancelled() => Some(ExecutionState::Cancelled),
            admitted = admission.admit() => {
                admitted.err().map(|error| ExecutionState::Failed(Arc::new(error)))
            }
        };
        if let Some(state) = refused {
            drop(admission);
            host.prune(&names);
            shared.settle(state);
            return;
        }
        shared.set_state(ExecutionState::Running);
    }

    let worker = Arc::clone(&shared);
    let mut work = tokio::task::spawn_blocking(move || {
        let state = produce(&worker, request, &batches);
        // The slots are free before the terminal state is published.
        drop(admission);
        state
    });
    let joined = tokio::select! {
        joined = &mut work => joined,
        () = shared.cancelled() => loop {
            if let Some(handle) = shared.interrupt_handle() {
                let interrupt = tokio::task::spawn_blocking(move || handle.cancel());
                tokio::select! {
                    joined = &mut work => break joined,
                    _ = interrupt => {}
                }
            }
            tokio::select! {
                joined = &mut work => break joined,
                () = tokio::time::sleep(CANCEL_INTERVAL) => {}
            }
        },
    };
    let state = joined.unwrap_or_else(|_| ExecutionState::Failed(Arc::new(stopped())));
    host.prune(&names);
    shared.settle(state);
}

/// How a query that did not fail ended.
enum Finish {
    Completed,
    Cancelled,
}

/// Routes and runs `request`, handing its batches to `batches`, and returns the
/// terminal state; runs on a blocking thread.
fn produce(
    shared: &Shared,
    request: QueryRequest,
    batches: &mpsc::Sender<RecordBatch>,
) -> ExecutionState {
    let QueryRequest {
        sources,
        sql,
        options,
    } = request;
    let run = Run {
        shared,
        sql: &sql,
        options: &options,
        batches,
    };
    let finished = match route(&sources).map(|decision| decision.engine()) {
        Ok(Engine::Sqlite) => SqliteConnector::from_configs(sources).and_then(|c| run.on(c)),
        Ok(Engine::DuckDb) => DuckDbConnector::from_configs(sources).and_then(|c| run.on(c)),
        Ok(Engine::Postgres) => postgres(sources).and_then(|c| run.on(c)),
        Err(error) => Err(error),
    };
    terminal(shared, finished)
}

/// The terminal state of an execution whose run ended with `finished`.
fn terminal(shared: &Shared, finished: Result<Finish>) -> ExecutionState {
    match finished {
        Ok(Finish::Completed) => ExecutionState::Completed,
        Ok(Finish::Cancelled) => ExecutionState::Cancelled,
        Err(Error::Cancelled) if shared.is_cancelled() => ExecutionState::Cancelled,
        Err(error) => ExecutionState::Failed(Arc::new(error)),
    }
}

/// One query run on a blocking thread.
struct Run<'a> {
    shared: &'a Shared,
    sql: &'a str,
    options: &'a QueryOptions,
    batches: &'a mpsc::Sender<RecordBatch>,
}

impl Run<'_> {
    /// Opens `connector`, checks the statement, marks the execution
    /// executing, runs the query and hands over its batches.
    ///
    /// It checks for cancellation before opening, after opening and after
    /// the statement check, so an execution cancelled at any point before
    /// `execute` ends [`Finish::Cancelled`] without being marked executing and
    /// without its statement reaching the engine.
    fn on<C: Connector>(&self, connector: C) -> Result<Finish> {
        if self.shared.is_cancelled() {
            return Ok(Finish::Cancelled);
        }
        let mut connection = connector.connect()?;
        *lock(&self.shared.interrupt) = Some(connection.cancel_handle()?);
        if self.shared.is_cancelled() {
            return Ok(Finish::Cancelled);
        }
        connection.check_statement(self.sql)?;
        if self.shared.is_cancelled() {
            return Ok(Finish::Cancelled);
        }
        self.shared
            .progress
            .send_modify(|progress| progress.executing = true);
        let stream = connection.execute(self.sql, self.options)?;
        let schema = stream.schema();
        self.shared
            .progress
            .send_modify(|progress| progress.schema = Some(schema));
        for batch in stream {
            // Sending fails only once the hand-off is closed, which only
            // cancelling does.
            if self.batches.blocking_send(batch?).is_err() {
                return Ok(Finish::Cancelled);
            }
        }
        Ok(Finish::Completed)
    }
}

/// The PostgreSQL connector of the one source of `sources`, whose password
/// is the configuration's credential or none: the daemon's own environment,
/// `PGPASSWORD` included, never supplies one.
fn postgres(sources: Vec<SourceConfig>) -> Result<PostgresConnector> {
    let count = sources.len();
    let mut sources = sources.into_iter();
    match (sources.next(), sources.next()) {
        (Some(source), None) => PostgresConnector::from_config_with_env(source, |_| None),
        _ => Err(Error::config(
            "sources",
            format!("the postgres connector opens exactly one source, but {count} were given"),
        )),
    }
}

/// The sorted, distinct names of `sources`, one slot key each.
fn source_names(sources: &[SourceConfig]) -> Vec<String> {
    let mut names: Vec<String> = sources
        .iter()
        .map(|source| source.name().to_string())
        .collect();
    names.sort();
    names.dedup();
    names
}

/// The failure of an execution whose worker or host stopped before it ended,
/// such as a connector that panicked or a runtime that shut down.
fn stopped() -> Error {
    Error::Query {
        message: "the query worker stopped before the query ended".into(),
        source: None,
    }
}

/// Locks `mutex`, also after a thread panicked while holding it: every value
/// behind these locks is valid after any partial update.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use noetaxis_core::{Capabilities, RecordBatchStream, SourceId, SourceMetadata};

    use super::*;

    /// A connector whose statement check cancels the execution it runs for,
    /// and which records whether `execute` was called.
    struct CancellingConnector {
        cancel: ExecutionCancel,
        executed: Arc<AtomicBool>,
    }

    struct CancellingConnection {
        cancel: ExecutionCancel,
        executed: Arc<AtomicBool>,
    }

    impl Connector for CancellingConnector {
        type Connection = CancellingConnection;
        const NAME: &'static str = "cancelling";

        fn from_config(_config: SourceConfig) -> Result<Self> {
            Err(Error::config(
                "sources",
                "the cancelling connector is built by the test, not from a configuration",
            ))
        }

        fn capabilities(&self) -> Capabilities {
            Capabilities::none()
        }

        fn connect(&self) -> Result<CancellingConnection> {
            Ok(CancellingConnection {
                cancel: self.cancel.clone(),
                executed: Arc::clone(&self.executed),
            })
        }
    }

    impl Connection for CancellingConnection {
        fn capabilities(&self) -> Capabilities {
            Capabilities::none()
        }

        fn discover(&self) -> Result<SourceMetadata> {
            Ok(SourceMetadata {
                source: SourceId::new(CancellingConnector::NAME),
                schemas: Vec::new(),
            })
        }

        fn check_statement(&self, _sql: &str) -> Result<()> {
            self.cancel.cancel();
            Ok(())
        }

        fn execute(
            &mut self,
            _sql: &str,
            _options: &QueryOptions,
        ) -> Result<Box<dyn RecordBatchStream + '_>> {
            self.executed.store(true, Ordering::SeqCst);
            Err(Error::Query {
                message: "the cancelling connector runs no statement".into(),
                source: None,
            })
        }

        fn cancel_handle(&self) -> Result<CancelHandle> {
            Ok(CancelHandle::new(|| {}))
        }
    }

    /// A running execution and the sending end of its hand-off, built as
    /// [`ExecutionHost::submit`] builds them, without a host to run it.
    fn running() -> (Execution, mpsc::Sender<RecordBatch>) {
        let (progress, watcher) = watch::channel(Progress {
            state: ExecutionState::Running,
            executing: false,
            schema: None,
        });
        let (batches, handoff) = mpsc::channel(HANDOFF_BATCHES);
        let shared = Arc::new(Shared {
            progress,
            cancel: watch::Sender::new(false),
            handoff: Mutex::new(handoff),
            interrupt: Mutex::new(None),
        });
        let execution = Execution {
            shared,
            progress: watcher,
            ended: false,
        };
        (execution, batches)
    }

    #[test]
    fn a_cancel_during_the_statement_check_ends_cancelled_without_executing() {
        let (execution, batches) = running();
        let executed = Arc::new(AtomicBool::new(false));
        let connector = CancellingConnector {
            cancel: execution.cancel_handle(),
            executed: Arc::clone(&executed),
        };
        let options = QueryOptions::default();
        let run = Run {
            shared: &execution.shared,
            sql: "SELECT 1",
            options: &options,
            batches: &batches,
        };

        let state = terminal(&execution.shared, run.on(connector));
        execution.shared.settle(state);

        assert!(
            matches!(execution.state(), ExecutionState::Cancelled),
            "{:?}",
            execution.state()
        );
        assert!(!execution.executed());
        assert!(!executed.load(Ordering::SeqCst));
    }
}
