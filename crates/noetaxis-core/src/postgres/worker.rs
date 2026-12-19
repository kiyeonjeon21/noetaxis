//! The dedicated thread of one connection, which owns the driver's client and a
//! current-thread runtime that drives it.
//!
//! The rules this code follows are documented on the [`postgres`](super) module.
//! The caller's thread only sends a [`Command`] and waits on a standard channel:
//! it never enters the runtime, so a caller on an async runtime's thread neither
//! panics nor drives this connection's I/O.

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::task::{Context, Poll, ready};
use std::thread::JoinHandle;
use std::time::Duration;

use arrow_array::RecordBatch;
use arrow_schema::SchemaRef;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::runtime::Runtime;
use tokio::task::JoinHandle as TaskHandle;
use tokio_postgres::config::Host;
use tokio_postgres::error::SqlState;
use tokio_postgres::tls::MakeTlsConnect;
use tokio_postgres::{CancelToken, Client, Config, NoTls, Transaction};

use super::discover;
use super::stream::{self, PostgresStream};
use super::tls::Tls;
use crate::error::{BoxError, Error, Result};
use crate::ident::SourceId;
use crate::metadata::SourceMetadata;

/// The settings every session must report, checked once after connecting.
const SESSION_QUERY: &str = "SELECT current_setting('server_version'), \
     current_setting('server_version_num'), \
     current_setting('default_transaction_read_only'), \
     current_setting('standard_conforming_strings'), \
     current_setting('TimeZone')";

/// How long a cancel request may take, from connecting to the server until the
/// server closed the connection, before it is given up.
const CANCEL_TIMEOUT: Duration = Duration::from_secs(10);

/// How many times a rollback a cancel request interrupted is retried.
const ROLLBACK_ATTEMPTS: usize = 3;

/// The largest `statement_timeout` sent, in milliseconds: the setting is a
/// 32-bit signed integer of milliseconds on the server.
const MAX_STATEMENT_TIMEOUT_MS: u128 = 2_147_483_647;

/// The server's message of a statement its `statement_timeout` interrupted.
const STATEMENT_TIMEOUT_MESSAGE: &str = "canceling statement due to statement timeout";

/// The server's message of a statement a cancel request interrupted.
const USER_REQUEST_MESSAGE: &str = "canceling statement due to user request";

/// What the server reported about itself when the connection opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ServerInfo {
    /// `server_version`, such as `18.1`.
    pub(super) version: String,
    /// `server_version_num`, such as `180001`.
    pub(super) version_num: u32,
}

/// The means to cancel what a session is running: the driver's cancel token,
/// which holds the server's process id and secret key of the session and no
/// password, the address and host name the session connected to, and its TLS
/// setup.
#[derive(Clone)]
pub(super) struct Canceller {
    token: CancelToken,
    tls: Tls,
    address: SocketAddr,
    host: String,
    /// Whether [`cancel`](Self::cancel) was called since the session's current
    /// query started: set before a request is sent, and cleared by the worker
    /// when a query starts.
    requested: Arc<AtomicBool>,
}

impl Canceller {
    /// Sends a cancel request on a new connection to the session's server and
    /// returns once the server closed that connection, or the request failed or
    /// timed out.
    ///
    /// It runs on its own short-lived thread with its own runtime, so it neither
    /// waits on the worker thread, which is busy with the query to cancel, nor
    /// enters a runtime of the calling thread.
    /// A failure is dropped: the server does not report whether a cancel request
    /// had an effect, and the query it would have cancelled ends on its own.
    pub(super) fn cancel(&self) {
        self.requested.store(true, Ordering::SeqCst);
        let canceller = self.clone();
        let sender = std::thread::Builder::new()
            .name("noetaxis-postgres-cancel".into())
            .spawn(move || canceller.send());
        if let Ok(sender) = sender {
            // A sender that panicked has nothing left to clean up.
            drop(sender.join());
        }
    }

    /// The body of a cancel request's thread.
    fn send(self) {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
        else {
            return;
        };
        // The timer is created inside the runtime, which it needs.
        drop(
            runtime.block_on(async { tokio::time::timeout(CANCEL_TIMEOUT, self.request()).await }),
        );
    }

