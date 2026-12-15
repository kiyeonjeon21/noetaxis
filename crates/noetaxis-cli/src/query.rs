//! Plain-text rendering of query results for `noetaxis query`.
//!
//! The output is a header line followed by one line per row.
//! Fields are separated by a tab.
//! No field ever holds a tab or a line break, so every line has one field per
//! column, whatever the data holds.
//!
//! The header holds the result column names verbatim, so `Customer ID` or a
//! mixed-case alias appears exactly as the query names it.
//! The only exception is a name holding a backslash or a control character:
//! a backslash is shown as `\\`, a tab as `\t`, a newline as `\n`, a carriage
//! return as `\r` and any other control character as `\u{hex}`, such as `\u{1b}`.
//!
//! A cell is rendered by the kind of value it holds, so values that look alike in
//! a table stay distinct:
//!
//! - SQL NULL is a bare `NULL`.
//! - An integer is printed bare, such as `0` or `-7`.
//! - A real is printed with Rust's `{:?}`, so `1.0` keeps its fractional part and
//!   never reads as an integer.
//!   Very large and very small magnitudes take an exponent, such as `1e300` or
//!   `1e-7`, and both forms are SQL literals.
//!   An infinity is `9.0e+999` or `-9.0e+999`, as SQLite's `quote()` writes it,
//!   which SQLite reads back as that infinity.
//!   SQLite has no NaN: it stores one as NULL.
//! - Text is a SQL string literal in single quotes with embedded single quotes
//!   doubled, so the empty string is `''` and the text `NULL` is `'NULL'`.
//!   Control characters, such as a tab, a newline or a carriage return, are taken
//!   out of the literal and written as a call to SQLite's `char()` joined with
//!   `||`, so the cell is still a SQL expression that evaluates to the text:
//!   `a`, a newline and `b` is `'a'||char(10)||'b'`, and a carriage return and a
//!   newline alone are `char(13,10)`.
//! - A blob is a SQL blob literal: `x'`, lowercase hex, then `'`.
//! - A boolean, such as a DuckDB `BOOLEAN`, is a bare `true` or `false`.
//! - A date, such as a DuckDB `DATE` (Arrow `Date32`), is a bare ISO date
//!   `YYYY-MM-DD`, such as `2026-01-03`.
//!   A date outside the years the Arrow conversion can represent is an error
//!   naming the column.
//!
//! A column whose Arrow type is `Null` prints `NULL` in every row.
//! A batch holding any other Arrow type, such as `Int32` or a timestamp, is an
//! error naming the column rather than a guess.

use std::fmt::Write as _;

use noetaxis_core::arrow::array::{
    Array, BinaryArray, BooleanArray, Date32Array, Float64Array, Int64Array, StringArray,
};
use noetaxis_core::{DataType, Error, RecordBatch, Result, Schema};

/// The marker shown for SQL NULL.
pub const NULL: &str = "NULL";

/// The header line: every column name verbatim, tab-separated, ending with a newline.
///
/// A backslash or a control character in a name is escaped; see the module
/// documentation.
pub fn header(schema: &Schema) -> String {
    let names: Vec<String> = schema
        .fields()
        .iter()
        .map(|field| name(field.name()))
        .collect();
    format!("{}\n", names.join("\t"))
}

/// A column name with its backslashes and control characters escaped.
fn name(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '\t' => escaped.push_str("\\t"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            other if other.is_control() => {
                // Writing to a String cannot fail.
                let _ = write!(escaped, "\\u{{{:x}}}", u32::from(other));
            }
            other => escaped.push(other),
        }
    }
    escaped
}

