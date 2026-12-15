//! Bounded Arrow record batch streams.
//!
//! A query result is a [`RecordBatchStream`]: it knows its [`SchemaRef`] up front
//! and yields [`RecordBatch`]es one at a time, so a consumer never has to hold the
//! whole result.
//! [`QueryOptions::max_batch_rows`] bounds how many rows a single batch may carry.

use std::collections::VecDeque;
use std::num::NonZeroUsize;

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
}

impl QueryOptions {
    /// The default batch bound: 8192 rows, a common Arrow batch size that keeps a
    /// batch small enough to hold in memory and large enough to amortize overhead.
    pub const DEFAULT_MAX_BATCH_ROWS: NonZeroUsize = match NonZeroUsize::new(8192) {
        Some(rows) => rows,
        None => NonZeroUsize::MIN,
    };

    /// Options with the given batch bound.
    pub fn with_max_batch_rows(max_batch_rows: NonZeroUsize) -> Self {
        Self { max_batch_rows }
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
    fn mismatched_batch_schema_is_rejected() {
        let other = Arc::new(Schema::new(vec![Field::new("id", DataType::Int64, false)]));
        let wrong = RecordBatch::try_new(other, vec![Arc::new(Int64Array::from_iter_values(0..2))])
            .unwrap();
        let result = MemoryStream::new(schema(), vec![wrong], &QueryOptions::default());
        assert!(matches!(result, Err(Error::Query { .. })));
    }
}
