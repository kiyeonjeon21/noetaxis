//! Bounded Arrow record batch streams.
//!
//! A query result is a [`RecordBatchStream`]: it knows its [`SchemaRef`] up front
//! and yields [`RecordBatch`]es one at a time, so a consumer never has to hold the
//! whole result.
//!
//! [`QueryOptions`] carries three limits:
//!
//! - [`max_batch_rows`](QueryOptions::max_batch_rows) bounds how many rows a single
//!   batch may carry.
//! - [`max_rows`](QueryOptions::max_rows), when set, bounds how many rows the whole
//!   result may yield.
//!   A connector applies it by wrapping its stream in a [`RowLimitStream`], or
//!   applies it itself when it should not read past the limit, as SQLite and
//!   PostgreSQL do, because they convert each value and a row past the limit
//!   could fail the query.
//! - [`statement_timeout`](QueryOptions::statement_timeout), when set, bounds how long
//!   a statement may run.
//!
//! A limit hit is always explicit.
//! A result cut off by the row limit yields exactly `max_rows` rows and then a final
//! `Err(`[`Error::RowLimit`]`)`, never a plain end after dropped rows; a result with
//! at most `max_rows` rows ends cleanly.
//! A statement that runs past its timeout fails with [`Error::Timeout`], which is
//! distinct from [`Error::Cancelled`].

use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::time::Duration;

use arrow_array::RecordBatch;
use arrow_schema::SchemaRef;

use crate::error::{Error, Result};

/// A result set yielded incrementally as Arrow record batches.
///
/// Every batch has the schema returned by [`schema`](Self::schema) and at most
/// [`QueryOptions::max_batch_rows`] rows.
/// An `Err` item ends the stream.
pub trait RecordBatchStream: Iterator<Item = Result<RecordBatch>> {
    /// The schema every batch of this stream has.
    fn schema(&self) -> SchemaRef;
}

/// Limits applied when running a query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueryOptions {
    /// The most rows one record batch may carry.
    ///
    /// Defaults to [`QueryOptions::DEFAULT_MAX_BATCH_ROWS`].
    pub max_batch_rows: NonZeroUsize,

    /// The most rows the whole result may yield, or `None` for no bound.
    ///
    /// A result with more rows yields exactly this many and then ends with
    /// [`Error::RowLimit`]; see [`RowLimitStream`].
    /// Defaults to `None`.
    pub max_rows: Option<NonZeroUsize>,

    /// How long a statement may run before it fails with [`Error::Timeout`], or
    /// `None` for no bound.
    ///
    /// A timeout below 1 ms is treated as 1 ms.
    /// Defaults to `None`.
    pub statement_timeout: Option<Duration>,
}

impl QueryOptions {
    /// The default batch bound: 8192 rows, a common Arrow batch size that keeps a
    /// batch small enough to hold in memory and large enough to amortize overhead.
    pub const DEFAULT_MAX_BATCH_ROWS: NonZeroUsize = match NonZeroUsize::new(8192) {
        Some(rows) => rows,
        None => NonZeroUsize::MIN,
    };

    /// The smallest statement timeout; a shorter one is treated as this one.
    const MIN_STATEMENT_TIMEOUT: Duration = Duration::from_millis(1);

    /// Options with the given batch bound, no row bound and no statement timeout.
    pub fn with_max_batch_rows(max_batch_rows: NonZeroUsize) -> Self {
        Self {
            max_batch_rows,
            max_rows: None,
            statement_timeout: None,
        }
    }

    /// These options with the whole result bounded to `max_rows` rows.
    #[must_use]
    pub fn max_rows(mut self, max_rows: NonZeroUsize) -> Self {
        self.max_rows = Some(max_rows);
        self
    }

    /// These options with statements bounded to run for `timeout`.
    ///
    /// A timeout below 1 ms is treated as 1 ms.
    #[must_use]
    pub fn statement_timeout(mut self, timeout: Duration) -> Self {
        self.statement_timeout = Some(timeout.max(Self::MIN_STATEMENT_TIMEOUT));
        self
    }
}

impl Default for QueryOptions {
    fn default() -> Self {
        Self::with_max_batch_rows(Self::DEFAULT_MAX_BATCH_ROWS)
    }
}

