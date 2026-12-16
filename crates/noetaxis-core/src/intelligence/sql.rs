//! The statements the intelligence engine sends, and the reading of their results.
//!
//! Every builder returns one single SELECT statement in the SQL subset documented
//! on the [`intelligence`](super) module, with every identifier quoted by
//! [`quote_ident`] and every table referenced with its schema by [`table_ref`].
//! A statement of a table reads the rows its [`TableScope`] gives: the whole
//! table, or a sample of it written by the dialect as [`Sampling`] describes.

use arrow_array::cast::AsArray;
use arrow_array::types::{
    Decimal32Type, Decimal64Type, Decimal128Type, Decimal256Type, Float16Type, Float32Type,
    Float64Type, Int8Type, Int16Type, Int32Type, Int64Type, UInt8Type, UInt16Type, UInt32Type,
    UInt64Type,
};
use arrow_array::{Array, RecordBatch};
use arrow_schema::{DataType, SchemaRef};

use super::profile::Scalar;
use crate::connector::{Connection, SqlDialect};
use crate::error::{Error, Result};
use crate::ident::TableId;
use crate::metadata::ColumnMetadata;
use crate::stream::QueryOptions;

/// The most top values profiling reads for one column.
pub const TOP_VALUES_LIMIT: usize = 5;

/// The seed of every repeatable sample, so the engine draws the same sample of
/// an unchanged table on every run where it can.
pub const SAMPLE_SEED: u32 = 1;

/// `identifier` in double quotes, with every embedded double quote doubled.
pub fn quote_ident(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

/// `value` as a string literal in single quotes, with every embedded single
/// quote doubled.
fn quote_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// The schema-qualified, quoted reference to `table`, such as `"main"."users"`.
pub fn table_ref(table: &TableId) -> String {
    format!(
        "{}.{}",
        quote_ident(table.schema().name()),
        quote_ident(table.name())
    )
}

/// How a statement reads a sample of at most [`rows`](Self::rows) rows of a
/// table, as [`sampling`] chooses it for a dialect.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Sampling {
    /// PostgreSQL's `TABLESAMPLE BERNOULLI(percent) REPEATABLE(seed)`, which
    /// keeps each row with the probability `percent` / 100, then `LIMIT rows`.
    Bernoulli {
        /// The percentage of rows kept, from 0 to 100.
        percent: f64,
        /// The most rows read.
        rows: u64,
    },
    /// DuckDB's `USING SAMPLE reservoir(rows ROWS) REPEATABLE (seed)`, a
    /// uniform sample of exactly `rows` rows, or every row of a smaller table.
    Reservoir {
        /// The rows of the sample.
        rows: u64,
    },
    /// `LIMIT rows`: the first `rows` rows the engine returns, which is not a
    /// uniform sample.
    Limit {
        /// The most rows read.
        rows: u64,
    },
}

impl Sampling {
    /// The most rows the sample holds.
    pub fn rows(self) -> u64 {
        match self {
            Self::Bernoulli { rows, .. } | Self::Reservoir { rows } | Self::Limit { rows } => rows,
        }
    }

    /// The clause that follows the table reference in the derived table of the
    /// sample.
    fn clause(self) -> String {
        match self {
            Self::Bernoulli { percent, rows } => {
                format!("TABLESAMPLE BERNOULLI({percent}) REPEATABLE({SAMPLE_SEED}) LIMIT {rows}")
            }
            Self::Reservoir { rows } => {
                format!("USING SAMPLE reservoir({rows} ROWS) REPEATABLE ({SAMPLE_SEED})")
            }
            Self::Limit { rows } => format!("LIMIT {rows}"),
        }
    }
}

/// The sampling `dialect` uses to read at most `rows` rows of a table whose
/// row count the engine estimates as `estimate`, read by [`row_estimate`].
///
/// - PostgreSQL samples with [`Sampling::Bernoulli`] when the estimate is a
///   positive number, with the percentage `rows * 100 / estimate`, at most 100,
///   and reads the first rows with [`Sampling::Limit`] otherwise, as for a
///   table never analyzed or a view.
/// - DuckDB samples with [`Sampling::Reservoir`].
/// - SQLite and the generic dialect read the first rows with
///   [`Sampling::Limit`].
pub fn sampling(dialect: SqlDialect, rows: u64, estimate: Option<f64>) -> Sampling {
    match dialect {
        SqlDialect::Postgres => match estimate.filter(|estimate| *estimate > 0.0) {
            Some(estimate) => Sampling::Bernoulli {
                percent: (rows as f64 * 100.0 / estimate).min(100.0),
                rows,
            },
            None => Sampling::Limit { rows },
        },
        SqlDialect::DuckDb => Sampling::Reservoir { rows },
        SqlDialect::Sqlite | SqlDialect::Generic => Sampling::Limit { rows },
    }
}

/// The rows of a table a statement reads: the whole table, or a sample of it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TableScope<'a> {
    /// The table, with its schema.
    pub table: &'a TableId,
    /// How the sample is read, or `None` for the whole table.
    pub sampling: Option<Sampling>,
}

impl<'a> TableScope<'a> {
    /// Every row of `table`.
    pub fn whole(table: &'a TableId) -> Self {
        Self {
            table,
            sampling: None,
        }
    }

    /// The sample of `table` that `sampling` reads.
    pub fn sampled(table: &'a TableId, sampling: Sampling) -> Self {
        Self {
            table,
            sampling: Some(sampling),
        }
    }

    /// The relation a statement reads from: the table reference, such as
    /// `"main"."users"`, or the derived table of the sample, such as
    /// `(SELECT * FROM "main"."users" LIMIT 1000) AS sampled`.
    fn relation(&self) -> String {
        match self.sampling {
            None => table_ref(self.table),
            Some(sampling) => format!("{} AS sampled", self.sample(sampling)),
        }
    }

