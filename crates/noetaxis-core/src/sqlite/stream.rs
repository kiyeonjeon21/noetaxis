//! The lazily stepped record batch stream of a SQLite query and the conversion of
//! SQLite values to Arrow arrays.
//!
//! The rules this code follows are documented on the [`sqlite`](super) module.

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use arrow_array::builder::{BinaryBuilder, Float64Builder, Int64Builder, StringBuilder};
use arrow_array::{ArrayRef, NullArray, RecordBatch};
use arrow_schema::{DataType, Field, Schema, SchemaRef};
use rusqlite::types::ValueRef;
use rusqlite::{ErrorCode, Row, Statement};

use crate::error::{Error, Result};
use crate::stream::{QueryOptions, RecordBatchStream};
use crate::watchdog::Watchdog;

/// Maps a failure of SQLite to the core error: an interrupted statement is
/// [`Error::Cancelled`] (a stream with a statement timeout turns it into
/// [`Error::Timeout`] when its watchdog fired, see [`StatementTimer`]), a pragma the connection's authorizer denied is
/// [`Error::ReadOnly`], and every other failure is [`Error::Query`].
pub(super) fn query_error(error: rusqlite::Error) -> Error {
    match error.sqlite_error_code() {
        Some(ErrorCode::OperationInterrupted) => Error::Cancelled,
        // The authorizer denies nothing but pragmas that would change state.
        Some(ErrorCode::AuthorizationForStatementDenied) => Error::read_only(
            "a PRAGMA may only read, so it cannot set a value, and \
             incremental_vacuum, optimize, shrink_memory and wal_checkpoint cannot run",
        ),
        _ => Error::Query {
            message: error.to_string(),
            source: Some(Box::new(error)),
        },
    }
}

/// The largest magnitude up to which every integer is exactly a `f64`: 2^53.
const EXACT_IN_REAL: u64 = 1 << 53;

/// The storage class a column holds once its type is fixed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// The first batch held no non-NULL value, so only NULL is accepted.
    Null,
    Integer,
    Real,
    /// A column declared with a fractional numeric type (`declared_kind`): REAL
    /// values, and INTEGER values a REAL holds exactly.
    Numeric,
    Text,
    Blob,
}

impl Kind {
    fn data_type(self) -> DataType {
        match self {
            Self::Null => DataType::Null,
            Self::Integer => DataType::Int64,
            Self::Real | Self::Numeric => DataType::Float64,
            Self::Text => DataType::Utf8,
            Self::Blob => DataType::Binary,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Null => "NULL",
            Self::Integer => "INTEGER",
            Self::Real | Self::Numeric => "REAL",
            Self::Text => "TEXT",
            Self::Blob => "BLOB",
        }
    }

    /// The storage class of a non-NULL value.
    fn of(value: ValueRef<'_>) -> Option<Self> {
        match value {
            ValueRef::Null => None,
            ValueRef::Integer(_) => Some(Self::Integer),
            ValueRef::Real(_) => Some(Self::Real),
            ValueRef::Text(_) => Some(Self::Text),
            ValueRef::Blob(_) => Some(Self::Blob),
        }
    }
}

/// The kind a result column's declared type fixes before any row is read, if any.
///
/// Only a fractional numeric type fixes one: a type with REAL affinity (its name
/// holds `REAL`, `FLOA` or `DOUB`) or one named `DECIMAL` or `NUMERIC`, such as
/// `DECIMAL(10,2)`.
/// SQLite gives `DECIMAL` and `NUMERIC` NUMERIC affinity, which stores an integral
/// value such as 12.0 as INTEGER, so such a column mixes INTEGER and REAL values.
/// Affinity follows SQLite's rules in their order, so `INT` in a name wins, as
/// in `FLOATING POINT`, and a text or blob type fixes nothing.
/// Other NUMERIC-affinity names, such as `BOOLEAN`, `DATE` or `TIMESTAMP`, fix
/// nothing either, because their values are as often integers or text.
fn declared_kind(declared: &str) -> Option<Kind> {
    let upper = declared.to_ascii_uppercase();
    let has = |part: &str| upper.contains(part);
    if has("INT") || has("CHAR") || has("CLOB") || has("TEXT") || has("BLOB") {
        return None;
    }
    if has("REAL") || has("FLOA") || has("DOUB") {
        return Some(Kind::Numeric);
    }
    let name = upper
        .split(|character: char| character == '(' || character.is_whitespace())
        .find(|word| !word.is_empty());
    matches!(name, Some("DECIMAL" | "NUMERIC")).then_some(Kind::Numeric)
}