    /// Connects to the session's address and sends the cancel request with the
    /// session's TLS mode, as the driver's `cancel_query` does (tokio-postgres
    /// 0.7.19, `src/cancel_query.rs`), but over a [`CancelSocket`].
    async fn request(self) {
        let Ok(stream) = TcpStream::connect(self.address).await else {
            return;
        };
        let socket = CancelSocket {
            stream,
            write_closed: false,
        };
        let sent = match self.tls {
            Tls::Disabled => self.token.cancel_query_raw(socket, NoTls).await,
            Tls::Enabled(mut make) => {
                // The rustls connector cannot fail here: it checks the host name
                // when it connects.
                let Ok(tls) =
                    MakeTlsConnect::<CancelSocket>::make_tls_connect(&mut make, &self.host);
                self.token.cancel_query_raw(socket, tls).await
            }
        };
        drop(sent);
    }
}

/// The TCP connection of a cancel request, whose shutdown closes the sending
/// side and then reads until the server closes the connection.
///
/// The driver ends the request by shutting its sending side down without
/// waiting for the server (tokio-postgres 0.7.19, `src/cancel_query_raw.rs`),
/// and the server signals the session only after it read the request, so a
/// cancel request sent while nothing runs could otherwise interrupt the next
/// statement of the session; without this wait, the test
/// `idle_cancels_do_not_reach_the_next_query` fails.
/// libpq's `PQcancel` waits for the close for the same reason.
struct CancelSocket {
    stream: TcpStream,
    write_closed: bool,
}

impl AsyncRead for CancelSocket {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for CancelSocket {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().stream).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if !this.write_closed {
            // Reading on tells when the server closed the connection, also when
            // closing the sending side failed because it already did.
            drop(ready!(Pin::new(&mut this.stream).poll_shutdown(cx)));
            this.write_closed = true;
        }
        let mut bytes = [0; 256];
        loop {
            let mut buf = ReadBuf::new(&mut bytes);
            match ready!(Pin::new(&mut this.stream).poll_read(cx, &mut buf)) {
                Ok(()) if !buf.filled().is_empty() => {}
                // The end of the stream, or a reset: the server closed it.
                Ok(()) | Err(_) => return Poll::Ready(Ok(())),
            }
        }
    }
}

/// A request to the worker thread.
enum Command {
    /// Run one checked statement, with its row limit and statement timeout if
    /// any, and send its [`Event`]s.
    Query {
        sql: String,
        max_batch_rows: usize,
        max_rows: Option<NonZeroUsize>,
        timeout: Option<Duration>,
        events: SyncSender<Event>,
    },
    /// Read the catalog as the metadata of `source` and send the outcome.
    Discover {
        source: SourceId,
        reply: SyncSender<Result<SourceMetadata>>,
    },
}

/// What the worker sends back while it runs a query.
pub(super) enum Event {
    /// The first batch was fetched and the result has this schema.
    Started(SchemaRef),
    /// The next batch of rows, at most the batch bound.
    Batch(RecordBatch),
    /// The result ended and the transaction was rolled back.
    Done,
    /// The query failed; nothing follows.
    Failed(Error),
}

/// The handle of a connection's worker thread.
///
/// Dropping it closes the command channel, which makes the thread close the
/// session and exit, and waits for that.
pub(super) struct Worker {
    commands: Option<Sender<Command>>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    /// Starts the worker thread, connects with `config` and `tls`, and checks the
    /// session.
    ///
    /// Returns once the session is ready, with what the server reported and the
    /// means to cancel the session's queries, or with the [`Error::Connection`]
    /// on `target` that stopped it.
    pub(super) fn start(
        config: Config,
        tls: Tls,
        target: &str,
    ) -> Result<(Self, ServerInfo, Canceller)> {
        let (ready_sender, ready) = mpsc::sync_channel(1);
        let (commands, command_receiver) = mpsc::channel();
        let thread_target = target.to_string();
        let thread = std::thread::Builder::new()
            .name("noetaxis-postgres".into())
            .spawn(move || {
                run(
                    &config,
                    tls,
                    &thread_target,
                    &ready_sender,
                    &command_receiver,
                )
            })
            .map_err(|cause| Error::Connection {
                target: target.to_string(),
                message: format!("cannot start the connection thread: {cause}"),
                source: Some(Box::new(cause)),
            })?;
        let outcome = ready.recv();
        let worker = Self {
            commands: Some(commands),
            thread: Some(thread),
        };
        match outcome {
            Ok(Ok((info, canceller))) => Ok((worker, info, canceller)),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(Error::Connection {
                target: target.to_string(),
                message: "the connection thread stopped before the session was ready".into(),
                source: None,
            }),
        }
    }