    /// The relation a statement reads from under the alias `alias`: the table
    /// reference, such as `"main"."users" f`, or the derived table of the
    /// sample, such as `(SELECT * FROM "main"."users" LIMIT 1000) f`.
    fn aliased(&self, alias: &str) -> String {
        match self.sampling {
            None => format!("{} {alias}", table_ref(self.table)),
            Some(sampling) => format!("{} {alias}", self.sample(sampling)),
        }
    }

    /// The parenthesized query of the sample of the table that `sampling`
    /// reads, such as `(SELECT * FROM "main"."users" LIMIT 1000)`.
    fn sample(&self, sampling: Sampling) -> String {
        format!(
            "(SELECT * FROM {} {})",
            table_ref(self.table),
            sampling.clause()
        )
    }
}

impl<'a> From<&'a TableId> for TableScope<'a> {
    /// Every row of `table`.
    fn from(table: &'a TableId) -> Self {
        Self::whole(table)
    }
}

/// `expression` as text in `dialect`.
///
/// SQLite writes a BLOB value as its hexadecimal digits with `hex()` and casts
/// every other value with `CAST(... AS TEXT)`, so no text that is not valid
/// UTF-8 reaches the connector; every other dialect casts with
/// `CAST(... AS VARCHAR)`.
fn as_text(dialect: SqlDialect, expression: &str) -> String {
    match dialect {
        SqlDialect::Sqlite => format!(
            "CASE WHEN typeof({expression}) = 'blob' THEN hex({expression}) \
             ELSE CAST({expression} AS TEXT) END"
        ),
        SqlDialect::Generic | SqlDialect::DuckDb | SqlDialect::Postgres => {
            format!("CAST({expression} AS VARCHAR)")
        }
    }
}

/// The first non-null value of `column` in `scope`, or NULL when it has none,
/// as a scalar subquery named after the column.
fn first_value(scope: TableScope<'_>, column: &str) -> String {
    let quoted = quote_ident(column);
    format!(
        "(SELECT {quoted} FROM {} WHERE {quoted} IS NOT NULL LIMIT 1) AS {quoted}",
        scope.relation()
    )
}

/// The number of rows of `table`, up to `limit`, as the single column
/// `row_count`: the count of a derived table that reads at most `limit` rows,
/// so the statement never reads more.
pub fn bounded_row_count(_dialect: SqlDialect, table: &TableId, limit: u64) -> String {
    format!(
        "SELECT COUNT(*) AS row_count FROM (SELECT 1 AS present FROM {} LIMIT {limit}) AS bounded",
        table_ref(table)
    )
}

/// A statement that reads the engine's estimate of the row count of `table`,
/// as the single column `estimate`, or `None` when `dialect` has no estimate
/// to read.
///
/// PostgreSQL reads `pg_catalog.pg_class.reltuples` of an ordinary table or a
/// materialized view, the relations `TABLESAMPLE` reads; it is -1 for a table
/// that was never analyzed, and the statement returns no row for any other
/// relation, such as a view.
pub fn row_estimate(dialect: SqlDialect, table: &TableId) -> Option<String> {
    match dialect {
        SqlDialect::Postgres => Some(format!(
            "SELECT CAST(c.reltuples AS DOUBLE PRECISION) AS estimate \
             FROM pg_catalog.pg_class c \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = {} AND c.relname = {} AND c.relkind IN ('r', 'm')",
            quote_literal(table.schema().name()),
            quote_literal(table.name())
        )),
        SqlDialect::Generic | SqlDialect::Sqlite | SqlDialect::DuckDb => None,
    }
}

/// The number of rows of `scope`, as the single column `row_count`.
pub fn row_count<'a>(_dialect: SqlDialect, scope: impl Into<TableScope<'a>>) -> String {
    format!(
        "SELECT COUNT(*) AS row_count FROM {}",
        scope.into().relation()
    )
}

/// A statement whose result schema gives the columns of `scope` and their
/// Arrow types, where `listed` are the columns discovery lists for the table.
///
/// SQLite types values rather than columns, so its statement returns one row
/// with the first non-null value of every listed column, and the connector
/// types each column by that value's storage class; every other dialect, and a
/// SQLite table that lists no column, reads no rows of `SELECT *`.
pub fn columns<'a>(
    dialect: SqlDialect,
    scope: impl Into<TableScope<'a>>,
    listed: &[ColumnMetadata],
) -> String {
    let scope = scope.into();
    match dialect {
        SqlDialect::Sqlite if !listed.is_empty() => {
            let values: Vec<String> = listed
                .iter()
                .map(|column| first_value(scope, &column.name))
                .collect();
            format!("SELECT {}", values.join(", "))
        }
        _ => format!("SELECT * FROM {} LIMIT 0", scope.relation()),
    }
}

/// A statement whose result schema gives the Arrow type of `column` alone, as
/// [`columns`] does for every column.
pub fn column_probe<'a>(
    dialect: SqlDialect,
    scope: impl Into<TableScope<'a>>,
    column: &str,
) -> String {
    let scope = scope.into();
    match dialect {
        SqlDialect::Sqlite => format!("SELECT {}", first_value(scope, column)),
        SqlDialect::Generic | SqlDialect::DuckDb | SqlDialect::Postgres => format!(
            "SELECT {} FROM {} LIMIT 0",
            quote_ident(column),
            scope.relation()
        ),
    }
}

/// The null count and the distinct count of `column`, as `null_count` and
/// `distinct_count`.
pub fn null_and_distinct_counts<'a>(
    _dialect: SqlDialect,
    scope: impl Into<TableScope<'a>>,
    column: &str,
) -> String {
    let column = quote_ident(column);
    format!(
        "SELECT COUNT(*) - COUNT({column}) AS null_count, \
         COUNT(DISTINCT {column}) AS distinct_count FROM {}",
        scope.into().relation()
    )
}