/// A [`RecordBatchStream`] over batches already in memory.
///
/// Input batches are re-sliced so each yielded batch has at most
/// `max_batch_rows` rows; slicing shares the underlying buffers instead of
/// copying them.
/// Empty input batches are skipped.
/// Only [`QueryOptions::max_batch_rows`] applies: a row bound is applied by
/// wrapping the stream in a [`RowLimitStream`], and a statement timeout does not
/// apply to batches already in memory.
#[derive(Debug)]
pub struct MemoryStream {
    schema: SchemaRef,
    pending: VecDeque<RecordBatch>,
    offset: usize,
    max_batch_rows: usize,
}

impl MemoryStream {
    /// A stream over `batches`, each of which must have exactly `schema`.
    ///
    /// Returns [`Error::Query`] when a batch has a different schema.
    pub fn new(
        schema: SchemaRef,
        batches: impl IntoIterator<Item = RecordBatch>,
        options: &QueryOptions,
    ) -> Result<Self> {
        let pending: VecDeque<RecordBatch> = batches.into_iter().collect();
        if let Some(position) = pending.iter().position(|batch| batch.schema() != schema) {
            return Err(Error::Query {
                message: format!("batch {position} does not match the stream schema"),
                source: None,
            });
        }
        Ok(Self {
            schema,
            pending,
            offset: 0,
            max_batch_rows: options.max_batch_rows.get(),
        })
    }
}

impl Iterator for MemoryStream {
    type Item = Result<RecordBatch>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let batch = self.pending.front()?;
            let remaining = batch.num_rows().saturating_sub(self.offset);
            if remaining == 0 {
                self.pending.pop_front();
                self.offset = 0;
                continue;
            }
            let length = remaining.min(self.max_batch_rows);
            let slice = batch.slice(self.offset, length);
            self.offset += length;
            return Some(Ok(slice));
        }
    }
}

impl RecordBatchStream for MemoryStream {
    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }
}

/// A [`RecordBatchStream`] that yields at most `max_rows` rows of an inner stream
/// and signals explicitly when it cut rows off.
///
/// Inner batches pass through unchanged until the bound is reached; the batch that
/// crosses it is sliced so exactly `max_rows` rows are yielded in total.
/// After that, the next call looks ahead in the inner stream until it finds a
/// non-empty batch, an error or the end:
///
/// - more rows (or rows left over from the sliced batch) drop the inner stream,
///   which stops the query on its engine, and yield one final
///   `Err(`[`Error::RowLimit`]`)`;
/// - an inner error is passed through;
/// - the inner end is a clean end, so a result with exactly `max_rows` rows, or
///   fewer, carries no limit signal.
///
/// The stream never holds more than that one look-ahead batch.
pub struct RowLimitStream<S: RecordBatchStream> {
    inner: Option<S>,
    schema: SchemaRef,
    max_rows: NonZeroUsize,
    yielded: usize,
    state: LimitState,
}

/// Where a [`RowLimitStream`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LimitState {
    /// Rows may still come from the inner stream.
    Streaming,
    /// Rows were cut off and the limit signal is still to be yielded.
    LimitHit,
    /// The stream has ended.
    Finished,
}

impl<S: RecordBatchStream> RowLimitStream<S> {
    /// A stream over `inner` that yields at most `max_rows` rows.
    pub fn new(inner: S, max_rows: NonZeroUsize) -> Self {
        Self {
            schema: inner.schema(),
            inner: Some(inner),
            max_rows,
            yielded: 0,
            state: LimitState::Streaming,
        }
    }

    /// Ends the stream and releases the inner stream.
    fn finish(&mut self) {
        self.inner = None;
        self.state = LimitState::Finished;
    }

    /// The limit signal, yielded once after rows were cut off.
    fn limit_hit(&mut self) -> Error {
        self.finish();
        Error::RowLimit {
            max_rows: self.max_rows.get(),
        }
    }
}

