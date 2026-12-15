//! The lazily fetched record batch stream of a DuckDB query.
//!
//! The rules this code follows are documented on the [`duckdb`](super) module.

use ::duckdb::Statement;
use arrow_array::{Array, RecordBatch};
use arrow_schema::SchemaRef;

use crate::error::{Error, Result};
use crate::stream::{QueryOptions, RecordBatchStream};

/// Maps a failure of DuckDB to the core error.
///
/// Every engine failure is [`Error::Query`] with DuckDB's own message, including
/// the permission errors the contained session raises; see the module
/// documentation.
pub(super) fn query_error(error: ::duckdb::Error) -> Error {
    Error::Query {
        message: error.to_string(),
        source: Some(Box::new(error)),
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
    /// Set once DuckDB reported the end of the result or any error occurred, so
    /// the statement is never fetched from again.
    finished: bool,
}

impl<'conn> DuckDbStream<'conn> {
    /// Starts the streaming execution of `statement` and reads its schema.
    ///
    /// No chunk is fetched yet: the first one is fetched by the first call to
    /// `next`.
    pub(super) fn start(mut statement: Statement<'conn>, options: &QueryOptions) -> Result<Self> {
        let schema = statement
            .stream_arrow([])
            .map_err(query_error)?
            .get_schema();
        Ok(Self {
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
            let Some(chunk) = self.statement.step().map_err(query_error)? else {
                return Ok(None);
            };
            if chunk.is_empty() {
                continue;
            }
            // The chunk's struct fields are the result columns; rebuilding the batch
            // on the stream's schema gives every batch exactly that schema.
            let columns = RecordBatch::from(&chunk).columns().to_vec();
            return RecordBatch::try_new(self.schema.clone(), columns)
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
