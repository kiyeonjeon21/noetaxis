//! The lazily fetched record batch stream of a DuckDB query.
//!
//! The rules this code follows are documented on the [`duckdb`](super) module.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ::duckdb::Statement;
use arrow_array::{Array, RecordBatch};
use arrow_schema::SchemaRef;

use crate::error::{Error, Result};
use crate::stream::{QueryOptions, RecordBatchStream};
use crate::watchdog::Watchdog;

/// Maps a failure of DuckDB to the core error, regardless of cancellation.
///
/// Every engine failure is [`Error::Query`] with DuckDB's own message, including
/// the permission errors the contained session raises; see the module
/// documentation.
/// [`running_error`] is the mapping for a query that can be cancelled.
pub(super) fn query_error(error: ::duckdb::Error) -> Error {
    Error::Query {
        message: error.to_string(),
        source: Some(Box::new(error)),
    }
}

/// The statement timeout of one query: the watchdog that interrupts DuckDB when
/// the timeout expires, and that timeout.
///
/// Dropping it stops and joins the watchdog, so a stream drops it as soon as it is
/// finished, and a finished stream that is kept cannot fire.
pub(super) struct StatementTimer {
    watchdog: Watchdog,
    timeout: Duration,
}

impl StatementTimer {
    /// A timer for a query whose `watchdog` was armed with `timeout`.
    pub(super) fn new(watchdog: Watchdog, timeout: Duration) -> Self {
        Self { watchdog, timeout }
    }

    /// Whether the timeout expired; the watchdog sets this before it interrupts.
    fn fired(&self) -> bool {
        self.watchdog.fired()
    }

    fn error(&self) -> Error {
        Error::Timeout {
            timeout: self.timeout,
        }
    }
}

/// What stops a running query: the connection's cancellation flag and the
/// query's statement timer, if any.
///
/// A requested cancellation wins over an expired timeout, and either one turns an
/// engine failure into [`Error::Cancelled`] or [`Error::Timeout`]; see
/// [`Interrupts::running_error`].
pub(super) struct Interrupts {
    /// Set by the connection's cancel handle, cleared by `execute` before the
    /// query starts.
    cancel_requested: Arc<AtomicBool>,
    /// The statement timeout, until the query is finished.
    timer: Option<StatementTimer>,
}

impl Interrupts {
    /// The interrupts of one query: the connection's `cancel_requested` flag and
    /// its statement `timer`, if one was armed.
    pub(super) fn new(cancel_requested: Arc<AtomicBool>, timer: Option<StatementTimer>) -> Self {
        Self {
            cancel_requested,
            timer,
        }
    }

    /// The error that stopped the query, if one did: [`Error::Cancelled`] once a
    /// cancellation was requested, otherwise [`Error::Timeout`] once the statement
    /// timeout expired.
    fn stopped(&self) -> Option<Error> {
        if self.cancel_requested.load(Ordering::SeqCst) {
            return Some(Error::Cancelled);
        }
        self.timer
            .as_ref()
            .filter(|timer| timer.fired())
            .map(StatementTimer::error)
    }

    /// [`Error::Cancelled`] or [`Error::Timeout`] if the query was stopped, so no
    /// further engine call is started after an interrupt that arrived while
    /// nothing ran.
    pub(super) fn check(&self) -> Result<()> {
        self.stopped().map_or(Ok(()), Err)
    }

    /// Maps a failure of DuckDB while the query runs to the core error.
    ///
    /// While a cancellation is requested, any engine failure is
    /// [`Error::Cancelled`]; otherwise, once the statement timeout expired, it is
    /// [`Error::Timeout`]: the interrupt is what made it fail.
    /// Any other failure is [`query_error`].
    pub(super) fn running_error(&self, error: ::duckdb::Error) -> Error {
        self.stopped().unwrap_or_else(|| query_error(error))
    }