    /// Runs `sql`, which passed the client-side check, with the server's
    /// `statement_timeout` set to `timeout` if any, and returns its stream once
    /// the first batch was fetched and converted.
    ///
    /// Batches hold at most `max_batch_rows` rows, and with `max_rows` set the
    /// stream yields at most that many rows and then ends with
    /// [`Error::RowLimit`] if the result has more; see [`send_rows`].
    /// Anything that fails up to and including the first batch is returned here.
    pub(super) fn query(
        &self,
        sql: &str,
        max_batch_rows: usize,
        max_rows: Option<NonZeroUsize>,
        timeout: Option<Duration>,
    ) -> Result<PostgresStream> {
        let (events, receiver) = mpsc::sync_channel(0);
        self.commands
            .as_ref()
            .ok_or_else(stopped)?
            .send(Command::Query {
                sql: sql.to_string(),
                max_batch_rows,
                max_rows,
                timeout,
                events,
            })
            .map_err(|_| stopped())?;
        match receiver.recv() {
            Ok(Event::Started(schema)) => Ok(PostgresStream::new(schema, receiver)),
            Ok(Event::Failed(error)) => Err(error),
            Ok(Event::Batch(_) | Event::Done) => Err(Error::Query {
                message: "the connection thread sent rows before the result's schema".into(),
                source: None,
            }),
            Err(_) => Err(stopped()),
        }
    }

    /// Reads the catalog as the metadata of `source`; failures, including a
    /// worker thread that is gone, are [`Error::Metadata`] naming `target`.
    pub(super) fn discover(&self, source: &SourceId, target: &str) -> Result<SourceMetadata> {
        let gone = || Error::Metadata {
            target: target.to_string(),
            message: "the connection thread has stopped; open a new connection".into(),
            source: None,
        };
        let (reply, receiver) = mpsc::sync_channel(1);
        self.commands
            .as_ref()
            .ok_or_else(gone)?
            .send(Command::Discover {
                source: source.clone(),
                reply,
            })
            .map_err(|_| gone())?;
        receiver.recv().map_err(|_| gone())?
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        drop(self.commands.take());
        if let Some(thread) = self.thread.take() {
            // A worker that panicked has nothing left to clean up.
            drop(thread.join());
        }
    }
}

/// The error of a request to a worker thread that is gone.
pub(super) fn stopped() -> Error {
    Error::Query {
        message: "the connection thread has stopped; open a new connection".into(),
        source: None,
    }
}

/// The text of a driver error: the server's message and SQLSTATE for a server
/// error, otherwise the driver's message and every cause.
///
/// Neither the driver nor the server puts a password in an error, and this adds
/// none.
pub(super) fn describe(cause: &tokio_postgres::Error) -> String {
    if let Some(db) = cause.as_db_error() {
        return format!("{db} (SQLSTATE {})", db.code().code());
    }
    let mut text = cause.to_string();
    let mut source = std::error::Error::source(cause);
    while let Some(inner) = source {
        text.push_str(": ");
        text.push_str(&inner.to_string());
        source = inner.source();
    }
    text
}

/// Maps a driver error while opening the session to [`Error::Connection`].
fn connection_error(target: &str, cause: tokio_postgres::Error) -> Error {
    Error::Connection {
        target: target.to_string(),
        message: describe(&cause),
        source: Some(Box::new(cause)),
    }
}

/// What tells apart why a query was interrupted: its statement timeout, if any,
/// and whether a cancel request was sent while it ran.
#[derive(Clone, Copy)]
struct Interrupts<'a> {
    timeout: Option<Duration>,
    cancel_requested: &'a AtomicBool,
}

