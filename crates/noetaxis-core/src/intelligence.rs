//! The intelligence engine: column profiling and relationship discovery.
//!
//! It is a port of the TypeScript implementation's profiling
//! (`src/engine/duckdb/profile.ts`) and relationship discovery
//! (`src/core/discovery/signals.ts` and `relationships.ts`), written against the
//! [`Connection`](crate::Connection) trait and Arrow only, so it runs on any
//! connector and links no database engine; see ADR 0010.
//!
//! - [`profile`](mod@profile): [`profile()`], [`profile_tables`] and
//!   [`profile_table`] read the row count of each table and, per column, its
//!   kind, null count, null percent, distinct count, minimum, maximum, average
//!   and top values.
//! - [`relationships`]: [`discover_relationships`] infers foreign-key edges
//!   between profiled tables.
//! - [`signals`]: the pure scoring functions discovery uses.
//! - [`kind`]: the [`ColumnKind`] of a column, from its Arrow type.
//! - [`sql`]: the statements both send.
//!
//! # SQL
//!
//! The engine reads tables and columns with
//! [`Connection::discover`](crate::Connection::discover) and sends every
//! statement through [`Connection::execute`](crate::Connection::execute) with
//! the caller's [`QueryOptions`](crate::QueryOptions), so every limit applies to
//! each statement.
//! Every statement is one SELECT in this subset: `COUNT(*)`, `COUNT(column)`,
//! `COUNT(DISTINCT ...)`, `MIN`, `MAX`, `AVG`, `CAST(... AS VARCHAR)`,
//! `CASE WHEN`, `WHERE ... IS NOT NULL`, `GROUP BY`, `ORDER BY`, `LIMIT`,
//! `SELECT DISTINCT` and a `LEFT JOIN` of a derived table.
//! Every identifier is double-quoted with embedded double quotes doubled, and
//! every table is referenced with its schema, as `"main"."users"`.
//!
//! Per table, `SELECT COUNT(*)` gives the row count and the result schema of
//! `SELECT * FROM <table> LIMIT 0` gives the columns and their Arrow types.
//! Per column, one statement gives the null count and the distinct count; then a
//! numeric column gets `MIN`, `MAX` and `AVG`, a date column gets `MIN` and `MAX`
//! cast to `VARCHAR` by the engine, and a boolean, text or other column gets its
//! five most frequent values cast to `VARCHAR`, by count descending and then
//! value ascending.
//! Discovery sends one value-overlap statement per candidate pair.
//!
//! # Column kind
//!
//! The kind is a function of the column's Arrow
//! [`DataType`](crate::DataType), never of its declared type text:
//!
//! | Arrow type | Kind |
//! | --- | --- |
//! | integers, `Float16`, `Float32`, `Float64`, `Decimal32` to `Decimal256` | `numeric` |
//! | `Date32`, `Date64`, `Timestamp`, `Time32`, `Time64`, `Duration`, `Interval` | `date` |
//! | `Boolean` | `boolean` |
//! | `Utf8`, `LargeUtf8`, `Utf8View` | `text` |
//! | anything else | `other` |
//!
//! # Arithmetic
//!
//! Ratios are computed here in the order of the TypeScript implementation:
//! `null_percent` is `(null_count / row_count) * 100`, and 0 for an empty table;
//! the value overlap is `matched / distinct`, and 0 when the foreign column has
//! no non-null value.
//! The confidence is `0.55 * value_overlap + 0.25 * name_similarity +
//! 0.1 * type_match + 0.1 * cardinality_shape`, added left to right, times 100,
//! rounded half away from zero ([`f64::round`]); for these non-negative values
//! that equals JavaScript's `Math.round`.
//!
//! # Errors
//!
//! Every error of `discover`, of `execute` and of every batch of a result stream
//! is returned unchanged, so [`Error::Timeout`](crate::Error::Timeout),
//! [`Error::RowLimit`](crate::Error::RowLimit),
//! [`Error::Cancelled`](crate::Error::Cancelled) and
//! [`Error::Query`](crate::Error::Query) reach the caller as the connector
//! reported them.
//! No statistic or overlap is ever replaced by zero or `None` because a
//! statement failed, unlike in the TypeScript implementation.
//! A result value of an Arrow type that cannot be read as the expected kind of
//! value is [`Error::Conversion`](crate::Error::Conversion).