/// Collects the values of one column of one batch.
enum Builder {
    /// First batch only: no non-NULL value yet, so the type is still open.
    Open(usize),
    /// Fixed to NULL: counts the rows.
    Null(usize),
    Integer(Int64Builder),
    Real(Float64Builder),
    Numeric(Float64Builder),
    Text(StringBuilder),
    Blob(BinaryBuilder),
}

/// Why a value does not fit its column.
enum Mismatch {
    /// A non-NULL value of another storage class.
    Class { expected: Kind, found: Kind },
    /// An INTEGER in a declared fractional column that a REAL cannot hold exactly.
    Inexact(i64),
    /// TEXT whose bytes are not UTF-8.
    NotUtf8,
}

impl Builder {
    /// A builder for a column whose type is fixed.
    fn fixed(kind: Kind) -> Self {
        match kind {
            Kind::Null => Self::Null(0),
            Kind::Integer => Self::Integer(Int64Builder::new()),
            Kind::Real => Self::Real(Float64Builder::new()),
            Kind::Numeric => Self::Numeric(Float64Builder::new()),
            Kind::Text => Self::Text(StringBuilder::new()),
            Kind::Blob => Self::Blob(BinaryBuilder::new()),
        }
    }

    fn append_nulls(&mut self, count: usize) {
        match self {
            Self::Open(rows) | Self::Null(rows) => *rows += count,
            Self::Integer(builder) => builder.append_nulls(count),
            Self::Real(builder) | Self::Numeric(builder) => builder.append_nulls(count),
            Self::Text(builder) => (0..count).for_each(|_| builder.append_null()),
            Self::Blob(builder) => (0..count).for_each(|_| builder.append_null()),
        }
    }

    /// The column's kind; an open column is NULL.
    fn kind(&self) -> Kind {
        match self {
            Self::Open(_) | Self::Null(_) => Kind::Null,
            Self::Integer(_) => Kind::Integer,
            Self::Real(_) => Kind::Real,
            Self::Numeric(_) => Kind::Numeric,
            Self::Text(_) => Kind::Text,
            Self::Blob(_) => Kind::Blob,
        }
    }

    fn append(&mut self, value: ValueRef<'_>) -> std::result::Result<(), Mismatch> {
        let Some(found) = Kind::of(value) else {
            self.append_nulls(1);
            return Ok(());
        };
        // An open column takes the type of its first non-NULL value, keeping the
        // NULLs seen before it.
        if let Self::Open(nulls) = *self {
            *self = Self::fixed(found);
            self.append_nulls(nulls);
        }
        match (self, value) {
            (Self::Integer(builder), ValueRef::Integer(value)) => builder.append_value(value),
            (Self::Real(builder) | Self::Numeric(builder), ValueRef::Real(value)) => {
                builder.append_value(value);
            }
            (Self::Numeric(builder), ValueRef::Integer(value)) => {
                if value.unsigned_abs() > EXACT_IN_REAL {
                    return Err(Mismatch::Inexact(value));
                }
                // Exact: the magnitude is at most 2^53.
                builder.append_value(value as f64);
            }
            (Self::Text(builder), ValueRef::Text(bytes)) => {
                let text = std::str::from_utf8(bytes).map_err(|_| Mismatch::NotUtf8)?;
                builder.append_value(text);
            }
            (Self::Blob(builder), ValueRef::Blob(bytes)) => builder.append_value(bytes),
            (other, _) => {
                return Err(Mismatch::Class {
                    expected: other.kind(),
                    found,
                });
            }
        }
        Ok(())
    }

    /// The column's kind and its array; an open column becomes NULL.
    fn finish(self) -> (Kind, ArrayRef) {
        let kind = self.kind();
        let array: ArrayRef = match self {
            Self::Open(rows) | Self::Null(rows) => Arc::new(NullArray::new(rows)),
            Self::Integer(mut builder) => Arc::new(builder.finish()),
            Self::Real(mut builder) | Self::Numeric(mut builder) => Arc::new(builder.finish()),
            Self::Text(mut builder) => Arc::new(builder.finish()),
            Self::Blob(mut builder) => Arc::new(builder.finish()),
        };
        (kind, array)
    }
}

