//! The lazily fetched record batch stream of a DuckDB query.
//!
//! The rules this code follows are documented on the [`duckdb`](super) module.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ::duckdb::Statement;
use arrow_array::{Array, RecordBatch};
use arrow_schema::SchemaRef;

use crate::error::{Error, Result};
use crate::stream::{QueryOptions, RecordBatchStream};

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

/// Maps a failure of DuckDB while a query runs to the core error.
///
/// While a cancellation of the query is requested, any engine failure is
/// [`Error::Cancelled`]: the interrupt is what made it fail.
/// Otherwise it is [`query_error`].
pub(super) fn running_error(cancel_requested: &AtomicBool, error: ::duckdb::Error) -> Error {
    if cancel_requested.load(Ordering::SeqCst) {
        Error::Cancelled
    } else {
        query_error(error)
    }
}

/// The rows of one DuckDB statement, fetched one engine chunk at a time and
/// re-sliced to the batch bound.
///
/// It owns the executing statement, so dropping the stream drops the statement
/// and its pending result, which stops the query.
pub(super) struct DuckDbStream<'conn> {
    statement: Statement<'conn>,
    schema: SchemaRef,
    max_batch_rows: usize,
    /// The chunk being sliced, and the offset of its first row not yet yielded.
    pending: Option<(RecordBatch, usize)>,
    /// Set by the connection's cancel handle; once set, no chunk is fetched
    /// any more and an engine failure is [`Error::Cancelled`].
    cancel_requested: Arc<AtomicBool>,
    /// Set once DuckDB reported the end of the result or any error occurred, so
    /// the statement is never fetched from again.
    finished: bool,
}

impl<'conn> DuckDbStream<'conn> {
    /// Starts the streaming execution of `statement` and reads its schema.
    ///
    /// No chunk is fetched yet: the first one is fetched by the first call to
    /// `next`.
    /// `cancel_requested` is the connection's cancellation flag, cleared by
    /// `execute` before the query started.
    pub(super) fn start(
        mut statement: Statement<'conn>,
        options: &QueryOptions,
        cancel_requested: Arc<AtomicBool>,
    ) -> Result<Self> {
        let schema = statement
            .stream_arrow([])
            .map_err(|error| running_error(&cancel_requested, error))?
            .get_schema();
        Ok(Self {
            statement,
            schema,
            max_batch_rows: options.max_batch_rows.get(),
            pending: None,
            cancel_requested,
            finished: false,
        })
    }

    /// The next engine chunk with at least one row, with the stream's schema, or
    /// `None` at the end of the result.
    fn fetch(&mut self) -> Result<Option<RecordBatch>> {
        loop {
            if self.cancel_requested.load(Ordering::SeqCst) {
                return Err(Error::Cancelled);
            }
            let Some(chunk) = self
                .statement
                .step()
                .map_err(|error| running_error(&self.cancel_requested, error))?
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
                    self.finished = true;
                    return None;
                }
                Err(error) => {
                    self.finished = true;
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