pub mod kind;
pub mod profile;
pub mod relationships;
pub mod signals;
pub mod sql;

pub use kind::ColumnKind;
pub use profile::{
    ColumnProfile, Scalar, TableProfile, TopValue, profile, profile_table, profile_tables,
};
pub use relationships::{
    CONFIDENCE_FLOOR, Cardinality, Endpoint, Relationship, discover_relationships, relationship_key,
};
pub use signals::Signals;

/// An engine-free connection that answers the statements of a test from a table
/// of exact statement texts, and fails a chosen statement on request.
#[cfg(test)]
mod stub {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::Duration;

    use arrow_array::{ArrayRef, Int64Array, RecordBatch, StringArray};
    use arrow_schema::SchemaRef;

    use crate::capability::{Capabilities, Capability};
    use crate::connector::{CancelHandle, Connection};
    use crate::error::{Error, Result};
    use crate::ident::{SchemaId, SourceId};
    use crate::metadata::{ColumnMetadata, SchemaMetadata, SourceMetadata, TableMetadata};
    use crate::stream::{MemoryStream, QueryOptions, RecordBatchStream};

    /// Where a statement fails.
    #[derive(Debug, Clone, Copy)]
    pub(super) enum FailAt {
        /// `execute` itself returns the error.
        Execute,
        /// `execute` succeeds and the stream yields its rows, then the error.
        Stream,
    }

    /// The error a statement fails with.
    #[derive(Debug, Clone, Copy)]
    pub(super) enum FailWith {
        Timeout,
        Cancelled,
        RowLimit,
    }

    /// A failure of one statement.
    #[derive(Debug, Clone, Copy)]
    pub(super) struct Failure {
        at: FailAt,
        with: FailWith,
    }

    impl Failure {
        /// Every combination of where and how a statement fails.
        pub(super) const ALL: [Self; 6] = [
            Self::new(FailAt::Execute, FailWith::Timeout),
            Self::new(FailAt::Execute, FailWith::Cancelled),
            Self::new(FailAt::Execute, FailWith::RowLimit),
            Self::new(FailAt::Stream, FailWith::Timeout),
            Self::new(FailAt::Stream, FailWith::Cancelled),
            Self::new(FailAt::Stream, FailWith::RowLimit),
        ];

        const fn new(at: FailAt, with: FailWith) -> Self {
            Self { at, with }
        }

        fn error(self) -> Error {
            match self.with {
                FailWith::Timeout => Error::Timeout {
                    timeout: Duration::from_millis(250),
                },
                FailWith::Cancelled => Error::Cancelled,
                FailWith::RowLimit => Error::RowLimit { max_rows: 3 },
            }
        }

        /// Whether `error` is exactly the error this failure raises.
        pub(super) fn produced(self, error: &Error) -> bool {
            match self.with {
                FailWith::Timeout => matches!(
                    error,
                    Error::Timeout { timeout } if *timeout == Duration::from_millis(250)
                ),
                FailWith::Cancelled => matches!(error, Error::Cancelled),
                FailWith::RowLimit => matches!(error, Error::RowLimit { max_rows: 3 }),
            }
        }
    }

    pub(super) struct StubConnection {
        tables: Vec<TableMetadata>,
        answers: HashMap<String, RecordBatch>,
        failing: Option<(String, Failure)>,
        executed: Vec<String>,
        options_seen: Vec<QueryOptions>,
    }

    impl StubConnection {
        /// A connection whose source has `tables` in the schema `main` and
        /// answers no statement yet.
        pub(super) fn new(tables: Vec<TableMetadata>) -> Self {
            Self {
                tables,
                answers: HashMap::new(),
                failing: None,
                executed: Vec::new(),
                options_seen: Vec::new(),
            }
        }

        /// This connection with `tables` as the discovered tables.
        pub(super) fn with_tables(mut self, tables: Vec<TableMetadata>) -> Self {
            self.tables = tables;
            self
        }

        /// This connection answering `sql` with `batch`, replacing an earlier
        /// answer.
        pub(super) fn answer(mut self, sql: String, batch: RecordBatch) -> Self {
            self.answers.insert(sql, batch);
            self
        }