/// The type a `CAST` can give a column holding both `a` and `b` without
/// truncating a value: REAL for INTEGER and REAL (exact for integers up to 2^53
/// in magnitude), BLOB when either is BLOB (its bytes need not be UTF-8), and TEXT
/// otherwise.
fn lossless_cast(a: Kind, b: Kind) -> Kind {
    let real = |kind| matches!(kind, Kind::Real | Kind::Numeric);
    match (a, b) {
        (Kind::Integer, other) | (other, Kind::Integer) if real(other) => Kind::Real,
        (Kind::Blob, _) | (_, Kind::Blob) => Kind::Blob,
        _ => Kind::Text,
    }
}

/// `name` as a SQL identifier: double-quoted, with embedded double quotes doubled.
fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The error for a value that does not fit its column, at 1-based result row `row`.
fn conversion_error(column: &str, row: usize, mismatch: Mismatch) -> Error {
    let message = match mismatch {
        Mismatch::Class {
            expected: Kind::Null,
            found,
        } => format!(
            "expected only NULL values because the first batch held no other value, \
             found {} at result row {row}; order the rows so a non-NULL value comes \
             first, for example ORDER BY {} IS NULL",
            found.name(),
            quoted(column),
        ),
        Mismatch::Class { expected, found } => format!(
            "expected {} values, found {} at result row {row}; \
             CAST the column to one type in the query, for example CAST(... AS {})",
            expected.name(),
            found.name(),
            lossless_cast(expected, found).name(),
        ),
        Mismatch::Inexact(value) => format!(
            "found INTEGER {value} at result row {row}, which a REAL cannot hold exactly \
             (beyond 2^53 in magnitude); CAST the column AS TEXT in the query to read it \
             exactly"
        ),
        Mismatch::NotUtf8 => format!(
            "found TEXT that is not valid UTF-8 at result row {row}; \
             CAST the column AS BLOB in the query to read its bytes"
        ),
    };
    Error::conversion(column, message)
}

/// The statement timeout of one stream: the watchdog that interrupts the statement
/// when the timeout expires, and that timeout.
///
/// Dropping it stops and joins the watchdog, so a stream drops it as soon as it is
/// finished, and a finished stream that is kept cannot fire.
pub(super) struct StatementTimer {
    watchdog: Watchdog,
    timeout: Duration,
}

impl StatementTimer {
    /// A timer for a statement whose `watchdog` was armed with `timeout`.
    pub(super) fn new(watchdog: Watchdog, timeout: Duration) -> Self {
        Self { watchdog, timeout }
    }

    fn error(&self) -> Error {
        Error::Timeout {
            timeout: self.timeout,
        }
    }

    /// [`Error::Timeout`] once the timeout expired, so the statement is never
    /// stepped after it.
    fn check(&self) -> Result<()> {
        if self.watchdog.fired() {
            Err(self.error())
        } else {
            Ok(())
        }
    }

    /// An interrupted step is a timeout when the watchdog fired, since it sets its
    /// flag before it interrupts; otherwise it stays [`Error::Cancelled`].
    fn explain(&self, error: Error) -> Error {
        match error {
            Error::Cancelled if self.watchdog.fired() => self.error(),
            error => error,
        }
    }
}

/// Steps the next batch like [`step`], unless the statement timeout of `timer`
/// already expired, and reports an interrupt caused by that timeout as
/// [`Error::Timeout`].
fn timed_step(
    timer: Option<&StatementTimer>,
    statement: &mut Statement<'_>,
    names: &[String],
    builders: Vec<Builder>,
    limit: usize,
    rows_before: usize,
) -> Result<Stepped> {
    let Some(timer) = timer else {
        return step(statement, names, builders, limit, rows_before);
    };
    timer.check()?;
    step(statement, names, builders, limit, rows_before).map_err(|error| timer.explain(error))
}

/// Steps `statement` once more, without reading the row's values, and reports
/// whether the result has another row, unless the statement timeout of `timer`
/// already expired; an interrupt caused by that timeout is [`Error::Timeout`].
///
/// The row limit uses this after its last allowed row, so a row past the limit
/// is never converted and a value in it cannot fail the query.
/// The statement must not be stepped again afterwards: dropping `Rows` here
/// resets it, and SQLite already reset it if the result ended or failed.
fn has_more(timer: Option<&StatementTimer>, statement: &mut Statement<'_>) -> Result<bool> {
    let probe = |statement: &mut Statement<'_>| -> Result<bool> {
        let mut rows = statement.raw_query();
        rows.next().map(|row| row.is_some()).map_err(query_error)
    };
    let Some(timer) = timer else {
        return probe(statement);
    };
    timer.check()?;
    probe(statement).map_err(|error| timer.explain(error))
}