/// Maps a driver error while running a query to the core error.
///
/// The server's refusal to write in a read-only transaction (SQLSTATE 25006) is
/// [`Error::ReadOnly`] carrying the SQLSTATE and the server's message, and a
/// statement interrupted with SQLSTATE 57014 (`query_canceled`) is
/// [`Error::Cancelled`], or [`Error::Timeout`] when the query has a statement
/// timeout and [`timed_out`] tells that it fired, and so is a refusal in a
/// transaction an unseen interrupt aborted (see [`is_lost_interrupt`]); a
/// missing privilege (SQLSTATE
/// 42501, `insufficient_privilege`) is [`Error::PermissionDenied`] carrying the
/// SQLSTATE and the server's message; an operation that does not apply to a
/// type (see [`is_type_mismatch`]) is [`Error::TypeMismatch`], likewise; anything
/// else is [`Error::Query`], including a failure for want of a resource
/// (classes 53 and 54).
fn query_error(cause: tokio_postgres::Error, interrupts: Interrupts<'_>) -> Error {
    if is_cancelled(&cause) {
        return interrupted(cause.as_db_error().map(|db| db.message()), interrupts);
    }
    if cause.code().is_some_and(is_lost_interrupt) {
        return interrupted(None, interrupts);
    }
    if let Some(db) = cause.as_db_error()
        && *db.code() == SqlState::READ_ONLY_SQL_TRANSACTION
    {
        return Error::read_only(format!(
            "the server refused a write in the read-only transaction (SQLSTATE {}): {}",
            db.code().code(),
            db.message()
        ));
    }
    if cause.code() == Some(&SqlState::INSUFFICIENT_PRIVILEGE) {
        return Error::PermissionDenied {
            message: describe(&cause),
            source: Some(Box::new(cause)),
        };
    }
    if cause.code().is_some_and(is_type_mismatch) {
        return Error::TypeMismatch {
            message: describe(&cause),
            source: Some(Box::new(cause)),
        };
    }
    Error::Query {
        message: describe(&cause),
        source: Some(Box::new(cause)),
    }
}

/// Whether `code` reports an operation that does not apply to the type of a
/// value: no function or operator for the argument types (SQLSTATE 42883,
/// `undefined_function`), such as `COUNT(DISTINCT ...)` on `json`, a value of
/// the wrong type (42804, `datatype_mismatch`), or a cast that does not exist
/// (42846, `cannot_coerce`).
fn is_type_mismatch(code: &SqlState) -> bool {
    [
        SqlState::UNDEFINED_FUNCTION,
        SqlState::DATATYPE_MISMATCH,
        SqlState::CANNOT_COERCE,
    ]
    .contains(code)
}

/// Whether `cause` is the server's report that a cancel request or the
/// statement timeout interrupted the statement.
fn is_cancelled(cause: &tokio_postgres::Error) -> bool {
    cause.code() == Some(&SqlState::QUERY_CANCELED)
}

/// The error of a statement that the statement timeout or a cancel request
/// interrupted, with the server's `message` if it was seen: [`Error::Timeout`]
/// when the query has a statement timeout and [`timed_out`] tells that it
/// fired, else [`Error::Cancelled`].
fn interrupted(message: Option<&str>, interrupts: Interrupts<'_>) -> Error {
    match interrupts.timeout {
        Some(timeout) if timed_out(message, interrupts.cancel_requested.load(Ordering::SeqCst)) => {
            Error::Timeout { timeout }
        }
        _ => Error::Cancelled,
    }
}

/// Whether `code` is the server's refusal of a statement in a transaction
/// that an error the driver never read aborted (SQLSTATE 25P02,
/// `in_failed_sql_transaction`), which only an interrupt can be.
///
/// A query's transaction holds only its own statements, and the driver
/// returns the error of each but one the server raises after the last reply
/// the driver waits for: `prepare` returns on the statement's description and
/// `bind` on BindComplete, before the server has processed the Sync behind
/// them (tokio-postgres 0.7.19, `src/prepare.rs`, lines 69 to 83, and
/// `src/bind.rs`, lines 30 to 35), while a fetch reads up to ReadyForQuery
/// (`src/query.rs`, line 358).
/// The statement timeout or a cancel request that fires in that window
/// aborts the transaction unseen, and the server refuses the next statement
/// with 25P02, as CI run 50463302541 showed for the first fetch after `bind`
/// under a 200 ms timeout.
/// Every other error of a statement is the reply to that statement.
fn is_lost_interrupt(code: &SqlState) -> bool {
    *code == SqlState::IN_FAILED_SQL_TRANSACTION
}

/// Whether a statement interrupted with SQLSTATE 57014 and the server's
/// `message` ran out of its statement timeout rather than being cancelled.
///
/// The server's English message tells; a message in another language (with
/// `lc_messages` set so) is a timeout unless a cancel request was sent while
/// the query ran.
fn timed_out(message: Option<&str>, cancel_requested: bool) -> bool {
    match message {
        Some(STATEMENT_TIMEOUT_MESSAGE) => true,
        Some(USER_REQUEST_MESSAGE) => false,
        _ => !cancel_requested,
    }
}

