//! The dedicated thread of one connection, which owns the driver's client and a
//! current-thread runtime that drives it.
//!
//! The rules this code follows are documented on the [`postgres`](super) module.
//! The caller's thread only sends a [`Command`] and waits on a standard channel:
//! it never enters the runtime, so a caller on an async runtime's thread neither
//! panics nor drives this connection's I/O.

use std::net::{IpAddr, SocketAddr};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::thread::JoinHandle;

use arrow_array::RecordBatch;
use arrow_schema::SchemaRef;
use tokio::runtime::Runtime;
use tokio::task::JoinHandle as TaskHandle;
use tokio_postgres::config::Host;
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, Config, NoTls, Transaction};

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

/// What the server reported about itself when the connection opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ServerInfo {
    /// `server_version`, such as `18.1`.
    pub(super) version: String,
    /// `server_version_num`, such as `180001`.
    pub(super) version_num: u32,
}

/// A request to the worker thread.
enum Command {
    /// Run one checked statement and send its [`Event`]s.
    Query {
        sql: String,
        max_rows: usize,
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
    /// Returns once the session is ready, with what the server reported, or with
    /// the [`Error::Connection`] on `target` that stopped it.
    pub(super) fn start(config: Config, tls: Tls, target: &str) -> Result<(Self, ServerInfo)> {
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
            Ok(Ok(info)) => Ok((worker, info)),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(Error::Connection {
                target: target.to_string(),
                message: "the connection thread stopped before the session was ready".into(),
                source: None,
            }),
        }
    }

    /// Runs `sql`, which passed the client-side check, and returns its stream once
    /// the first batch was fetched and converted.
    ///
    /// Anything that fails up to and including the first batch is returned here.
    pub(super) fn query(&self, sql: &str, max_rows: usize) -> Result<PostgresStream> {
        let (events, receiver) = mpsc::sync_channel(0);
        self.commands
            .as_ref()
            .ok_or_else(stopped)?
            .send(Command::Query {
                sql: sql.to_string(),
                max_rows,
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

/// Maps a driver error while running a query to the core error.
///
/// The server's refusal to write in a read-only transaction (SQLSTATE 25006) is
/// [`Error::ReadOnly`] carrying the SQLSTATE and the server's message; anything
/// else is [`Error::Query`].
pub(super) fn query_error(cause: tokio_postgres::Error) -> Error {
    if let Some(db) = cause.as_db_error()
        && *db.code() == SqlState::READ_ONLY_SQL_TRANSACTION
    {
        return Error::read_only(format!(
            "the server refused a write in the read-only transaction (SQLSTATE {}): {}",
            db.code().code(),
            db.message()
        ));
    }
    Error::Query {
        message: describe(&cause),
        source: Some(Box::new(cause)),
    }
}

/// The body of the worker thread.
fn run(
    config: &Config,
    tls: Tls,
    target: &str,
    ready: &SyncSender<Result<ServerInfo>>,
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
    let (mut client, connection) = match runtime.block_on(open(config, &tls, target)) {
        Ok(opened) => opened,
        Err(error) => {
            drop(ready.send(Err(error)));
            return;
        }
    };

    let info = runtime.block_on(session_info(&client, target));
    let ready_to_serve = info.is_ok();
    if ready.send(info).is_ok() && ready_to_serve {
        while let Ok(command) = commands.recv() {
            match command {
                Command::Query {
                    sql,
                    max_rows,
                    events,
                } => run_query(&runtime, &mut client, &sql, max_rows, &events),
                Command::Discover { source, reply } => {
                    let metadata =
                        runtime.block_on(discover::discover(&mut client, &source, target));
                    drop(reply.send(metadata));
                }
            }
        }
    }

    // Dropping the client makes the connection task send Terminate and end.
    drop(client);
    drop(runtime.block_on(connection));
}

/// Connects to each address the host resolves to in turn, and spawns the task
/// that drives the first connection that opens.
///
/// The driver would report only the last address's failure, so a refused
/// certificate or password on one address could hide behind a refused TCP
/// connection on another; when every address fails, the error names each
/// address with its failure, and its source is the first failure.
async fn open(config: &Config, tls: &Tls, target: &str) -> Result<(Client, TaskHandle<()>)> {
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
            Ok(opened) => return Ok(opened),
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
fn run_query(
    runtime: &Runtime,
    client: &mut Client,
    sql: &str,
    max_rows: usize,
    events: &SyncSender<Event>,
) {
    let transaction = match runtime.block_on(client.build_transaction().read_only(true).start()) {
        Ok(transaction) => transaction,
        Err(cause) => {
            drop(events.send(Event::Failed(query_error(cause))));
            return;
        }
    };
    let outcome = send_rows(runtime, &transaction, sql, max_rows, events);
    let rollback = runtime.block_on(transaction.rollback());
    let last = match (outcome, rollback) {
        (Ok(()), Ok(())) => Event::Done,
        (Ok(()), Err(cause)) => Event::Failed(query_error(cause)),
        (Err(Some(error)), _) => Event::Failed(error),
        // The stream was dropped: nobody is listening any more.
        (Err(None), _) => return,
    };
    drop(events.send(last));
}

/// Prepares, fetches and sends the rows of `sql` batch by batch.
///
/// The error is `None` when the consumer dropped the stream, so nothing more is
/// sent.
fn send_rows(
    runtime: &Runtime,
    transaction: &Transaction<'_>,
    sql: &str,
    max_rows: usize,
    events: &SyncSender<Event>,
) -> std::result::Result<(), Option<Error>> {
    let failed = |cause| Some(query_error(cause));
    let statement = runtime.block_on(transaction.prepare(sql)).map_err(failed)?;
    let (schema, columns) = stream::plan(&statement).map_err(Some)?;
    let portal = runtime
        .block_on(transaction.bind(&statement, &[]))
        .map_err(failed)?;
    let limit = i32::try_from(max_rows).unwrap_or(i32::MAX);
    let max_rows = usize::try_from(limit).unwrap_or(max_rows);

    let mut rows = runtime
        .block_on(transaction.query_portal(&portal, limit))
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
        if rows.len() < max_rows {
            break;
        }
        rows = runtime
            .block_on(transaction.query_portal(&portal, limit))
            .map_err(failed)?;
        if !rows.is_empty() {
            batch = Some(stream::batch(&schema, &columns, &rows).map_err(Some)?);
        }
    }
    Ok(())
}