/// One batch stepped from the statement.
struct Stepped {
    builders: Vec<Builder>,
    rows: usize,
    /// Whether SQLite reported the end of the result.
    done: bool,
}

/// Steps at most `limit` rows of `statement` into `builders`.
///
/// `rows_before` counts the rows of earlier batches, for error messages.
fn step(
    statement: &mut Statement<'_>,
    names: &[String],
    mut builders: Vec<Builder>,
    limit: usize,
    rows_before: usize,
) -> Result<Stepped> {
    let mut rows = statement.raw_query();
    let mut count = 0;
    while count < limit {
        // `Rows::next` resets the statement itself when it reports the end or an
        // error; returning early on a conversion error drops `rows`, which resets
        // it too.
        let Some(row) = rows.next().map_err(query_error)? else {
            return Ok(Stepped {
                builders,
                rows: count,
                done: true,
            });
        };
        append_row(row, names, &mut builders, rows_before + count + 1)?;
        count += 1;
    }
    // The batch is full but the result may go on.
    // Dropping `Rows` would reset the statement, so the next batch would restart
    // the query from its first row.
    // Forgetting it keeps the statement positioned on the last row read; `Rows`
    // holds only a reference to the statement, so nothing is leaked, and the
    // statement is finalized when the stream that owns it is dropped.
    std::mem::forget(rows);
    Ok(Stepped {
        builders,
        rows: count,
        done: false,
    })
}

fn append_row(
    row: &Row<'_>,
    names: &[String],
    builders: &mut [Builder],
    number: usize,
) -> Result<()> {
    for (index, (builder, name)) in builders.iter_mut().zip(names).enumerate() {
        let value = row.get_ref(index).map_err(query_error)?;
        builder
            .append(value)
            .map_err(|mismatch| conversion_error(name, number, mismatch))?;
    }
    Ok(())
}

fn batch(schema: &SchemaRef, columns: Vec<ArrayRef>, rows: usize) -> Result<RecordBatch> {
    let options = arrow_array::RecordBatchOptions::new().with_row_count(Some(rows));
    RecordBatch::try_new_with_options(schema.clone(), columns, &options).map_err(|error| {
        Error::Query {
            message: format!("cannot build a record batch: {error}"),
            source: Some(Box::new(error)),
        }
    })
}

/// The rows of one SQLite statement, stepped one batch at a time.
///
/// It owns the prepared statement, so dropping the stream finalizes the
/// statement and stops the query.
/// It also owns the statement timer, if any, which is dropped first, so the
/// watchdog is stopped before the statement is finalized.
///
/// With [`QueryOptions::max_rows`] set, it applies the row limit itself: no batch
/// steps past the limit, and after the last allowed row one more step only
/// checks whether a row follows, without converting it, before the stream ends
/// with [`Error::RowLimit`].
/// A value past the limit therefore never fails the query, and the statement
/// stops after at most one row more than the limit.
pub(super) struct SqliteStream<'conn> {
    /// The statement timeout, until the stream is finished.
    timer: Option<StatementTimer>,
    statement: Statement<'conn>,
    schema: SchemaRef,
    names: Vec<String>,
    kinds: Vec<Kind>,
    max_batch_rows: usize,
    /// The most rows the whole result may yield, if bounded.
    max_rows: Option<NonZeroUsize>,
    /// The first batch, stepped by [`SqliteStream::start`] and yielded first.
    first: Option<RecordBatch>,
    /// Rows stepped so far, for error messages.
    rows_read: usize,
    /// Set once SQLite reported the end of the result or any error occurred.
    /// The statement is never stepped again after that: SQLite reset it, so
    /// stepping would run the query again from the start.
    finished: bool,
}