/// The statement that sets the server's statement timeout to `timeout` for the
/// rest of the current transaction, in whole milliseconds, at least 1.
fn set_statement_timeout(timeout: Duration) -> String {
    let millis = timeout.as_millis().clamp(1, MAX_STATEMENT_TIMEOUT_MS);
    format!("SET LOCAL statement_timeout = {millis}")
}

/// The body of the worker thread.
fn run(
    config: &Config,
    tls: Tls,
    target: &str,
    ready: &SyncSender<Result<(ServerInfo, Canceller)>>,
    commands: &Receiver<Command>,
) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
    {
        Ok(runtime) => runtime,
        Err(cause) => {
            drop(ready.send(Err(Error::Connection {
                target: target.to_string(),
                message: format!("cannot start the connection runtime: {cause}"),
                source: Some(Box::new(cause)),
            })));
            return;
        }
    };
    let (mut client, connection, canceller) = match runtime.block_on(open(config, &tls, target)) {
        Ok(opened) => opened,
        Err(error) => {
            drop(ready.send(Err(error)));
            return;
        }
    };
    let cancel_requested = Arc::clone(&canceller.requested);

    let info = runtime
        .block_on(session_info(&client, target))
        .map(|info| (info, canceller));
    let ready_to_serve = info.is_ok();
    if ready.send(info).is_ok() && ready_to_serve {
        while let Ok(command) = commands.recv() {
            match command {
                Command::Query {
                    sql,
                    max_batch_rows,
                    max_rows,
                    timeout,
                    events,
                } => {
                    let interrupts = Interrupts {
                        timeout,
                        cancel_requested: &cancel_requested,
                    };
                    let fetch = Fetch {
                        max_batch_rows,
                        max_rows,
                    };
                    run_query(&runtime, &mut client, &sql, fetch, interrupts, &events);
                }
                Command::Discover { source, reply } => {
                    let metadata =
                        runtime.block_on(discover::discover(&mut client, &source, target));
                    if metadata.is_err() {
                        // A cancel request may have interrupted the rollback of
                        // the discovery transaction; outside a transaction this
                        // is only a warning.
                        drop(roll_back(&runtime, &mut client));
                    }
                    drop(reply.send(metadata));
                }
            }
        }
    }

    // Dropping the client makes the connection task send Terminate and end.
    drop(client);
    drop(runtime.block_on(connection));
}

/// Connects to each address the host resolves to in turn, spawns the task that
/// drives the first connection that opens, and returns its client and the means
/// to cancel its queries.
///
/// The driver would report only the last address's failure, so a refused
/// certificate or password on one address could hide behind a refused TCP
/// connection on another; when every address fails, the error names each
/// address with its failure, and its source is the first failure.
async fn open(
    config: &Config,
    tls: &Tls,
    target: &str,
) -> Result<(Client, TaskHandle<()>, Canceller)> {
    let failure = |message: String, source: Option<BoxError>| Error::Connection {
        target: target.to_string(),
        message,
        source,
    };
    let (host, port) = match (config.get_hosts(), config.get_ports()) {
        ([Host::Tcp(host)], [port]) => (host.as_str(), *port),
        _ => {
            return Err(failure(
                "the configuration names no single TCP host and port".into(),
                None,
            ));
        }
    };
    let mut addresses: Vec<IpAddr> = Vec::new();
    for address in tokio::net::lookup_host((host, port))
        .await
        .map_err(|cause| {
            failure(
                format!("cannot resolve the host {host}: {cause}"),
                Some(Box::new(cause)),
            )
        })?
    {
        if !addresses.contains(&address.ip()) {
            addresses.push(address.ip());
        }
    }

    let mut failures = Vec::new();
    for address in &addresses {
        let mut attempt = config.clone();
        attempt.hostaddr(*address);
        let opened = match tls {
            Tls::Disabled => attempt.connect(NoTls).await.map(|(client, connection)| {
                (client, tokio::spawn(async { drop(connection.await) }))
            }),
            Tls::Enabled(make) => {
                attempt
                    .connect(make.clone())
                    .await
                    .map(|(client, connection)| {
                        (client, tokio::spawn(async { drop(connection.await) }))
                    })
            }
        };
        match opened {
            Ok((client, connection)) => {
                let canceller = Canceller {
                    token: client.cancel_token(),
                    tls: tls.clone(),
                    address: SocketAddr::new(*address, port),
                    host: host.to_string(),
                    requested: Arc::new(AtomicBool::new(false)),
                };
                return Ok((client, connection, canceller));
            }
            Err(cause) => failures.push((SocketAddr::new(*address, port), cause)),
        }
    }

    let message = match failures.as_slice() {
        [] => format!("the host {host} resolves to no address"),
        [(_, cause)] => describe(cause),
        all => all
            .iter()
            .map(|(address, cause)| format!("{address}: {}", describe(cause)))
            .collect::<Vec<_>>()
            .join("; "),
    };
    let source = failures
        .into_iter()
        .next()
        .map(|(_, cause)| Box::new(cause) as BoxError);
    Err(failure(message, source))
}