/// The minimum, maximum and average of a numeric `column`, as `min_value`,
/// `max_value` and `avg_value`.
///
/// PostgreSQL averages as `numeric`, which arrives as text, so its average is
/// cast to `DOUBLE PRECISION`, and the minimum and maximum of a `decimal` column
/// are cast to text, as the server writes them.
pub fn numeric_stats<'a>(
    dialect: SqlDialect,
    scope: impl Into<TableScope<'a>>,
    column: &str,
    decimal: bool,
) -> String {
    let column = quote_ident(column);
    let table = scope.into().relation();
    match dialect {
        SqlDialect::Postgres => {
            let (min, max) = if decimal {
                (
                    format!("CAST(MIN({column}) AS TEXT)"),
                    format!("CAST(MAX({column}) AS TEXT)"),
                )
            } else {
                (format!("MIN({column})"), format!("MAX({column})"))
            };
            format!(
                "SELECT {min} AS min_value, {max} AS max_value, \
                 CAST(AVG({column}) AS DOUBLE PRECISION) AS avg_value \
                 FROM {table} WHERE {column} IS NOT NULL"
            )
        }
        SqlDialect::Generic | SqlDialect::DuckDb | SqlDialect::Sqlite => format!(
            "SELECT MIN({column}) AS min_value, MAX({column}) AS max_value, \
             AVG({column}) AS avg_value FROM {table} WHERE {column} IS NOT NULL"
        ),
    }
}

/// The minimum and maximum of a date `column`, each cast to text by the
/// engine, as `min_value` and `max_value`.
pub fn date_stats<'a>(
    dialect: SqlDialect,
    scope: impl Into<TableScope<'a>>,
    column: &str,
) -> String {
    let quoted = quote_ident(column);
    let text = |aggregate: &str| match dialect {
        SqlDialect::Sqlite => format!("CAST({aggregate}({quoted}) AS TEXT)"),
        SqlDialect::Generic | SqlDialect::DuckDb | SqlDialect::Postgres => {
            format!("CAST({aggregate}({quoted}) AS VARCHAR)")
        }
    };
    format!(
        "SELECT {} AS min_value, {} AS max_value FROM {} WHERE {quoted} IS NOT NULL",
        text("MIN"),
        text("MAX"),
        scope.into().relation()
    )
}

/// The most frequent non-null values of `column` as text, as `value` and
/// `value_count`, by count descending and then value ascending, at most
/// [`TOP_VALUES_LIMIT`] of them.
///
/// PostgreSQL compares the values with the `"C"` collation, byte by byte as the
/// other engines do, whatever the database's collation is.
pub fn top_values<'a>(
    dialect: SqlDialect,
    scope: impl Into<TableScope<'a>>,
    column: &str,
) -> String {
    let quoted = quote_ident(column);
    let value = match dialect {
        SqlDialect::Postgres => format!("{} COLLATE \"C\"", as_text(dialect, &quoted)),
        SqlDialect::Generic | SqlDialect::DuckDb | SqlDialect::Sqlite => as_text(dialect, &quoted),
    };
    format!(
        "SELECT {value} AS value, COUNT(*) AS value_count FROM {} \
         WHERE {quoted} IS NOT NULL GROUP BY 1 ORDER BY value_count DESC, value ASC \
         LIMIT {TOP_VALUES_LIMIT}",
        scope.into().relation()
    )
}

/// The distinct non-null values of `foreign_column` in `foreign`, as
/// `distinct_fk`, and how many of them are values of `key_column` in `key`, as
/// `matched_fk`, with both sides read as text so numeric and text keys still
/// match.
///
/// Each side reads the rows of its scope: the whole table, or the sample of a
/// table over the row budget.
pub fn overlap<'a, 'b>(
    dialect: SqlDialect,
    foreign: impl Into<TableScope<'a>>,
    foreign_column: &str,
    key: impl Into<TableScope<'b>>,
    key_column: &str,
) -> String {
    let foreign_value = as_text(dialect, &format!("f.{}", quote_ident(foreign_column)));
    let key_value = as_text(dialect, &quote_ident(key_column));
    let foreign_column = quote_ident(foreign_column);
    format!(
        "SELECT COUNT(DISTINCT {foreign_value}) AS distinct_fk, \
         COUNT(DISTINCT CASE WHEN k.key IS NOT NULL THEN {foreign_value} END) \
         AS matched_fk \
         FROM {} \
         LEFT JOIN (SELECT DISTINCT {key_value} AS key FROM {}) k \
         ON {foreign_value} = k.key \
         WHERE f.{foreign_column} IS NOT NULL",
        foreign.into().aliased("f"),
        key.into().relation()
    )
}

/// The whole result of one statement: its schema and its non-empty batches.
pub(super) struct Rows {
    /// The result schema, known even when there are no rows.
    pub(super) schema: SchemaRef,
    batches: Vec<RecordBatch>,
}

impl Rows {
    /// Every row, in result order.
    pub(super) fn iter(&self) -> impl Iterator<Item = Row<'_>> {
        self.batches
            .iter()
            .flat_map(|batch| (0..batch.num_rows()).map(move |row| Row { batch, row }))
    }

    /// The first row of an aggregate statement, which always returns exactly one.
    ///
    /// No row at all is [`Error::Query`] naming `sql`.
    pub(super) fn single(&self, sql: &str) -> Result<Row<'_>> {
        self.iter().next().ok_or_else(|| Error::Query {
            message: format!("the statement returned no row: {sql}"),
            source: None,
        })
    }
}

/// Runs `sql` on `connection` with `options` and reads its whole result.
///
/// Every error of `execute` and of every batch is returned unchanged.
pub(super) fn run(
    connection: &mut (impl Connection + ?Sized),
    sql: &str,
    options: &QueryOptions,
) -> Result<Rows> {
    let stream = connection.execute(sql, options)?;
    let schema = stream.schema();
    let mut batches = Vec::new();
    for batch in stream {
        let batch = batch?;
        if batch.num_rows() > 0 {
            batches.push(batch);
        }
    }
    Ok(Rows { schema, batches })
}