impl<'conn> SqliteStream<'conn> {
    /// Steps the first batch of `statement` and fixes the schema from it.
    ///
    /// `timer` is the statement timeout, armed before this call; it is checked
    /// before every step and dropped once the stream is finished.
    /// The first batch holds at most [`QueryOptions::max_rows`] rows, so the
    /// schema is fixed from rows the stream yields only.
    pub(super) fn start(
        mut statement: Statement<'conn>,
        options: &QueryOptions,
        timer: Option<StatementTimer>,
    ) -> Result<Self> {
        let names = (0..statement.column_count())
            .map(|index| {
                statement
                    .column_name(index)
                    .map(str::to_string)
                    .map_err(query_error)
            })
            .collect::<Result<Vec<_>>>()?;
        let max_batch_rows = options.max_batch_rows.get();
        let max_rows = options.max_rows;

        // A column whose declared type fixes its kind starts fixed; every other
        // column takes the kind of its first non-NULL value.
        let builders = statement
            .columns()
            .map(|column| {
                column
                    .decl_type()
                    .and_then(declared_kind)
                    .map_or(Builder::Open(0), Builder::fixed)
            })
            .collect();
        let stepped = timed_step(
            timer.as_ref(),
            &mut statement,
            &names,
            builders,
            batch_rows(max_batch_rows, max_rows, 0),
            0,
        )?;

        let (kinds, columns): (Vec<Kind>, Vec<ArrayRef>) =
            stepped.builders.into_iter().map(Builder::finish).unzip();
        let fields: Vec<Field> = names
            .iter()
            .zip(&kinds)
            .map(|(name, kind)| Field::new(name.as_str(), kind.data_type(), true))
            .collect();
        let schema: SchemaRef = Arc::new(Schema::new(fields));
        let first = if stepped.rows == 0 {
            None
        } else {
            Some(batch(&schema, columns, stepped.rows)?)
        };

        Ok(Self {
            timer: if stepped.done { None } else { timer },
            statement,
            schema,
            names,
            kinds,
            max_batch_rows,
            max_rows,
            first,
            rows_read: stepped.rows,
            finished: stepped.done,
        })
    }

    fn next_batch(&mut self) -> Result<Option<RecordBatch>> {
        let builders = self
            .kinds
            .iter()
            .map(|&kind| Builder::fixed(kind))
            .collect();
        let stepped = timed_step(
            self.timer.as_ref(),
            &mut self.statement,
            &self.names,
            builders,
            batch_rows(self.max_batch_rows, self.max_rows, self.rows_read),
            self.rows_read,
        )?;
        self.rows_read += stepped.rows;
        if stepped.done {
            self.finish();
        }
        if stepped.rows == 0 {
            return Ok(None);
        }
        let columns = stepped
            .builders
            .into_iter()
            .map(|builder| builder.finish().1)
            .collect();
        batch(&self.schema, columns, stepped.rows).map(Some)
    }

    /// After the last row the row limit allows: ends the stream cleanly when the
    /// result has no further row, and with [`Error::RowLimit`] when it has one,
    /// which is never converted.
    fn cut_off(&mut self, max_rows: NonZeroUsize) -> Result<Option<RecordBatch>> {
        let more = has_more(self.timer.as_ref(), &mut self.statement)?;
        self.finish();
        if more {
            Err(Error::RowLimit {
                max_rows: max_rows.get(),
            })
        } else {
            Ok(None)
        }
    }

    /// Marks the stream finished and stops its statement timer, so a finished
    /// stream that is kept never fires.
    fn finish(&mut self) {
        self.finished = true;
        self.timer = None;
    }
}

/// How many rows the next batch may step: the batch bound, and never more than
/// the row limit leaves after `rows_read` rows.
fn batch_rows(max_batch_rows: usize, max_rows: Option<NonZeroUsize>, rows_read: usize) -> usize {
    max_rows.map_or(max_batch_rows, |max_rows| {
        max_batch_rows.min(max_rows.get().saturating_sub(rows_read))
    })
}

impl Iterator for SqliteStream<'_> {
    type Item = Result<RecordBatch>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(first) = self.first.take() {
            return Some(Ok(first));
        }
        if self.finished {
            return None;
        }
        let next = match self.max_rows {
            Some(max_rows) if self.rows_read >= max_rows.get() => self.cut_off(max_rows),
            _ => self.next_batch(),
        };
        if next.is_err() {
            self.finish();
        }
        next.transpose()
    }
}

impl RecordBatchStream for SqliteStream<'_> {
    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_fractional_numeric_declared_types_fix_a_kind() {
        for declared in [
            "DECIMAL(10,2)",
            "decimal",
            "NUMERIC",
            "numeric(5, 1)",
            "REAL",
            "DOUBLE PRECISION",
            "FLOAT",
        ] {
            assert_eq!(declared_kind(declared), Some(Kind::Numeric), "{declared}");
        }
        for declared in [
            "",
            "INTEGER",
            "BIGINT",
            // INT wins over FLOA, as in SQLite's affinity rules.
            "FLOATING POINT",
            "TEXT",
            "VARCHAR(20)",
            "BLOB",
            "BOOLEAN",
            "DATE",
            "DATETIME",
            "TIMESTAMP",
            "NUMERICAL",
        ] {
            assert_eq!(declared_kind(declared), None, "{declared}");
        }
    }
}