/// Reads the server version and checks that the session settings the
/// read-only layers and the result mapping rely on are in effect.
async fn session_info(client: &Client, target: &str) -> Result<ServerInfo> {
    let failure = |message: String| Error::Connection {
        target: target.to_string(),
        message,
        source: None,
    };
    let row = client
        .query_one(SESSION_QUERY, &[])
        .await
        .map_err(|cause| connection_error(target, cause))?;
    let setting = |index: usize| {
        row.try_get::<_, String>(index)
            .map_err(|cause| connection_error(target, cause))
    };
    let version = setting(0)?;
    let version_num = setting(1)?.parse::<u32>().map_err(|_| {
        failure("the server reported a server_version_num that is not a number".into())
    })?;
    for (index, name, expected, purpose) in [
        (
            2,
            "default_transaction_read_only",
            "on",
            "the read-only checks",
        ),
        (
            3,
            "standard_conforming_strings",
            "on",
            "the read-only checks",
        ),
        (4, "TimeZone", "UTC", "the timestamp results"),
    ] {
        if setting(index)? != expected {
            return Err(failure(format!(
                "the server did not apply {name}={expected} from the startup options, which \
                 {purpose} rely on; connect to the server directly rather than through a \
                 proxy that drops startup options"
            )));
        }
    }
    Ok(ServerInfo {
        version,
        version_num,
    })
}

/// Runs one statement in its own read-only transaction, sends its events, and
/// rolls the transaction back, also when the consumer went away early.
///
/// The statement timeout, set inside the transaction, ends with it.
fn run_query(
    runtime: &Runtime,
    client: &mut Client,
    sql: &str,
    fetch: Fetch,
    interrupts: Interrupts<'_>,
    events: &SyncSender<Event>,
) {
    interrupts.cancel_requested.store(false, Ordering::SeqCst);
    let transaction = match runtime.block_on(client.build_transaction().read_only(true).start()) {
        Ok(transaction) => transaction,
        Err(cause) => {
            drop(events.send(Event::Failed(query_error(cause, interrupts))));
            return;
        }
    };
    let outcome = send_rows(runtime, &transaction, sql, fetch, interrupts, events);
    let rollback = match runtime.block_on(transaction.rollback()) {
        Err(cause) if is_cancelled(&cause) => roll_back(runtime, client),
        rollback => rollback,
    };
    let last = match (outcome, rollback) {
        (Ok(()), Ok(())) => Event::Done,
        (Ok(()), Err(cause)) => Event::Failed(query_error(cause, interrupts)),
        (Err(Some(error)), _) => Event::Failed(error),
        // The stream was dropped: nobody is listening any more.
        (Err(None), _) => return,
    };
    drop(events.send(last));
}

/// Ends the transaction of the session with `ROLLBACK`, again as long as a
/// cancel request interrupts it, up to [`ROLLBACK_ATTEMPTS`] times.
///
/// A cancel request that arrives as a query ends can land on the rollback that
/// follows it, which leaves the transaction open in its failed state, where the
/// server refuses every later statement until it is rolled back.
/// Outside a transaction, `ROLLBACK` is only a warning.
fn roll_back(
    runtime: &Runtime,
    client: &mut Client,
) -> std::result::Result<(), tokio_postgres::Error> {
    let mut attempt = 1;
    loop {
        match runtime.block_on(client.batch_execute("ROLLBACK")) {
            Err(cause) if is_cancelled(&cause) && attempt < ROLLBACK_ATTEMPTS => attempt += 1,
            outcome => return outcome,
        }
    }
}