        /// This connection failing `sql` with `failure`.
        pub(super) fn failing(mut self, sql: &str, failure: Failure) -> Self {
            self.failing = Some((sql.to_string(), failure));
            self
        }

        /// Every statement executed so far, in order.
        pub(super) fn executed(&self) -> Vec<String> {
            self.executed.clone()
        }

        /// The options of every statement executed so far, in order.
        pub(super) fn options_seen(&self) -> &[QueryOptions] {
            &self.options_seen
        }
    }

    /// A stream that yields its batch and then an error.
    struct FailingStream {
        schema: SchemaRef,
        batch: Option<RecordBatch>,
        error: Option<Error>,
    }

    impl Iterator for FailingStream {
        type Item = Result<RecordBatch>;

        fn next(&mut self) -> Option<Self::Item> {
            match self.batch.take() {
                Some(batch) => Some(Ok(batch)),
                None => self.error.take().map(Err),
            }
        }
    }

    impl RecordBatchStream for FailingStream {
        fn schema(&self) -> SchemaRef {
            self.schema.clone()
        }
    }

    impl Connection for StubConnection {
        fn capabilities(&self) -> Capabilities {
            Capabilities::supporting(&[
                Capability::MetadataDiscovery,
                Capability::QueryExecution,
                Capability::ResultStreaming,
            ])
        }

        fn discover(&self) -> Result<SourceMetadata> {
            let source = SourceId::new("files");
            Ok(SourceMetadata {
                source: source.clone(),
                schemas: vec![SchemaMetadata {
                    id: SchemaId::new(source, "main"),
                    tables: self.tables.clone(),
                }],
            })
        }

        fn execute(
            &mut self,
            sql: &str,
            options: &QueryOptions,
        ) -> Result<Box<dyn RecordBatchStream + '_>> {
            self.executed.push(sql.to_string());
            self.options_seen.push(*options);
            let failure = self
                .failing
                .as_ref()
                .filter(|(failing, _)| failing == sql)
                .map(|(_, failure)| *failure);
            if let Some(
                failure @ Failure {
                    at: FailAt::Execute,
                    ..
                },
            ) = failure
            {
                return Err(failure.error());
            }
            let Some(batch) = self.answers.get(sql).cloned() else {
                return Err(Error::Query {
                    message: format!("unexpected statement: {sql}"),
                    source: None,
                });
            };
            match failure {
                Some(failure) => Ok(Box::new(FailingStream {
                    schema: batch.schema(),
                    batch: Some(batch),
                    error: Some(failure.error()),
                })),
                None => Ok(Box::new(MemoryStream::new(
                    batch.schema(),
                    vec![batch],
                    options,
                )?)),
            }
        }

        fn cancel_handle(&self) -> Result<CancelHandle> {
            Ok(CancelHandle::new(|| {}))
        }
    }

    /// The metadata of the table `name` in `files`.`main` with the given columns
    /// and declared types.
    pub(super) fn metadata(name: &str, columns: &[(&str, &str)]) -> TableMetadata {
        TableMetadata {
            id: SchemaId::new(SourceId::new("files"), "main").table(name),
            columns: columns
                .iter()
                .enumerate()
                .map(|(ordinal, (name, declared_type))| ColumnMetadata {
                    name: (*name).to_string(),
                    declared_type: Some((*declared_type).to_string()),
                    nullable: true,
                    ordinal,
                })
                .collect(),
            constraints: Vec::new(),
        }
    }

    /// A batch of the named columns.
    pub(super) fn batch(columns: Vec<(&str, ArrayRef)>) -> RecordBatch {
        RecordBatch::try_from_iter(columns).unwrap()
    }

    /// A batch with no rows and the given schema.
    pub(super) fn empty(schema: SchemaRef) -> RecordBatch {
        RecordBatch::new_empty(schema)
    }

    pub(super) fn int64(values: &[i64]) -> ArrayRef {
        Arc::new(Int64Array::from(values.to_vec()))
    }

    pub(super) fn utf8(values: &[&str]) -> ArrayRef {
        Arc::new(StringArray::from(values.to_vec()))
    }
}