    /// Replaces an [`Error::Query`] that a cancellation or the statement timeout
    /// caused with [`Error::Cancelled`] or [`Error::Timeout`]; any other error,
    /// such as [`Error::ReadOnly`], is kept.
    pub(super) fn explain(&self, error: Error) -> Error {
        match error {
            Error::Query { .. } => self.stopped().unwrap_or(error),
            error => error,
        }
    }

    /// Stops the statement timer, so a finished query is never interrupted.
    fn disarm(&mut self) {
        self.timer = None;
    }
}

/// The rows of one DuckDB statement, fetched one engine chunk at a time and
/// re-sliced to the batch bound.
///
/// It owns the executing statement, so dropping the stream drops the statement
/// and its pending result, which stops the query.
/// It also owns the statement timer, if any, which is dropped first, so the
/// watchdog is stopped before the statement is dropped.
pub(super) struct DuckDbStream<'conn> {
    /// The cancellation flag and the statement timer; once either stopped the
    /// query, no chunk is fetched any more and an engine failure is
    /// [`Error::Cancelled`] or [`Error::Timeout`].
    interrupts: Interrupts,
    statement: Statement<'conn>,
    schema: SchemaRef,
    max_batch_rows: usize,
    /// The chunk being sliced, and the offset of its first row not yet yielded.
    pending: Option<(RecordBatch, usize)>,
    /// Set once DuckDB reported the end of the result or any error occurred, so
    /// the statement is never fetched from again.
    finished: bool,
}

impl<'conn> DuckDbStream<'conn> {
    /// Starts the streaming execution of `statement` and reads its schema.
    ///
    /// No chunk is fetched yet: the first one is fetched by the first call to
    /// `next`.
    /// `interrupts` holds the connection's cancellation flag, cleared by
    /// `execute` before the query started, and the statement timer armed by
    /// `execute`, which the stream drops once it is finished.
    pub(super) fn start(
        mut statement: Statement<'conn>,
        options: &QueryOptions,
        interrupts: Interrupts,
    ) -> Result<Self> {
        let schema = statement
            .stream_arrow([])
            .map_err(|error| interrupts.running_error(error))?
            .get_schema();
        Ok(Self {
            interrupts,
            statement,
            schema,
            max_batch_rows: options.max_batch_rows.get(),
            pending: None,
            finished: false,
        })
    }

    /// The next engine chunk with at least one row, with the stream's schema, or
    /// `None` at the end of the result.
    fn fetch(&mut self) -> Result<Option<RecordBatch>> {
        loop {
            self.interrupts.check()?;
            let Some(chunk) = self
                .statement
                .step()
                .map_err(|error| self.interrupts.running_error(error))?
            else {
                return Ok(None);
            };
            if chunk.is_empty() {
                continue;
            }
            // The chunk's struct fields are the result columns; rebuilding the batch
            // on the stream's schema gives every batch exactly that schema.
            return RecordBatch::try_new(self.schema.clone(), chunk.columns().to_vec())
                .map(Some)
                .map_err(|error| Error::Query {
                    message: format!("cannot build a record batch: {error}"),
                    source: Some(Box::new(error)),
                });
        }
    }

    /// Marks the stream finished and stops its statement timer, so a finished
    /// stream that is kept never fires.
    fn finish(&mut self) {
        self.finished = true;
        self.interrupts.disarm();
    }
}

impl Iterator for DuckDbStream<'_> {
    type Item = Result<RecordBatch>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some((chunk, offset)) = self.pending.take() {
                let remaining = chunk.num_rows().saturating_sub(offset);
                if remaining > 0 {
                    let length = remaining.min(self.max_batch_rows);
                    let slice = chunk.slice(offset, length);
                    self.pending = Some((chunk, offset + length));
                    return Some(Ok(slice));
                }
            }
            if self.finished {
                return None;
            }
            match self.fetch() {
                Ok(Some(chunk)) => self.pending = Some((chunk, 0)),
                Ok(None) => {
                    self.finish();
                    return None;
                }
                Err(error) => {
                    self.finish();
                    return Some(Err(error));
                }
            }
        }
    }
}

impl RecordBatchStream for DuckDbStream<'_> {
    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }
}
