//! The statements the intelligence engine sends, and the reading of their results.
//!
//! Every builder returns one single SELECT statement in the SQL subset documented
//! on the [`intelligence`](super) module, with every identifier quoted by
//! [`quote_ident`] and every table referenced with its schema by [`table_ref`].

use arrow_array::cast::AsArray;
use arrow_array::types::{
    Decimal32Type, Decimal64Type, Decimal128Type, Decimal256Type, Float16Type, Float32Type,
    Float64Type, Int8Type, Int16Type, Int32Type, Int64Type, UInt8Type, UInt16Type, UInt32Type,
    UInt64Type,
};
use arrow_array::{Array, RecordBatch};
use arrow_schema::{DataType, SchemaRef};

use super::profile::Scalar;
use crate::connector::Connection;
use crate::error::{Error, Result};
use crate::ident::TableId;
use crate::stream::QueryOptions;

/// The most top values profiling reads for one column.
pub const TOP_VALUES_LIMIT: usize = 5;

/// `identifier` in double quotes, with every embedded double quote doubled.
pub fn quote_ident(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

/// The schema-qualified, quoted reference to `table`, such as `"main"."users"`.
pub fn table_ref(table: &TableId) -> String {
    format!(
        "{}.{}",
        quote_ident(table.schema().name()),
        quote_ident(table.name())
    )
}

/// The number of rows of `table`, as the single column `row_count`.
pub fn row_count(table: &TableId) -> String {
    format!("SELECT COUNT(*) AS row_count FROM {}", table_ref(table))
}

/// No rows of `table`, whose result schema gives the columns and their Arrow
/// types.
pub fn columns(table: &TableId) -> String {
    format!("SELECT * FROM {} LIMIT 0", table_ref(table))
}

/// The null count and the distinct count of `column`, as `null_count` and
/// `distinct_count`.
pub fn null_and_distinct_counts(table: &TableId, column: &str) -> String {
    let column = quote_ident(column);
    format!(
        "SELECT COUNT(*) - COUNT({column}) AS null_count, \
         COUNT(DISTINCT {column}) AS distinct_count FROM {}",
        table_ref(table)
    )
}

/// The minimum, maximum and average of a numeric `column`, as `min_value`,
/// `max_value` and `avg_value`.
pub fn numeric_stats(table: &TableId, column: &str) -> String {
    let column = quote_ident(column);
    format!(
        "SELECT MIN({column}) AS min_value, MAX({column}) AS max_value, \
         AVG({column}) AS avg_value FROM {} WHERE {column} IS NOT NULL",
        table_ref(table)
    )
}

/// The minimum and maximum of a date `column`, each cast to `VARCHAR` by the
/// engine, as `min_value` and `max_value`.
pub fn date_stats(table: &TableId, column: &str) -> String {
    let column = quote_ident(column);
    format!(
        "SELECT CAST(MIN({column}) AS VARCHAR) AS min_value, \
         CAST(MAX({column}) AS VARCHAR) AS max_value FROM {} WHERE {column} IS NOT NULL",
        table_ref(table)
    )
}

/// The most frequent non-null values of `column` cast to `VARCHAR`, as `value`
/// and `value_count`, by count descending and then value ascending, at most
/// [`TOP_VALUES_LIMIT`] of them.
pub fn top_values(table: &TableId, column: &str) -> String {
    let column = quote_ident(column);
    format!(
        "SELECT CAST({column} AS VARCHAR) AS value, COUNT(*) AS value_count FROM {} \
         WHERE {column} IS NOT NULL GROUP BY 1 ORDER BY value_count DESC, value ASC \
         LIMIT {TOP_VALUES_LIMIT}",
        table_ref(table)
    )
}

/// The distinct non-null values of `foreign_column`, as `distinct_fk`, and how
/// many of them are values of `key_column`, as `matched_fk`, with both sides
/// cast to `VARCHAR` so numeric and text keys still match.
pub fn overlap(
    foreign_table: &TableId,
    foreign_column: &str,
    key_table: &TableId,
    key_column: &str,
) -> String {
    let foreign_column = quote_ident(foreign_column);
    let key_column = quote_ident(key_column);
    format!(
        "SELECT COUNT(DISTINCT CAST(f.{foreign_column} AS VARCHAR)) AS distinct_fk, \
         COUNT(DISTINCT CASE WHEN k.key IS NOT NULL THEN CAST(f.{foreign_column} AS VARCHAR) END) \
         AS matched_fk \
         FROM {} f \
         LEFT JOIN (SELECT DISTINCT CAST({key_column} AS VARCHAR) AS key FROM {}) k \
         ON CAST(f.{foreign_column} AS VARCHAR) = k.key \
         WHERE f.{foreign_column} IS NOT NULL",
        table_ref(foreign_table),
        table_ref(key_table)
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
    fn is_null(&self) -> bool {
        self.array.is_null(self.row)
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
        LargeStringArray, StringArray, StringViewArray, UInt64Array,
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

    #[test]
    fn statements_are_single_selects_of_the_oracle_shape() {
        let users = table("main", "users");
        let payments = table("main", "payments");
        assert_eq!(
            row_count(&users),
            "SELECT COUNT(*) AS row_count FROM \"main\".\"users\""
        );
        assert_eq!(columns(&users), "SELECT * FROM \"main\".\"users\" LIMIT 0");
        assert_eq!(
            null_and_distinct_counts(&users, "id"),
            "SELECT COUNT(*) - COUNT(\"id\") AS null_count, COUNT(DISTINCT \"id\") AS \
             distinct_count FROM \"main\".\"users\""
        );
        assert_eq!(
            numeric_stats(&users, "id"),
            "SELECT MIN(\"id\") AS min_value, MAX(\"id\") AS max_value, AVG(\"id\") AS \
             avg_value FROM \"main\".\"users\" WHERE \"id\" IS NOT NULL"
        );
        assert_eq!(
            date_stats(&users, "signup"),
            "SELECT CAST(MIN(\"signup\") AS VARCHAR) AS min_value, CAST(MAX(\"signup\") AS \
             VARCHAR) AS max_value FROM \"main\".\"users\" WHERE \"signup\" IS NOT NULL"
        );
        assert_eq!(
            top_values(&users, "name"),
            "SELECT CAST(\"name\" AS VARCHAR) AS value, COUNT(*) AS value_count FROM \
             \"main\".\"users\" WHERE \"name\" IS NOT NULL GROUP BY 1 ORDER BY value_count \
             DESC, value ASC LIMIT 5"
        );
        assert_eq!(
            overlap(&payments, "user_id", &users, "id"),
            "SELECT COUNT(DISTINCT CAST(f.\"user_id\" AS VARCHAR)) AS distinct_fk, \
             COUNT(DISTINCT CASE WHEN k.key IS NOT NULL THEN CAST(f.\"user_id\" AS VARCHAR) \
             END) AS matched_fk FROM \"main\".\"payments\" f LEFT JOIN (SELECT DISTINCT \
             CAST(\"id\" AS VARCHAR) AS key FROM \"main\".\"users\") k ON \
             CAST(f.\"user_id\" AS VARCHAR) = k.key WHERE f.\"user_id\" IS NOT NULL"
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