/// How many rows one query fetches: at most `max_batch_rows` per batch and, if
/// set, at most `max_rows` in total.
#[derive(Debug, Clone, Copy)]
struct Fetch {
    max_batch_rows: usize,
    max_rows: Option<NonZeroUsize>,
}

impl Fetch {
    /// How many rows the next fetch asks the portal for after `sent` rows: the
    /// batch bound, never more than the row limit leaves, and at most
    /// `i32::MAX`, the most one fetch can ask for.
    /// It is at least 1, since asking the portal for 0 rows means every
    /// remaining row; [`Fetch::reached`] tells when no row is left.
    fn next(self, sent: usize) -> i32 {
        let rows = self.max_rows.map_or(self.max_batch_rows, |max_rows| {
            self.max_batch_rows.min(max_rows.get().saturating_sub(sent))
        });
        i32::try_from(rows.max(1)).unwrap_or(i32::MAX)
    }

    /// The row limit, once `sent` rows reached it.
    fn reached(self, sent: usize) -> Option<usize> {
        self.max_rows
            .map(NonZeroUsize::get)
            .filter(|&max_rows| sent >= max_rows)
    }
}

/// Sets the statement timeout if any, then prepares, fetches and sends the rows
/// of `sql` batch by batch.
///
/// No fetch asks for more rows than the row limit leaves, so a row past the
/// limit is never converted and a value in it cannot fail the query.
/// After the last allowed row, one more fetch of a single row only checks
/// whether the result goes on, and the query fails with [`Error::RowLimit`] if
/// it does.
///
/// The error is `None` when the consumer dropped the stream, so nothing more is
/// sent.
fn send_rows(
    runtime: &Runtime,
    transaction: &Transaction<'_>,
    sql: &str,
    fetch: Fetch,
    interrupts: Interrupts<'_>,
    events: &SyncSender<Event>,
) -> std::result::Result<(), Option<Error>> {
    let failed = |cause| Some(query_error(cause, interrupts));
    if let Some(timeout) = interrupts.timeout {
        runtime
            .block_on(transaction.batch_execute(&set_statement_timeout(timeout)))
            .map_err(failed)?;
    }
    let statement = runtime.block_on(transaction.prepare(sql)).map_err(failed)?;
    let (schema, columns) = stream::plan(&statement).map_err(Some)?;
    let portal = runtime
        .block_on(transaction.bind(&statement, &[]))
        .map_err(failed)?;
    let mut sent = 0;
    let mut wanted = fetch.next(sent);
    let mut rows = runtime
        .block_on(transaction.query_portal(&portal, wanted))
        .map_err(failed)?;
    // The first batch is converted before the start is reported, so a value of
    // it that cannot be converted fails `execute` itself.
    let mut batch = if rows.is_empty() {
        None
    } else {
        Some(stream::batch(&schema, &columns, &rows).map_err(Some)?)
    };
    events
        .send(Event::Started(schema.clone()))
        .map_err(|_| None)?;
    while let Some(ready) = batch.take() {
        events.send(Event::Batch(ready)).map_err(|_| None)?;
        if rows.len() < usize::try_from(wanted).unwrap_or(usize::MAX) {
            break;
        }
        sent += rows.len();
        if let Some(max_rows) = fetch.reached(sent) {
            // One more row, never converted, tells a cut-off result from one
            // that ends exactly at the limit.
            let more = runtime
                .block_on(transaction.query_portal(&portal, 1))
                .map_err(failed)?;
            return if more.is_empty() {
                Ok(())
            } else {
                Err(Some(Error::RowLimit { max_rows }))
            };
        }
        wanted = fetch.next(sent);
        rows = runtime
            .block_on(transaction.query_portal(&portal, wanted))
            .map_err(failed)?;
        if !rows.is_empty() {
            batch = Some(stream::batch(&schema, &columns, &rows).map_err(Some)?);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_fetch_asks_for_rows_past_the_row_limit() {
        let unbounded = Fetch {
            max_batch_rows: 8192,
            max_rows: None,
        };
        assert_eq!(unbounded.next(0), 8192);
        assert_eq!(unbounded.next(1_000_000), 8192);
        assert_eq!(unbounded.reached(1_000_000), None);

        let bounded = Fetch {
            max_batch_rows: 3,
            max_rows: NonZeroUsize::new(7),
        };
        let sizes: Vec<i32> = [0, 3, 6].map(|sent| bounded.next(sent)).to_vec();
        assert_eq!(sizes, [3, 3, 1]);
        assert_eq!(bounded.reached(6), None);
        assert_eq!(bounded.reached(7), Some(7));

        let small_limit = Fetch {
            max_batch_rows: 8192,
            max_rows: NonZeroUsize::new(2),
        };
        assert_eq!(small_limit.next(0), 2);
        assert_eq!(small_limit.reached(2), Some(2));
        // Never 0, which would ask the portal for every remaining row.
        assert_eq!(small_limit.next(2), 1);

        let huge_batch = Fetch {
            max_batch_rows: usize::MAX,
            max_rows: None,
        };
        assert_eq!(huge_batch.next(0), i32::MAX);
    }

    #[test]
    fn only_a_type_error_is_a_type_mismatch() {
        for code in ["42883", "42804", "42846"] {
            assert!(is_type_mismatch(&SqlState::from_code(code)), "{code}");
        }
        // Insufficient resources (class 53), a program limit (class 54), a
        // missing privilege, a syntax error and a cancellation are not.
        for code in [
            "53000", "53100", "53200", "53300", "53400", "54000", "54001", "54011", "42501",
            "42601", "57014", "XX000",
        ] {
            assert!(!is_type_mismatch(&SqlState::from_code(code)), "{code}");
        }
    }

    #[test]
    fn the_server_message_tells_a_timeout_from_a_cancel_request() {
        for cancel_requested in [false, true] {
            assert!(timed_out(Some(STATEMENT_TIMEOUT_MESSAGE), cancel_requested));
            assert!(!timed_out(Some(USER_REQUEST_MESSAGE), cancel_requested));
        }
        // A message in another language: a cancel request decides.
        let translated = Some("a message translated with lc_messages");
        assert!(timed_out(translated, false));
        assert!(!timed_out(translated, true));
        assert!(timed_out(None, false));
        assert!(!timed_out(None, true));
    }

    #[test]
    fn only_a_refusal_in_a_failed_transaction_is_a_lost_interrupt() {
        assert!(is_lost_interrupt(&SqlState::from_code("25P02")));
        // A cancellation is read as itself; a read-only refusal, a
        // serialization failure and a syntax error are other errors.
        for code in ["57014", "25006", "40001", "42601"] {
            assert!(!is_lost_interrupt(&SqlState::from_code(code)), "{code}");
        }
    }

    #[test]
    fn an_interrupt_is_a_timeout_only_with_a_timeout_and_without_a_cancel_request() {
        let timeout = Duration::from_millis(200);
        for (query_timeout, cancel_requested, message, expected) in [
            (Some(timeout), false, None, Error::Timeout { timeout }),
            (Some(timeout), true, None, Error::Cancelled),
            (
                Some(timeout),
                true,
                Some(STATEMENT_TIMEOUT_MESSAGE),
                Error::Timeout { timeout },
            ),
            (
                Some(timeout),
                false,
                Some(USER_REQUEST_MESSAGE),
                Error::Cancelled,
            ),
            (None, false, None, Error::Cancelled),
            (
                None,
                false,
                Some(STATEMENT_TIMEOUT_MESSAGE),
                Error::Cancelled,
            ),
        ] {
            let requested = AtomicBool::new(cancel_requested);
            let interrupts = Interrupts {
                timeout: query_timeout,
                cancel_requested: &requested,
            };
            let error = interrupted(message, interrupts);
            assert_eq!(
                format!("{error:?}"),
                format!("{expected:?}"),
                "{query_timeout:?} {cancel_requested} {message:?}"
            );
        }
    }

    #[test]
    fn the_statement_timeout_is_sent_in_whole_milliseconds() {
        assert_eq!(
            set_statement_timeout(Duration::from_millis(200)),
            "SET LOCAL statement_timeout = 200"
        );
        assert_eq!(
            set_statement_timeout(Duration::from_micros(1_500_900)),
            "SET LOCAL statement_timeout = 1500"
        );
        assert_eq!(
            set_statement_timeout(Duration::from_micros(10)),
            "SET LOCAL statement_timeout = 1"
        );
        assert_eq!(
            set_statement_timeout(Duration::from_secs(u64::MAX)),
            "SET LOCAL statement_timeout = 2147483647"
        );
    }
}