impl<S: RecordBatchStream> std::fmt::Debug for RowLimitStream<S> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RowLimitStream")
            .field("max_rows", &self.max_rows)
            .field("yielded", &self.yielded)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl<S: RecordBatchStream> Iterator for RowLimitStream<S> {
    type Item = Result<RecordBatch>;

    fn next(&mut self) -> Option<Self::Item> {
        match self.state {
            LimitState::Finished => None,
            LimitState::LimitHit => Some(Err(self.limit_hit())),
            LimitState::Streaming => {
                let max_rows = self.max_rows.get();
                let inner = self.inner.as_mut()?;
                if self.yielded < max_rows {
                    let next = inner.next();
                    match next {
                        None => {
                            self.finish();
                            None
                        }
                        Some(Err(error)) => {
                            self.finish();
                            Some(Err(error))
                        }
                        Some(Ok(batch)) => {
                            let remaining = max_rows - self.yielded;
                            if batch.num_rows() > remaining {
                                self.inner = None;
                                self.state = LimitState::LimitHit;
                                self.yielded = max_rows;
                                Some(Ok(batch.slice(0, remaining)))
                            } else {
                                self.yielded += batch.num_rows();
                                Some(Ok(batch))
                            }
                        }
                    }
                } else {
                    loop {
                        match inner.next() {
                            None => {
                                self.finish();
                                return None;
                            }
                            Some(Err(error)) => {
                                self.finish();
                                return Some(Err(error));
                            }
                            Some(Ok(batch)) if batch.num_rows() == 0 => {}
                            Some(Ok(_)) => return Some(Err(self.limit_hit())),
                        }
                    }
                }
            }
        }
    }
}

impl<S: RecordBatchStream> RecordBatchStream for RowLimitStream<S> {
    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow_array::{Array, Int64Array, StringArray};
    use arrow_schema::{DataType, Field, Schema};
    use std::sync::Arc;

    fn schema() -> SchemaRef {
        Arc::new(Schema::new(vec![
            Field::new("id", DataType::Int64, false),
            Field::new("Customer ID", DataType::Utf8, true),
        ]))
    }

    fn batch(schema: &SchemaRef, ids: std::ops::Range<i64>) -> RecordBatch {
        let names: Vec<Option<String>> = ids.clone().map(|id| Some(format!("c{id}"))).collect();
        RecordBatch::try_new(
            schema.clone(),
            vec![
                Arc::new(Int64Array::from_iter_values(ids)),
                Arc::new(StringArray::from(names)),
            ],
        )
        .unwrap()
    }

    fn rows(max: usize) -> QueryOptions {
        QueryOptions::with_max_batch_rows(NonZeroUsize::new(max).unwrap())
    }

    #[test]
    fn default_bound_is_documented_value() {
        assert_eq!(QueryOptions::default().max_batch_rows.get(), 8192);
    }

    #[test]
    fn consumer_pulls_bounded_batches_one_at_a_time() {
        let schema = schema();
        let input = vec![
            batch(&schema, 0..5),
            batch(&schema, 5..5),
            batch(&schema, 5..12),
        ];
        let mut stream = MemoryStream::new(schema.clone(), input, &rows(3)).unwrap();

        assert_eq!(stream.schema(), schema);

        let mut sizes = Vec::new();
        let mut ids = Vec::new();
        for next in stream.by_ref() {
            let batch = next.unwrap();
            assert_eq!(batch.schema(), schema);
            assert!(batch.num_rows() <= 3, "batch exceeds the bound");
            sizes.push(batch.num_rows());
            let column = batch
                .column(0)
                .as_any()
                .downcast_ref::<Int64Array>()
                .unwrap();
            ids.extend(column.values().iter().copied());
            assert_eq!(batch.column(1).len(), batch.num_rows());
        }

        assert_eq!(sizes, [3, 2, 3, 3, 1]);
        assert_eq!(ids, (0..12).collect::<Vec<_>>());
        assert!(stream.next().is_none());
    }

    #[test]
    fn stream_is_usable_as_a_trait_object() {
        let schema = schema();
        let stream = MemoryStream::new(schema.clone(), vec![batch(&schema, 0..4)], &rows(10));
        let mut boxed: Box<dyn RecordBatchStream> = Box::new(stream.unwrap());

        assert_eq!(boxed.schema().field(1).name(), "Customer ID");
        assert_eq!(
            boxed.next().map(|b| b.map(|b| b.num_rows()).ok()),
            Some(Some(4))
        );
        assert!(boxed.next().is_none());
    }

    #[test]
    fn empty_input_yields_the_schema_and_no_batches() {
        let schema = schema();
        let mut stream = MemoryStream::new(schema.clone(), Vec::new(), &rows(1)).unwrap();
        assert_eq!(stream.schema(), schema);
        assert!(stream.next().is_none());
    }