/// Every row of `batch`, one line each, every line ending with a newline.
///
/// Returns [`Error::Conversion`] naming the column when a column has an Arrow
/// type this renderer does not print, or a date it cannot represent.
pub fn rows(batch: &RecordBatch) -> Result<String> {
    let schema = batch.schema();
    let columns = schema
        .fields()
        .iter()
        .zip(batch.columns())
        .map(|(field, array)| Ok((field.name(), Column::new(field.name(), array.as_ref())?)))
        .collect::<Result<Vec<_>>>()?;

    let mut out = String::new();
    for row in 0..batch.num_rows() {
        let cells = columns
            .iter()
            .map(|(name, column)| {
                column.cell(row).ok_or_else(|| {
                    Error::conversion(
                        name.as_str(),
                        "the date is outside the range of years that can be printed",
                    )
                })
            })
            .collect::<Result<Vec<String>>>()?;
        out.push_str(&cells.join("\t"));
        out.push('\n');
    }
    Ok(out)
}

/// One result column, downcast once to its concrete Arrow array.
enum Column<'a> {
    Null,
    Int64(&'a Int64Array),
    Float64(&'a Float64Array),
    Utf8(&'a StringArray),
    Binary(&'a BinaryArray),
    Boolean(&'a BooleanArray),
    Date32(&'a Date32Array),
}

impl<'a> Column<'a> {
    fn new(name: &str, array: &'a dyn Array) -> Result<Self> {
        Ok(match array.data_type() {
            DataType::Null => Self::Null,
            DataType::Int64 => Self::Int64(downcast(name, array)?),
            DataType::Float64 => Self::Float64(downcast(name, array)?),
            DataType::Utf8 => Self::Utf8(downcast(name, array)?),
            DataType::Binary => Self::Binary(downcast(name, array)?),
            DataType::Boolean => Self::Boolean(downcast(name, array)?),
            DataType::Date32 => Self::Date32(downcast(name, array)?),
            other => {
                return Err(Error::conversion(
                    name,
                    format!("cannot print values of Arrow type {other}"),
                ));
            }
        })
    }

    /// The cell of `row`, or `None` for a date that cannot be represented.
    fn cell(&self, row: usize) -> Option<String> {
        Some(match self {
            Self::Null => NULL.to_string(),
            Self::Int64(array) if array.is_valid(row) => array.value(row).to_string(),
            Self::Float64(array) if array.is_valid(row) => real(array.value(row)),
            Self::Utf8(array) if array.is_valid(row) => text(array.value(row)),
            Self::Binary(array) if array.is_valid(row) => blob(array.value(row)),
            Self::Boolean(array) if array.is_valid(row) => array.value(row).to_string(),
            Self::Date32(array) if array.is_valid(row) => array.value_as_date(row)?.to_string(),
            Self::Int64(_)
            | Self::Float64(_)
            | Self::Utf8(_)
            | Self::Binary(_)
            | Self::Boolean(_)
            | Self::Date32(_) => NULL.to_string(),
        })
    }
}

/// The concrete array behind `array`, which must match its data type.
fn downcast<'a, T: 'static>(name: &str, array: &'a dyn Array) -> Result<&'a T> {
    array.as_any().downcast_ref::<T>().ok_or_else(|| {
        Error::conversion(
            name,
            format!(
                "the array does not match its Arrow type {}",
                array.data_type()
            ),
        )
    })
}

/// A real as a SQL literal: `{:?}`, or `9.0e+999` and `-9.0e+999` for the infinities.
fn real(value: f64) -> String {
    if value == f64::INFINITY {
        "9.0e+999".to_string()
    } else if value == f64::NEG_INFINITY {
        "-9.0e+999".to_string()
    } else {
        format!("{value:?}")
    }
}

/// A SQL string literal: single-quoted, with embedded single quotes doubled.
///
/// Runs of control characters are written as `char(...)` calls joined to the
/// literal parts with `||`, so the cell holds no tab or line break.
fn text(value: &str) -> String {
    if !value.chars().any(char::is_control) {
        return literal(value);
    }
    let mut parts: Vec<String> = Vec::new();
    let mut plain = String::new();
    let mut codes: Vec<String> = Vec::new();
    for character in value.chars() {
        if character.is_control() {
            if !plain.is_empty() {
                parts.push(literal(&plain));
                plain.clear();
            }
            codes.push(u32::from(character).to_string());
        } else {
            if !codes.is_empty() {
                parts.push(format!("char({})", codes.join(",")));
                codes.clear();
            }
            plain.push(character);
        }
    }
    if !plain.is_empty() {
        parts.push(literal(&plain));
    }
    if !codes.is_empty() {
        parts.push(format!("char({})", codes.join(",")));
    }
    parts.join("||")
}

/// `value` single-quoted, with embedded single quotes doubled.
fn literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// A SQL blob literal: `x'` followed by lowercase hex and `'`.
fn blob(value: &[u8]) -> String {
    let mut literal = String::with_capacity(value.len() * 2 + 3);
    literal.push_str("x'");
    for byte in value {
        // Writing to a String cannot fail.
        let _ = write!(literal, "{byte:02x}");
    }
    literal.push('\'');
    literal
}

#[cfg(test)]
mod tests {
    use super::*;
    use noetaxis_core::arrow::array::{ArrayRef, Int32Array, NullArray, TimestampSecondArray};
    use noetaxis_core::{Field, SchemaRef};
    use std::sync::Arc;

    fn batch(fields: Vec<Field>, columns: Vec<ArrayRef>) -> RecordBatch {
        let schema: SchemaRef = Arc::new(Schema::new(fields));
        RecordBatch::try_new(schema, columns).unwrap()
    }

    fn sample() -> RecordBatch {
        batch(
            vec![
                Field::new("Customer ID", DataType::Int64, true),
                Field::new("ratio", DataType::Float64, true),
                Field::new("Display Name", DataType::Utf8, true),
                Field::new("thumbnail", DataType::Binary, true),
                Field::new("nothing", DataType::Null, true),
            ],
            vec![
                Arc::new(Int64Array::from(vec![Some(0), Some(-7), None])),
                Arc::new(Float64Array::from(vec![Some(1.0), None, Some(2.5)])),
                Arc::new(StringArray::from(vec![
                    Some(""),
                    Some("NULL"),
                    Some("it's"),
                ])),
                Arc::new(BinaryArray::from(vec![
                    Some(&[0x89_u8, 0x50, 0x0a][..]),
                    Some(&[][..]),
                    None,
                ])),
                Arc::new(NullArray::new(3)),
            ],
        )
    }

    #[test]
    fn header_keeps_column_names_verbatim() {
        assert_eq!(
            header(&sample().schema()),
            "Customer ID\tratio\tDisplay Name\tthumbnail\tnothing\n"
        );
    }

    #[test]
    fn renders_every_value_kind() {
        let expected = concat!(
            "0\t1.0\t''\tx'89500a'\tNULL\n",
            "-7\tNULL\t'NULL'\tx''\tNULL\n",
            "NULL\t2.5\t'it''s'\tNULL\tNULL\n",
        );
        assert_eq!(rows(&sample()).unwrap(), expected);
    }

    #[test]
    fn null_empty_text_and_zero_are_distinct() {
        let batch = batch(
            vec![
                Field::new("N", DataType::Null, true),
                Field::new("E", DataType::Utf8, true),
                Field::new("Z", DataType::Int64, true),
            ],
            vec![
                Arc::new(NullArray::new(1)),
                Arc::new(StringArray::from(vec![""])),
                Arc::new(Int64Array::from(vec![0])),
            ],
        );
        assert_eq!(rows(&batch).unwrap(), "NULL\t''\t0\n");
    }

    #[test]
    fn reals_are_sql_literals_including_exponents_and_infinities() {
        let batch = batch(
            vec![Field::new("r", DataType::Float64, true)],
            vec![Arc::new(Float64Array::from(vec![
                1.0,
                -0.5,
                1e300,
                1e-7,
                f64::INFINITY,
                f64::NEG_INFINITY,
            ]))],
        );
        assert_eq!(
            rows(&batch).unwrap(),
            "1.0\n-0.5\n1e300\n1e-7\n9.0e+999\n-9.0e+999\n"
        );
    }

    #[test]
    fn text_with_control_characters_stays_on_one_line_and_one_field() {
        let batch = batch(
            vec![Field::new("t", DataType::Utf8, true)],
            vec![Arc::new(StringArray::from(vec![
                "a\nb",
                "a\tb",
                "it's\r\n",
                "\n",
                "\t\tx",
                "back\\slash",
                "esc\u{1b}[31m",
            ]))],
        );
        let expected = concat!(
            "'a'||char(10)||'b'\n",
            "'a'||char(9)||'b'\n",
            "'it''s'||char(13,10)\n",
            "char(10)\n",
            "char(9,9)||'x'\n",
            "'back\\slash'\n",
            "'esc'||char(27)||'[31m'\n",
        );
        let out = rows(&batch).unwrap();
        assert_eq!(out, expected);
        assert_eq!(out.lines().count(), batch.num_rows());
        assert!(!out.contains('\t'));
    }

    #[test]
    fn header_escapes_tabs_line_breaks_and_backslashes_in_names() {
        let schema = Schema::new(vec![
            Field::new("a\tb", DataType::Utf8, true),
            Field::new("line\nbreak\r", DataType::Utf8, true),
            Field::new("back\\slash", DataType::Utf8, true),
            Field::new("esc\u{1b}", DataType::Utf8, true),
            Field::new("Display Name", DataType::Utf8, true),
        ]);
        assert_eq!(
            header(&schema),
            "a\\tb\tline\\nbreak\\r\tback\\\\slash\tesc\\u{1b}\tDisplay Name\n"
        );
    }

    #[test]
    fn an_empty_batch_renders_no_line() {
        let empty = sample().slice(0, 0);
        assert_eq!(rows(&empty).unwrap(), "");
    }

    #[test]
    fn booleans_and_dates_are_bare() {
        let batch = batch(
            vec![
                Field::new("shipped", DataType::Boolean, true),
                Field::new("ordered_on", DataType::Date32, true),
            ],
            vec![
                Arc::new(BooleanArray::from(vec![Some(true), Some(false), None])),
                // 2026-01-03 is day 20456 after 1970-01-01.
                Arc::new(Date32Array::from(vec![Some(20456), None, Some(-1)])),
            ],
        );
        assert_eq!(
            rows(&batch).unwrap(),
            "true\t2026-01-03\nfalse\tNULL\nNULL\t1969-12-31\n"
        );
    }

    #[test]
    fn an_unrepresentable_date_is_an_error_naming_the_column() {
        let batch = batch(
            vec![Field::new("far", DataType::Date32, true)],
            vec![Arc::new(Date32Array::from(vec![i32::MAX]))],
        );
        match rows(&batch) {
            Err(Error::Conversion { column, message }) => {
                assert_eq!(column, "far");
                assert!(message.contains("date"), "message: {message}");
            }
            other => panic!("expected a conversion error, got {other:?}"),
        }
    }

    #[test]
    fn an_unexpected_type_is_an_error() {
        let unexpected: [(&str, ArrayRef, &str); 2] = [
            ("small", Arc::new(Int32Array::from(vec![1])), "Int32"),
            (
                "at",
                Arc::new(TimestampSecondArray::from(vec![0])),
                "Timestamp",
            ),
        ];
        for (name, array, kind) in unexpected {
            let batch = batch(
                vec![Field::new(name, array.data_type().clone(), true)],
                vec![array],
            );
            match rows(&batch) {
                Err(Error::Conversion { column, message }) => {
                    assert_eq!(column, name);
                    assert!(message.contains(kind), "message: {message}");
                }
                other => panic!("expected a conversion error, got {other:?}"),
            }
        }
    }
}