/// One row of a result.
#[derive(Clone, Copy)]
pub(super) struct Row<'a> {
    batch: &'a RecordBatch,
    /// Always below the batch's row count.
    row: usize,
}

impl<'a> Row<'a> {
    /// The value of the result column at `index`.
    ///
    /// A result with fewer columns is [`Error::Query`].
    pub(super) fn cell(&self, index: usize) -> Result<Cell<'a>> {
        let schema = self.batch.schema_ref();
        match (self.batch.columns().get(index), schema.fields().get(index)) {
            (Some(array), Some(field)) => Ok(Cell {
                array: array.as_ref(),
                row: self.row,
                column: field.name(),
            }),
            _ => Err(Error::Query {
                message: format!(
                    "the result has {} columns, but column {} was expected",
                    self.batch.num_columns(),
                    index + 1
                ),
                source: None,
            }),
        }
    }
}

/// One value of a result, read as the kind of value the statement produces.
///
/// A value of an Arrow type that cannot be read as that kind is
/// [`Error::Conversion`] naming the result column.
pub(super) struct Cell<'a> {
    array: &'a dyn Array,
    /// Always below the array's length, because the array is a column of the
    /// row's batch.
    row: usize,
    column: &'a str,
}

impl Cell<'_> {
    /// Whether the value is NULL, including every value of an array of the
    /// Arrow type `Null`, which SQLite gives an aggregate of no rows.
    fn is_null(&self) -> bool {
        self.array.data_type() == &DataType::Null || self.array.is_null(self.row)
    }

    fn mismatch(&self, expected: &str) -> Error {
        Error::conversion(
            self.column,
            format!(
                "expected {expected}, found the Arrow type {}",
                self.array.data_type()
            ),
        )
    }

    /// The value of an integer column, or `None` for any other type.
    fn integer(&self) -> Option<i128> {
        let array = self.array;
        let row = self.row;
        match array.data_type() {
            DataType::Int8 => array
                .as_primitive_opt::<Int8Type>()
                .map(|values| i128::from(values.value(row))),
            DataType::Int16 => array
                .as_primitive_opt::<Int16Type>()
                .map(|values| i128::from(values.value(row))),
            DataType::Int32 => array
                .as_primitive_opt::<Int32Type>()
                .map(|values| i128::from(values.value(row))),
            DataType::Int64 => array
                .as_primitive_opt::<Int64Type>()
                .map(|values| i128::from(values.value(row))),
            DataType::UInt8 => array
                .as_primitive_opt::<UInt8Type>()
                .map(|values| i128::from(values.value(row))),
            DataType::UInt16 => array
                .as_primitive_opt::<UInt16Type>()
                .map(|values| i128::from(values.value(row))),
            DataType::UInt32 => array
                .as_primitive_opt::<UInt32Type>()
                .map(|values| i128::from(values.value(row))),
            DataType::UInt64 => array
                .as_primitive_opt::<UInt64Type>()
                .map(|values| i128::from(values.value(row))),
            _ => None,
        }
    }

    /// The value of a floating-point column, or `None` for any other type.
    fn float(&self) -> Option<f64> {
        let array = self.array;
        let row = self.row;
        match array.data_type() {
            DataType::Float16 => array
                .as_primitive_opt::<Float16Type>()
                .map(|values| values.value(row).to_f64()),
            DataType::Float32 => array
                .as_primitive_opt::<Float32Type>()
                .map(|values| f64::from(values.value(row))),
            DataType::Float64 => array
                .as_primitive_opt::<Float64Type>()
                .map(|values| values.value(row)),
            _ => None,
        }
    }

    /// The value of a decimal column written with its declared scale, such as
    /// `1425.50` for `DECIMAL(10,2)`, or `None` for any other type.
    fn decimal(&self) -> Option<String> {
        let array = self.array;
        let row = self.row;
        match array.data_type() {
            DataType::Decimal32(_, scale) => array
                .as_primitive_opt::<Decimal32Type>()
                .map(|values| format_decimal(&values.value(row).to_string(), *scale)),
            DataType::Decimal64(_, scale) => array
                .as_primitive_opt::<Decimal64Type>()
                .map(|values| format_decimal(&values.value(row).to_string(), *scale)),
            DataType::Decimal128(_, scale) => array
                .as_primitive_opt::<Decimal128Type>()
                .map(|values| format_decimal(&values.value(row).to_string(), *scale)),
            DataType::Decimal256(_, scale) => array
                .as_primitive_opt::<Decimal256Type>()
                .map(|values| format_decimal(&values.value(row).to_string(), *scale)),
            _ => None,
        }
    }

    /// The value of a string column, or `None` for any other type.
    fn string(&self) -> Option<&str> {
        let array = self.array;
        let row = self.row;
        match array.data_type() {
            DataType::Utf8 => array.as_string_opt::<i32>().map(|values| values.value(row)),
            DataType::LargeUtf8 => array.as_string_opt::<i64>().map(|values| values.value(row)),
            DataType::Utf8View => array.as_string_view_opt().map(|values| values.value(row)),
            _ => None,
        }
    }

    /// A count: a non-null, non-negative integer.
    pub(super) fn count(&self) -> Result<u64> {
        if self.is_null() {
            return Err(Error::conversion(
                self.column,
                "expected a count, found NULL",
            ));
        }
        self.integer()
            .and_then(|value| u64::try_from(value).ok())
            .ok_or_else(|| self.mismatch("a non-negative integer count"))
    }

    /// A number, such as an average: `None` for NULL and for a value that is not
    /// finite.
    pub(super) fn number(&self) -> Result<Option<f64>> {
        if self.is_null() {
            return Ok(None);
        }
        let value = if let Some(value) = self.float() {
            value
        } else if let Some(value) = self.integer() {
            value as f64
        } else if let Some(text) = self.decimal() {
            text.parse::<f64>()
                .map_err(|_| self.mismatch("a decimal number"))?
        } else {
            return Err(self.mismatch("a number"));
        };
        Ok(value.is_finite().then_some(value))
    }

    /// A minimum or maximum: an integer, a finite floating-point number, or text
    /// for a decimal, a string and a floating-point value that is not finite;
    /// `None` for NULL.
    pub(super) fn scalar(&self) -> Result<Option<Scalar>> {
        if self.is_null() {
            return Ok(None);
        }
        if let Some(value) = self.integer() {
            return Ok(Some(Scalar::Integer(value)));
        }
        if let Some(value) = self.float() {
            return Ok(Some(if value.is_finite() {
                Scalar::Float(value)
            } else {
                Scalar::Text(non_finite_text(value).to_string())
            }));
        }
        if let Some(text) = self.decimal() {
            return Ok(Some(Scalar::Text(text)));
        }
        if let Some(text) = self.string() {
            return Ok(Some(Scalar::Text(text.to_string())));
        }
        Err(self.mismatch("an integer, a floating-point number, a decimal or a string"))
    }

    /// A string, or `None` for NULL.
    pub(super) fn text(&self) -> Result<Option<String>> {
        if self.is_null() {
            return Ok(None);
        }
        self.string()
            .map(|text| Some(text.to_string()))
            .ok_or_else(|| self.mismatch("a string"))
    }
}