    #[test]
    fn defaults_set_no_row_bound_and_no_timeout() {
        let default = QueryOptions::default();
        assert_eq!(default.max_rows, None);
        assert_eq!(default.statement_timeout, None);
        let bounded = rows(5);
        assert_eq!(bounded.max_rows, None);
        assert_eq!(bounded.statement_timeout, None);
    }

    #[test]
    fn setters_chain_and_keep_the_batch_bound() {
        let options = rows(5)
            .max_rows(NonZeroUsize::new(7).unwrap())
            .statement_timeout(Duration::from_millis(250));
        assert_eq!(options.max_batch_rows.get(), 5);
        assert_eq!(options.max_rows.map(NonZeroUsize::get), Some(7));
        assert_eq!(options.statement_timeout, Some(Duration::from_millis(250)));
    }

    #[test]
    fn a_timeout_below_one_millisecond_is_one_millisecond() {
        let zero = QueryOptions::default().statement_timeout(Duration::ZERO);
        assert_eq!(zero.statement_timeout, Some(Duration::from_millis(1)));
        let micros = QueryOptions::default().statement_timeout(Duration::from_micros(400));
        assert_eq!(micros.statement_timeout, Some(Duration::from_millis(1)));
    }

    /// The ids and batch sizes a stream yields before its first error or end,
    /// and that error.
    fn drain(stream: &mut impl RecordBatchStream) -> (Vec<i64>, Vec<usize>, Option<Error>) {
        let mut ids = Vec::new();
        let mut sizes = Vec::new();
        for next in stream.by_ref() {
            match next {
                Ok(batch) => {
                    sizes.push(batch.num_rows());
                    let column = batch
                        .column(0)
                        .as_any()
                        .downcast_ref::<Int64Array>()
                        .unwrap();
                    ids.extend(column.values().iter().copied());
                }
                Err(error) => return (ids, sizes, Some(error)),
            }
        }
        (ids, sizes, None)
    }

    fn limited(
        input: Vec<RecordBatch>,
        max_batch_rows: usize,
        max_rows: usize,
    ) -> RowLimitStream<MemoryStream> {
        let schema = schema();
        let inner = MemoryStream::new(schema, input, &rows(max_batch_rows)).unwrap();
        RowLimitStream::new(inner, NonZeroUsize::new(max_rows).unwrap())
    }

    #[test]
    fn more_rows_than_the_limit_yield_the_limit_then_the_signal() {
        let schema = schema();
        let mut stream = limited(vec![batch(&schema, 0..20)], 3, 7);
        assert_eq!(stream.schema(), schema);

        let (ids, sizes, error) = drain(&mut stream);
        assert_eq!(ids, (0..7).collect::<Vec<_>>());
        assert_eq!(sizes, [3, 3, 1]);
        assert!(sizes.iter().all(|&size| size <= 3));
        assert!(matches!(error, Some(Error::RowLimit { max_rows: 7 })));
        assert!(!matches!(
            error,
            Some(Error::Cancelled | Error::Query { .. })
        ));
        assert!(stream.next().is_none());
        assert!(stream.next().is_none());
        assert_eq!(stream.schema(), schema);
    }

    #[test]
    fn exactly_the_limit_ends_cleanly() {
        let schema = schema();
        let mut stream = limited(vec![batch(&schema, 0..6)], 3, 6);
        let (ids, sizes, error) = drain(&mut stream);
        assert_eq!(ids, (0..6).collect::<Vec<_>>());
        assert_eq!(sizes, [3, 3]);
        assert!(
            error.is_none(),
            "a result of exactly the limit ends cleanly"
        );
        assert!(stream.next().is_none());
    }

    #[test]
    fn fewer_rows_than_the_limit_end_cleanly() {
        let schema = schema();
        let mut stream = limited(vec![batch(&schema, 0..4)], 3, 10);
        let (ids, sizes, error) = drain(&mut stream);
        assert_eq!(ids, (0..4).collect::<Vec<_>>());
        assert_eq!(sizes, [3, 1]);
        assert!(error.is_none());

        let mut empty = limited(Vec::new(), 3, 1);
        assert!(empty.next().is_none());
    }