/// The text of a floating-point value that is not finite, as JavaScript writes it.
fn non_finite_text(value: f64) -> &'static str {
    if value.is_nan() {
        "NaN"
    } else if value.is_sign_negative() {
        "-Infinity"
    } else {
        "Infinity"
    }
}

/// The decimal whose unscaled value has the decimal `digits` (with an optional
/// leading `-`), written with exactly `scale` digits after the point.
///
/// A negative scale appends zeros instead.
fn format_decimal(digits: &str, scale: i8) -> String {
    let (sign, magnitude) = match digits.strip_prefix('-') {
        Some(magnitude) => ("-", magnitude),
        None => ("", digits),
    };
    let Ok(scale) = usize::try_from(scale) else {
        if magnitude == "0" {
            return "0".to_string();
        }
        let zeros = "0".repeat(usize::from(scale.unsigned_abs()));
        return format!("{sign}{magnitude}{zeros}");
    };
    if scale == 0 {
        return format!("{sign}{magnitude}");
    }
    let padded = if magnitude.len() <= scale {
        format!("{}{magnitude}", "0".repeat(scale + 1 - magnitude.len()))
    } else {
        magnitude.to_string()
    };
    match padded.split_at_checked(padded.len() - scale) {
        Some((whole, fraction)) => format!("{sign}{whole}.{fraction}"),
        None => format!("{sign}{padded}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ident::{SchemaId, SourceId};
    use arrow_array::{
        ArrayRef, BinaryArray, Decimal128Array, Float32Array, Float64Array, Int32Array, Int64Array,
        LargeStringArray, NullArray, StringArray, StringViewArray, UInt64Array,
    };
    use std::sync::Arc;

    fn table(schema: &str, name: &str) -> TableId {
        SchemaId::new(SourceId::new("files"), schema).table(name)
    }

    #[test]
    fn identifiers_are_quoted_with_embedded_quotes_doubled() {
        assert_eq!(quote_ident("users"), "\"users\"");
        assert_eq!(quote_ident("Customer ID"), "\"Customer ID\"");
        assert_eq!(quote_ident("a\"b"), "\"a\"\"b\"");
        assert_eq!(quote_ident("\"\""), "\"\"\"\"\"\"");
        assert_eq!(quote_ident(""), "\"\"");
        assert_eq!(
            table_ref(&table("main", "Order \"Items\"")),
            "\"main\".\"Order \"\"Items\"\"\""
        );
    }

    /// The columns `id` and `name`, as discovery lists them.
    fn listed() -> Vec<ColumnMetadata> {
        ["id", "name"]
            .into_iter()
            .enumerate()
            .map(|(ordinal, name)| ColumnMetadata {
                name: name.to_string(),
                declared_type: None,
                nullable: true,
                ordinal,
            })
            .collect()
    }

    #[test]
    fn generic_and_duckdb_statements_are_single_selects_of_the_oracle_shape() {
        let users = table("main", "users");
        let payments = table("main", "payments");
        for dialect in [SqlDialect::Generic, SqlDialect::DuckDb] {
            assert_eq!(
                row_count(dialect, &users),
                "SELECT COUNT(*) AS row_count FROM \"main\".\"users\""
            );
            assert_eq!(
                columns(dialect, &users, &listed()),
                "SELECT * FROM \"main\".\"users\" LIMIT 0"
            );
            assert_eq!(
                column_probe(dialect, &users, "name"),
                "SELECT \"name\" FROM \"main\".\"users\" LIMIT 0"
            );
            assert_eq!(
                null_and_distinct_counts(dialect, &users, "id"),
                "SELECT COUNT(*) - COUNT(\"id\") AS null_count, COUNT(DISTINCT \"id\") AS \
                 distinct_count FROM \"main\".\"users\""
            );
            for decimal in [false, true] {
                assert_eq!(
                    numeric_stats(dialect, &users, "id", decimal),
                    "SELECT MIN(\"id\") AS min_value, MAX(\"id\") AS max_value, AVG(\"id\") AS \
                     avg_value FROM \"main\".\"users\" WHERE \"id\" IS NOT NULL"
                );
            }
            assert_eq!(
                date_stats(dialect, &users, "signup"),
                "SELECT CAST(MIN(\"signup\") AS VARCHAR) AS min_value, CAST(MAX(\"signup\") AS \
                 VARCHAR) AS max_value FROM \"main\".\"users\" WHERE \"signup\" IS NOT NULL"
            );
            assert_eq!(
                top_values(dialect, &users, "name"),
                "SELECT CAST(\"name\" AS VARCHAR) AS value, COUNT(*) AS value_count FROM \
                 \"main\".\"users\" WHERE \"name\" IS NOT NULL GROUP BY 1 ORDER BY value_count \
                 DESC, value ASC LIMIT 5"
            );
            assert_eq!(
                overlap(dialect, &payments, "user_id", &users, "id"),
                "SELECT COUNT(DISTINCT CAST(f.\"user_id\" AS VARCHAR)) AS distinct_fk, \
                 COUNT(DISTINCT CASE WHEN k.key IS NOT NULL THEN CAST(f.\"user_id\" AS VARCHAR) \
                 END) AS matched_fk FROM \"main\".\"payments\" f LEFT JOIN (SELECT DISTINCT \
                 CAST(\"id\" AS VARCHAR) AS key FROM \"main\".\"users\") k ON \
                 CAST(f.\"user_id\" AS VARCHAR) = k.key WHERE f.\"user_id\" IS NOT NULL"
            );
        }
    }

    #[test]
    fn postgres_statements_average_as_double_and_order_text_byte_wise() {
        let dialect = SqlDialect::Postgres;
        let users = table("shop", "users");
        assert_eq!(
            columns(dialect, &users, &listed()),
            "SELECT * FROM \"shop\".\"users\" LIMIT 0"
        );
        assert_eq!(
            numeric_stats(dialect, &users, "id", false),
            "SELECT MIN(\"id\") AS min_value, MAX(\"id\") AS max_value, \
             CAST(AVG(\"id\") AS DOUBLE PRECISION) AS avg_value FROM \"shop\".\"users\" \
             WHERE \"id\" IS NOT NULL"
        );
        assert_eq!(
            numeric_stats(dialect, &users, "price", true),
            "SELECT CAST(MIN(\"price\") AS TEXT) AS min_value, CAST(MAX(\"price\") AS TEXT) AS \
             max_value, CAST(AVG(\"price\") AS DOUBLE PRECISION) AS avg_value FROM \
             \"shop\".\"users\" WHERE \"price\" IS NOT NULL"
        );
        assert_eq!(
            top_values(dialect, &users, "name"),
            "SELECT CAST(\"name\" AS VARCHAR) COLLATE \"C\" AS value, COUNT(*) AS value_count \
             FROM \"shop\".\"users\" WHERE \"name\" IS NOT NULL GROUP BY 1 ORDER BY \
             value_count DESC, value ASC LIMIT 5"
        );
        // The statements every dialect shares.
        assert_eq!(
            date_stats(dialect, &users, "signup"),
            date_stats(SqlDialect::Generic, &users, "signup")
        );
        assert_eq!(
            null_and_distinct_counts(dialect, &users, "id"),
            null_and_distinct_counts(SqlDialect::Generic, &users, "id")
        );
    }

    #[test]
    fn sqlite_statements_type_columns_by_value_and_write_blobs_in_hex() {
        let dialect = SqlDialect::Sqlite;
        let users = table("main", "users");
        let payments = table("main", "payments");
        assert_eq!(
            columns(dialect, &users, &listed()),
            "SELECT (SELECT \"id\" FROM \"main\".\"users\" WHERE \"id\" IS NOT NULL LIMIT 1) \
             AS \"id\", (SELECT \"name\" FROM \"main\".\"users\" WHERE \"name\" IS NOT NULL \
             LIMIT 1) AS \"name\""
        );
        assert_eq!(
            columns(dialect, &users, &[]),
            "SELECT * FROM \"main\".\"users\" LIMIT 0"
        );
        assert_eq!(
            column_probe(dialect, &users, "name"),
            "SELECT (SELECT \"name\" FROM \"main\".\"users\" WHERE \"name\" IS NOT NULL LIMIT \
             1) AS \"name\""
        );
        assert_eq!(
            date_stats(dialect, &users, "signup"),
            "SELECT CAST(MIN(\"signup\") AS TEXT) AS min_value, CAST(MAX(\"signup\") AS TEXT) \
             AS max_value FROM \"main\".\"users\" WHERE \"signup\" IS NOT NULL"
        );
        assert_eq!(
            top_values(dialect, &users, "name"),
            "SELECT CASE WHEN typeof(\"name\") = 'blob' THEN hex(\"name\") ELSE CAST(\"name\" \
             AS TEXT) END AS value, COUNT(*) AS value_count FROM \"main\".\"users\" WHERE \
             \"name\" IS NOT NULL GROUP BY 1 ORDER BY value_count DESC, value ASC LIMIT 5"
        );
        let foreign = "CASE WHEN typeof(f.\"user_id\") = 'blob' THEN hex(f.\"user_id\") ELSE \
                       CAST(f.\"user_id\" AS TEXT) END";
        assert_eq!(
            overlap(dialect, &payments, "user_id", &users, "id"),
            format!(
                "SELECT COUNT(DISTINCT {foreign}) AS distinct_fk, COUNT(DISTINCT CASE WHEN \
                 k.key IS NOT NULL THEN {foreign} END) AS matched_fk FROM \"main\".\"payments\" \
                 f LEFT JOIN (SELECT DISTINCT CASE WHEN typeof(\"id\") = 'blob' THEN hex(\"id\") \
                 ELSE CAST(\"id\" AS TEXT) END AS key FROM \"main\".\"users\") k ON {foreign} = \
                 k.key WHERE f.\"user_id\" IS NOT NULL"
            )
        );
        assert_eq!(
            numeric_stats(dialect, &users, "id", true),
            numeric_stats(SqlDialect::Generic, &users, "id", true)
        );
    }

    #[test]
    fn the_bounded_row_count_reads_at_most_its_limit() {
        for dialect in [
            SqlDialect::Generic,
            SqlDialect::Sqlite,
            SqlDialect::DuckDb,
            SqlDialect::Postgres,
        ] {
            assert_eq!(
                bounded_row_count(dialect, &table("main", "users"), 1_000_001),
                "SELECT COUNT(*) AS row_count FROM (SELECT 1 AS present FROM \
                 \"main\".\"users\" LIMIT 1000001) AS bounded"
            );
        }
    }

    #[test]
    fn only_postgres_reads_a_row_estimate() {
        assert_eq!(
            row_estimate(SqlDialect::Postgres, &table("it's", "Order\"s")).as_deref(),
            Some(
                "SELECT CAST(c.reltuples AS DOUBLE PRECISION) AS estimate FROM \
                 pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = \
                 c.relnamespace WHERE n.nspname = 'it''s' AND c.relname = 'Order\"s' AND \
                 c.relkind IN ('r', 'm')"
            )
        );
        for dialect in [SqlDialect::Generic, SqlDialect::Sqlite, SqlDialect::DuckDb] {
            assert_eq!(row_estimate(dialect, &table("main", "users")), None);
        }
    }

    #[test]
    fn each_dialect_samples_its_own_way() {
        let postgres = SqlDialect::Postgres;
        assert_eq!(
            sampling(postgres, 4, Some(2500.0)),
            Sampling::Bernoulli {
                percent: 0.16,
                rows: 4
            }
        );
        // An estimate below the budget keeps every row the server samples.
        assert_eq!(
            sampling(postgres, 4, Some(3.0)),
            Sampling::Bernoulli {
                percent: 100.0,
                rows: 4
            }
        );
        // A table never analyzed, an empty one and a view have no estimate.
        for estimate in [Some(-1.0), Some(0.0), None] {
            assert_eq!(sampling(postgres, 4, estimate), Sampling::Limit { rows: 4 });
        }
        assert_eq!(
            sampling(SqlDialect::DuckDb, 4, None),
            Sampling::Reservoir { rows: 4 }
        );
        for dialect in [SqlDialect::Generic, SqlDialect::Sqlite] {
            assert_eq!(
                sampling(dialect, 4, Some(2500.0)),
                Sampling::Limit { rows: 4 }
            );
        }
        for sampling in [
            Sampling::Bernoulli {
                percent: 1.0,
                rows: 4,
            },
            Sampling::Reservoir { rows: 4 },
            Sampling::Limit { rows: 4 },
        ] {
            assert_eq!(sampling.rows(), 4);
        }
    }

    /// Every statement of a sampled scope reads the derived table of the sample
    /// in place of the table, and a whole scope reads the table as before.
    #[test]
    fn a_sampled_scope_reads_the_derived_table_of_the_sample() {
        let users = table("main", "users");
        let whole = TableScope::whole(&users);
        assert_eq!(TableScope::from(&users), whole);
        assert_eq!(
            row_count(SqlDialect::Generic, whole),
            row_count(SqlDialect::Generic, &users)
        );

        for (dialect, sampling, relation) in [
            (
                SqlDialect::Postgres,
                Sampling::Bernoulli {
                    percent: 0.16,
                    rows: 4,
                },
                "(SELECT * FROM \"main\".\"users\" TABLESAMPLE BERNOULLI(0.16) REPEATABLE(1) \
                 LIMIT 4) AS sampled",
            ),
            (
                SqlDialect::Postgres,
                Sampling::Limit { rows: 4 },
                "(SELECT * FROM \"main\".\"users\" LIMIT 4) AS sampled",
            ),
            (
                SqlDialect::DuckDb,
                Sampling::Reservoir { rows: 4 },
                "(SELECT * FROM \"main\".\"users\" USING SAMPLE reservoir(4 ROWS) REPEATABLE \
                 (1)) AS sampled",
            ),
            (
                SqlDialect::Sqlite,
                Sampling::Limit { rows: 4 },
                "(SELECT * FROM \"main\".\"users\" LIMIT 4) AS sampled",
            ),
            (
                SqlDialect::Generic,
                Sampling::Limit { rows: 4 },
                "(SELECT * FROM \"main\".\"users\" LIMIT 4) AS sampled",
            ),
        ] {
            let scope = TableScope::sampled(&users, sampling);
            let statements = [
                row_count(dialect, scope),
                columns(dialect, scope, &listed()),
                column_probe(dialect, scope, "id"),
                null_and_distinct_counts(dialect, scope, "id"),
                numeric_stats(dialect, scope, "id", false),
                date_stats(dialect, scope, "id"),
                top_values(dialect, scope, "id"),
            ];
            for (sampled, whole) in statements.iter().zip([
                row_count(dialect, &users),
                columns(dialect, &users, &listed()),
                column_probe(dialect, &users, "id"),
                null_and_distinct_counts(dialect, &users, "id"),
                numeric_stats(dialect, &users, "id", false),
                date_stats(dialect, &users, "id"),
                top_values(dialect, &users, "id"),
            ]) {
                assert_eq!(
                    *sampled,
                    whole.replace("\"main\".\"users\"", relation),
                    "{dialect:?}"
                );
            }
        }
    }

    /// Each side of an overlap statement reads its own scope: a table over the
    /// budget is read through its sample, under the alias the statement gives
    /// it, and a whole table as before.
    #[test]
    fn each_side_of_an_overlap_reads_its_scope() {
        let users = table("main", "users");
        let payments = table("main", "payments");
        let whole = overlap(SqlDialect::Postgres, &payments, "user_id", &users, "id");
        let foreign_sample = Sampling::Bernoulli {
            percent: 0.16,
            rows: 4,
        };
        let key_sample = Sampling::Limit { rows: 3 };
        assert_eq!(
            overlap(
                SqlDialect::Postgres,
                TableScope::sampled(&payments, foreign_sample),
                "user_id",
                TableScope::sampled(&users, key_sample),
                "id",
            ),
            whole
                .replace(
                    "\"main\".\"payments\" f",
                    "(SELECT * FROM \"main\".\"payments\" TABLESAMPLE BERNOULLI(0.16) \
                     REPEATABLE(1) LIMIT 4) f"
                )
                .replace(
                    "FROM \"main\".\"users\")",
                    "FROM (SELECT * FROM \"main\".\"users\" LIMIT 3) AS sampled)"
                )
        );
        assert_eq!(
            overlap(
                SqlDialect::DuckDb,
                TableScope::sampled(&payments, Sampling::Reservoir { rows: 4 }),
                "user_id",
                &users,
                "id",
            ),
            overlap(SqlDialect::DuckDb, &payments, "user_id", &users, "id").replace(
                "\"main\".\"payments\" f",
                "(SELECT * FROM \"main\".\"payments\" USING SAMPLE reservoir(4 ROWS) \
                 REPEATABLE (1)) f"
            )
        );
    }

    #[test]
    fn decimals_keep_their_declared_scale() {
        assert_eq!(format_decimal("142550", 2), "1425.50");
        assert_eq!(format_decimal("325", 2), "3.25");
        assert_eq!(format_decimal("50", 2), "0.50");
        assert_eq!(format_decimal("5", 3), "0.005");
        assert_eq!(format_decimal("0", 2), "0.00");
        assert_eq!(format_decimal("-325", 2), "-3.25");
        assert_eq!(format_decimal("-5", 2), "-0.05");
        assert_eq!(format_decimal("42", 0), "42");
        assert_eq!(format_decimal("42", -2), "4200");
        assert_eq!(format_decimal("0", -2), "0");
    }

    fn cells(columns: Vec<(&str, ArrayRef)>) -> RecordBatch {
        RecordBatch::try_from_iter(columns).unwrap()
    }

    fn cell(batch: &RecordBatch, index: usize) -> Cell<'_> {
        Row { batch, row: 0 }.cell(index).unwrap()
    }

    #[test]
    fn cells_read_counts_numbers_scalars_and_text() {
        let batch = cells(vec![
            ("i64", Arc::new(Int64Array::from(vec![7])) as ArrayRef),
            ("u64", Arc::new(UInt64Array::from(vec![u64::MAX]))),
            ("f64", Arc::new(Float64Array::from(vec![2.5]))),
            ("f32", Arc::new(Float32Array::from(vec![f32::NAN]))),
            (
                "dec",
                Arc::new(
                    Decimal128Array::from(vec![142_550])
                        .with_precision_and_scale(10, 2)
                        .unwrap(),
                ),
            ),
            ("utf8", Arc::new(StringArray::from(vec!["2025-01-10"]))),
            ("large", Arc::new(LargeStringArray::from(vec!["x"]))),
            ("view", Arc::new(StringViewArray::from(vec!["y"]))),
            ("null", Arc::new(Int32Array::from(vec![None]))),
            ("negative", Arc::new(Int32Array::from(vec![-1]))),
        ]);

        assert_eq!(cell(&batch, 0).count().unwrap(), 7);
        assert_eq!(cell(&batch, 1).count().unwrap(), u64::MAX);
        assert_eq!(cell(&batch, 0).number().unwrap(), Some(7.0));
        assert_eq!(cell(&batch, 2).number().unwrap(), Some(2.5));
        assert_eq!(cell(&batch, 3).number().unwrap(), None);
        assert_eq!(cell(&batch, 4).number().unwrap(), Some(1425.5));
        assert_eq!(cell(&batch, 8).number().unwrap(), None);

        assert_eq!(cell(&batch, 0).scalar().unwrap(), Some(Scalar::Integer(7)));
        assert_eq!(cell(&batch, 2).scalar().unwrap(), Some(Scalar::Float(2.5)));
        assert_eq!(
            cell(&batch, 3).scalar().unwrap(),
            Some(Scalar::Text("NaN".into()))
        );
        assert_eq!(
            cell(&batch, 4).scalar().unwrap(),
            Some(Scalar::Text("1425.50".into()))
        );
        assert_eq!(
            cell(&batch, 5).scalar().unwrap(),
            Some(Scalar::Text("2025-01-10".into()))
        );
        assert_eq!(cell(&batch, 8).scalar().unwrap(), None);

        assert_eq!(cell(&batch, 6).text().unwrap(), Some("x".into()));
        assert_eq!(cell(&batch, 7).text().unwrap(), Some("y".into()));
        assert_eq!(cell(&batch, 8).text().unwrap(), None);

        assert!(matches!(
            cell(&batch, 8).count(),
            Err(Error::Conversion { ref column, .. }) if column == "null"
        ));
        assert!(matches!(
            cell(&batch, 9).count(),
            Err(Error::Conversion { ref column, .. }) if column == "negative"
        ));
        assert!(matches!(
            cell(&batch, 2).count(),
            Err(Error::Conversion { .. })
        ));
        assert!(matches!(
            cell(&batch, 0).text(),
            Err(Error::Conversion { .. })
        ));
        assert!(matches!(
            Row {
                batch: &batch,
                row: 0
            }
            .cell(10),
            Err(Error::Query { .. })
        ));
    }

    #[test]
    fn every_value_of_a_null_typed_array_is_null() {
        let batch = cells(vec![("min_value", Arc::new(NullArray::new(1)) as ArrayRef)]);
        assert_eq!(cell(&batch, 0).scalar().unwrap(), None);
        assert_eq!(cell(&batch, 0).number().unwrap(), None);
        assert_eq!(cell(&batch, 0).text().unwrap(), None);
        assert!(matches!(
            cell(&batch, 0).count(),
            Err(Error::Conversion { ref message, .. }) if message.contains("NULL")
        ));
    }

    #[test]
    fn an_unsupported_array_type_is_a_conversion_error() {
        let batch = cells(vec![(
            "min_value",
            Arc::new(BinaryArray::from(vec![b"ab".as_slice()])) as ArrayRef,
        )]);
        for result in [
            cell(&batch, 0).scalar().map(|_| ()),
            cell(&batch, 0).number().map(|_| ()),
            cell(&batch, 0).count().map(|_| ()),
            cell(&batch, 0).text().map(|_| ()),
        ] {
            assert!(
                matches!(
                    result,
                    Err(Error::Conversion { ref column, ref message })
                        if column == "min_value" && message.contains("Binary")
                ),
                "{result:?}"
            );
        }
    }
}