    #[test]
    fn the_limit_inside_a_batch_slices_it() {
        let schema = schema();
        let mut stream = limited(vec![batch(&schema, 0..2), batch(&schema, 2..9)], 5, 4);
        let (ids, sizes, error) = drain(&mut stream);
        assert_eq!(ids, [0, 1, 2, 3]);
        assert_eq!(sizes, [2, 2]);
        assert!(matches!(error, Some(Error::RowLimit { max_rows: 4 })));
        assert!(stream.next().is_none());
    }

    #[test]
    fn the_limit_at_a_batch_boundary_looks_ahead_past_empty_batches() {
        let schema = schema();
        let mut stream = limited(
            vec![
                batch(&schema, 0..4),
                batch(&schema, 4..4),
                batch(&schema, 4..5),
            ],
            4,
            4,
        );
        let (ids, sizes, error) = drain(&mut stream);
        assert_eq!(ids, [0, 1, 2, 3]);
        assert_eq!(sizes, [4]);
        assert!(matches!(error, Some(Error::RowLimit { max_rows: 4 })));
        assert!(stream.next().is_none());
    }

    /// A stream of prepared items that records when it is dropped.
    struct Scripted {
        schema: SchemaRef,
        items: VecDeque<Result<RecordBatch>>,
        dropped: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Scripted {
        fn new(items: Vec<Result<RecordBatch>>) -> (Self, Arc<std::sync::atomic::AtomicBool>) {
            let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let stream = Self {
                schema: schema(),
                items: items.into(),
                dropped: Arc::clone(&dropped),
            };
            (stream, dropped)
        }
    }

    impl Iterator for Scripted {
        type Item = Result<RecordBatch>;

        fn next(&mut self) -> Option<Self::Item> {
            self.items.pop_front()
        }
    }

    impl RecordBatchStream for Scripted {
        fn schema(&self) -> SchemaRef {
            self.schema.clone()
        }
    }

    impl Drop for Scripted {
        fn drop(&mut self) {
            self.dropped
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn failure() -> Error {
        Error::Query {
            message: "disk I/O error".into(),
            source: None,
        }
    }

    #[test]
    fn an_inner_error_is_passed_through() {
        let schema = schema();
        let (inner, _) = Scripted::new(vec![Ok(batch(&schema, 0..2)), Err(failure())]);
        let mut stream = RowLimitStream::new(inner, NonZeroUsize::new(5).unwrap());
        let (ids, _, error) = drain(&mut stream);
        assert_eq!(ids, [0, 1]);
        assert!(
            matches!(error, Some(Error::Query { ref message, .. }) if message == "disk I/O error")
        );
        assert!(stream.next().is_none());

        let (inner, _) = Scripted::new(vec![Ok(batch(&schema, 0..2)), Err(failure())]);
        let mut stream = RowLimitStream::new(inner, NonZeroUsize::new(2).unwrap());
        let (ids, _, error) = drain(&mut stream);
        assert_eq!(ids, [0, 1]);
        assert!(
            matches!(error, Some(Error::Query { .. })),
            "an error in the look-ahead is passed through, not reported as the limit"
        );
        assert!(stream.next().is_none());
    }

    #[test]
    fn the_inner_stream_is_dropped_when_the_limit_cuts_rows_off() {
        let schema = schema();
        let (inner, dropped) = Scripted::new(vec![
            Ok(batch(&schema, 0..2)),
            Ok(batch(&schema, 2..4)),
            Err(failure()),
        ]);
        let mut stream = RowLimitStream::new(inner, NonZeroUsize::new(2).unwrap());
        assert_eq!(stream.next().unwrap().unwrap().num_rows(), 2);
        assert!(!dropped.load(std::sync::atomic::Ordering::SeqCst));
        assert!(matches!(
            stream.next(),
            Some(Err(Error::RowLimit { max_rows: 2 }))
        ));
        assert!(dropped.load(std::sync::atomic::Ordering::SeqCst));
        assert!(stream.next().is_none());
    }

    #[test]
    fn mismatched_batch_schema_is_rejected() {
        let other = Arc::new(Schema::new(vec![Field::new("id", DataType::Int64, false)]));
        let wrong = RecordBatch::try_new(other, vec![Arc::new(Int64Array::from_iter_values(0..2))])
            .unwrap();
        let result = MemoryStream::new(schema(), vec![wrong], &QueryOptions::default());
        assert!(matches!(result, Err(Error::Query { .. })));
    }
}
