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
//!   A year outside 0 to 9999 is written with its sign, such as `+12345-01-01`.
//!
//! A source read by PostgreSQL produces more Arrow types, each printed exactly:
//!
//! - A 16-bit or 32-bit integer (Arrow `Int16`, `Int32`) is bare, like any
//!   integer.
//! - A 32-bit real (Arrow `Float32`) is printed like a 64-bit one, with the
//!   shortest text that reads back as the same 32-bit value, such as `1.5` or
//!   `0.1`.
//!   A NaN of either width is `NaN`.
//! - A decimal (Arrow `Decimal128`) is bare, with every digit of its scale, so
//!   `49.90` keeps its trailing zero and a scale of 0 prints no point, such as
//!   `-0.05` or `12`.
//! - Text whose field metadata `noetaxis.postgres.type` is `numeric`, which is
//!   how PostgreSQL's `numeric` without a fitting precision arrives, is printed
//!   bare like a decimal, such as `123.4500`, `NaN`, `Infinity` or `-Infinity`.
//!   Text with any other metadata, such as a `uuid`, `json`, `jsonb` or enum
//!   value, is a string literal like any text.
//! - A time of day (Arrow `Time64` in microseconds) is `HH:MM:SS`, followed by
//!   `.` and six digits of microseconds when they are not zero, such as
//!   `13:45:30.123456` or `00:00:00`.
//! - A timestamp (Arrow `Timestamp` in microseconds) is the ISO date, `T` and the
//!   time of day as above, such as `2026-03-01T09:30:00.123456`.
//!   A timestamp with the time zone `UTC` (a PostgreSQL `timestamptz`) is the
//!   instant in UTC followed by `Z`, such as `2026-03-01T00:30:00.123456Z`.
//! - An interval (Arrow `Interval(MonthDayNano)`) is written as PostgreSQL writes
//!   it with `IntervalStyle` `iso_8601`: `P`, then the years (months divided by
//!   12), the remaining months and the days, then `T` and the hours, minutes and
//!   seconds of the sub-day part, each with its sign and its letter and left out
//!   when zero, such as `P1Y2M3DT4H5M6.789S` or `P-1DT-0.000001S`; seconds keep
//!   up to nine fractional digits, without trailing zeros, and a zero interval
//!   is `PT0S`.
//!   The months, the days and the nanoseconds are kept apart, so no value is
//!   lost or normalized.
//! - A list (Arrow `List`, a PostgreSQL array) is `[`, its elements separated by
//!   `, `, then `]`, each element printed by these same rules, so `[1, NULL, 3]`,
//!   `['a', NULL, 'c d']` and `[]` are three lists.
//!   A NULL list is a bare `NULL`.
//!
//! A value these formats cannot write is an error naming the column: a date or
//! timestamp outside the years the Arrow conversion can represent, a time of day
//! outside one day, a timestamp in a time zone other than `UTC`, or a `numeric`
//! text that is not a number.
//!
//! A column whose Arrow type is `Null` prints `NULL` in every row.
//! A batch holding any other Arrow type, such as `Int8` or a timestamp in
//! seconds, is an error naming the column rather than a guess.

use std::fmt::Write as _;

use noetaxis_core::arrow::array::types::IntervalMonthDayNanoType;
use noetaxis_core::arrow::array::{
    Array, BinaryArray, BooleanArray, Date32Array, Decimal128Array, Float32Array, Float64Array,
    Int16Array, Int32Array, Int64Array, IntervalMonthDayNanoArray, ListArray, StringArray,
    Time64MicrosecondArray, TimestampMicrosecondArray,
};
use noetaxis_core::arrow::schema::{IntervalUnit, TimeUnit};
use noetaxis_core::postgres::POSTGRES_TYPE_METADATA_KEY;
use noetaxis_core::{DataType, Error, Field, RecordBatch, Result, Schema};

/// The marker shown for SQL NULL.
pub const NULL: &str = "NULL";

/// Microseconds in one day.
const MICROS_PER_DAY: i64 = 86_400_000_000;

/// The time zone of a timestamp printed as an instant with a `Z` suffix.
const UTC: &str = "UTC";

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
/// type this renderer does not print, or a value it cannot write; see the module
/// documentation.
pub fn rows(batch: &RecordBatch) -> Result<String> {
    let schema = batch.schema();
    let columns = schema
        .fields()
        .iter()
        .zip(batch.columns())
        .map(|(field, array)| {
            Ok((
                field.name(),
                Column::new(field.name(), field, array.as_ref())?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;

    let mut out = String::new();
    for row in 0..batch.num_rows() {
        let cells = columns
            .iter()
            .map(|(name, column)| column.cell(name, row))
            .collect::<Result<Vec<String>>>()?;
        out.push_str(&cells.join("\t"));
        out.push('\n');
    }
    Ok(out)
}

/// One result column, downcast once to its concrete Arrow array.
enum Column<'a> {
    Null,
    Int16(&'a Int16Array),
    Int32(&'a Int32Array),
    Int64(&'a Int64Array),
    Float32(&'a Float32Array),
    Float64(&'a Float64Array),
    Decimal128(&'a Decimal128Array, i8),
    /// Text printed as a string literal.
    Utf8(&'a StringArray),
    /// The text of a PostgreSQL `numeric`, printed bare.
    Numeric(&'a StringArray),
    Binary(&'a BinaryArray),
    Boolean(&'a BooleanArray),
    Date32(&'a Date32Array),
    Time64(&'a Time64MicrosecondArray),
    /// A timestamp, and whether it is an instant in UTC.
    Timestamp(&'a TimestampMicrosecondArray, bool),
    Interval(&'a IntervalMonthDayNanoArray),
    /// A list and the column of all its elements.
    List(&'a ListArray, Box<Column<'a>>),
}

impl<'a> Column<'a> {
    /// The column of `array`, whose field is `field`, in the result column
    /// `name`, which errors name.
    fn new(name: &str, field: &Field, array: &'a dyn Array) -> Result<Self> {
        Ok(match array.data_type() {
            DataType::Null => Self::Null,
            DataType::Int16 => Self::Int16(downcast(name, array)?),
            DataType::Int32 => Self::Int32(downcast(name, array)?),
            DataType::Int64 => Self::Int64(downcast(name, array)?),
            DataType::Float32 => Self::Float32(downcast(name, array)?),
            DataType::Float64 => Self::Float64(downcast(name, array)?),
            DataType::Decimal128(_, scale) => Self::Decimal128(downcast(name, array)?, *scale),
            DataType::Utf8
                if field
                    .metadata()
                    .get(POSTGRES_TYPE_METADATA_KEY)
                    .is_some_and(|kind| kind == "numeric") =>
            {
                Self::Numeric(downcast(name, array)?)
            }
            DataType::Utf8 => Self::Utf8(downcast(name, array)?),
            DataType::Binary => Self::Binary(downcast(name, array)?),
            DataType::Boolean => Self::Boolean(downcast(name, array)?),
            DataType::Date32 => Self::Date32(downcast(name, array)?),
            DataType::Time64(TimeUnit::Microsecond) => Self::Time64(downcast(name, array)?),
            DataType::Timestamp(TimeUnit::Microsecond, None) => {
                Self::Timestamp(downcast(name, array)?, false)
            }
            DataType::Timestamp(TimeUnit::Microsecond, Some(zone)) if zone.as_ref() == UTC => {
                Self::Timestamp(downcast(name, array)?, true)
            }
            DataType::Timestamp(TimeUnit::Microsecond, Some(zone)) => {
                return Err(Error::conversion(
                    name,
                    format!("cannot print timestamps in the time zone {zone:?}, only in {UTC:?}"),
                ));
            }
            DataType::Interval(IntervalUnit::MonthDayNano) => {
                Self::Interval(downcast(name, array)?)
            }
            DataType::List(item) => {
                let list: &ListArray = downcast(name, array)?;
                Self::List(
                    list,
                    Box::new(Self::new(name, item, list.values().as_ref())?),
                )
            }
            other => {
                return Err(Error::conversion(
                    name,
                    format!("cannot print values of Arrow type {other}"),
                ));
            }
        })
    }

    /// The cell of `row`, or [`Error::Conversion`] naming the column `name` for
    /// a value that cannot be written.
    fn cell(&self, name: &str, row: usize) -> Result<String> {
        Ok(match self {
            Self::Null => NULL.to_string(),
            Self::Int16(array) if array.is_valid(row) => array.value(row).to_string(),
            Self::Int32(array) if array.is_valid(row) => array.value(row).to_string(),
            Self::Int64(array) if array.is_valid(row) => array.value(row).to_string(),
            Self::Float32(array) if array.is_valid(row) => real32(array.value(row)),
            Self::Float64(array) if array.is_valid(row) => real(array.value(row)),
            Self::Decimal128(array, scale) if array.is_valid(row) => {
                decimal(array.value(row), *scale)
            }
            Self::Utf8(array) if array.is_valid(row) => text(array.value(row)),
            Self::Numeric(array) if array.is_valid(row) => numeric(name, array.value(row))?,
            Self::Binary(array) if array.is_valid(row) => blob(array.value(row)),
            Self::Boolean(array) if array.is_valid(row) => array.value(row).to_string(),
            Self::Date32(array) if array.is_valid(row) => array
                .value_as_date(row)
                .ok_or_else(|| {
                    Error::conversion(
                        name,
                        "the date is outside the range of years that can be printed",
                    )
                })?
                .to_string(),
            Self::Time64(array) if array.is_valid(row) => {
                let micros = array.value(row);
                if !(0..MICROS_PER_DAY).contains(&micros) {
                    return Err(Error::conversion(
                        name,
                        "the time of day is outside the 24 hours of one day",
                    ));
                }
                time_of_day(micros)
            }
            Self::Timestamp(array, utc) if array.is_valid(row) => {
                let date = array
                    .value_as_datetime(row)
                    .ok_or_else(|| {
                        Error::conversion(
                            name,
                            "the timestamp is outside the range of years that can be printed",
                        )
                    })?
                    .date();
                let time = time_of_day(array.value(row).rem_euclid(MICROS_PER_DAY));
                let zone = if *utc { "Z" } else { "" };
                format!("{date}T{time}{zone}")
            }
            Self::Interval(array) if array.is_valid(row) => {
                let (months, days, nanoseconds) =
                    IntervalMonthDayNanoType::to_parts(array.value(row));
                interval(months, days, nanoseconds)
            }
            Self::List(array, items) if array.is_valid(row) => {
                let offsets = array.value_offsets();
                let (start, end) = match (offsets.get(row), offsets.get(row + 1)) {
                    (Some(start), Some(end)) => (*start, *end),
                    _ => {
                        return Err(Error::conversion(
                            name,
                            "the list array has no offsets for this row",
                        ));
                    }
                };
                let elements = (start..end)
                    .map(|item| {
                        let item = usize::try_from(item).map_err(|_| {
                            Error::conversion(name, "the list array has a negative offset")
                        })?;
                        items.cell(name, item)
                    })
                    .collect::<Result<Vec<String>>>()?;
                format!("[{}]", elements.join(", "))
            }
            Self::Int16(_)
            | Self::Int32(_)
            | Self::Int64(_)
            | Self::Float32(_)
            | Self::Float64(_)
            | Self::Decimal128(..)
            | Self::Utf8(_)
            | Self::Numeric(_)
            | Self::Binary(_)
            | Self::Boolean(_)
            | Self::Date32(_)
            | Self::Time64(_)
            | Self::Timestamp(..)
            | Self::Interval(_)
            | Self::List(..) => NULL.to_string(),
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

/// A 32-bit real, printed as [`real`] prints a 64-bit one: the shortest text
/// that reads back as the same 32-bit value.
fn real32(value: f32) -> String {
    if value == f32::INFINITY {
        "9.0e+999".to_string()
    } else if value == f32::NEG_INFINITY {
        "-9.0e+999".to_string()
    } else {
        format!("{value:?}")
    }
}

/// A decimal of `unscaled` units of 10 to the power of minus `scale`, with
/// every digit of its scale.
fn decimal(unscaled: i128, scale: i8) -> String {
    let sign = if unscaled < 0 { "-" } else { "" };
    let magnitude = unscaled.unsigned_abs().to_string();
    let Ok(scale) = usize::try_from(scale) else {
        // A negative scale multiplies by a power of ten: append its zeros.
        let zeros = "0".repeat(usize::from(scale.unsigned_abs()));
        return if unscaled == 0 {
            "0".to_string()
        } else {
            format!("{sign}{magnitude}{zeros}")
        };
    };
    if scale == 0 {
        return format!("{sign}{magnitude}");
    }
    let digits = format!("{magnitude:0>width$}", width = scale + 1);
    let (whole, fraction) = digits.split_at(digits.len() - scale);
    format!("{sign}{whole}.{fraction}")
}

/// The text of a PostgreSQL `numeric`, printed bare, or an error naming the
/// column `name` when it is not a number.
///
/// The text holds only ASCII letters, digits, signs and points, such as
/// `-12.50`, `1e5`, `NaN` or `Infinity`, so it holds no tab or line break.
fn numeric(name: &str, value: &str) -> Result<String> {
    if !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"+-.".contains(&byte))
    {
        Ok(value.to_string())
    } else {
        Err(Error::conversion(
            name,
            "the numeric value is not the text of a number",
        ))
    }
}

/// A time of day of `micros` microseconds after midnight, which must be less
/// than one day: `HH:MM:SS`, then `.` and six digits when the microseconds are
/// not zero.
fn time_of_day(micros: i64) -> String {
    let seconds = micros / 1_000_000;
    let fraction = micros % 1_000_000;
    let clock = format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    );
    if fraction == 0 {
        clock
    } else {
        format!("{clock}.{fraction:06}")
    }
}

/// An interval in PostgreSQL's `iso_8601` interval style, with the sub-day part
/// to the nanosecond; see the module documentation.
fn interval(months: i32, days: i32, nanoseconds: i64) -> String {
    const NANOS_PER_SECOND: i128 = 1_000_000_000;
    let nanoseconds = i128::from(nanoseconds);
    let hours = nanoseconds / (3600 * NANOS_PER_SECOND);
    let minutes = nanoseconds / (60 * NANOS_PER_SECOND) % 60;
    let seconds = nanoseconds % (60 * NANOS_PER_SECOND);
    let (years, months) = (months / 12, months % 12);
    if years == 0 && months == 0 && days == 0 && nanoseconds == 0 {
        return "PT0S".to_string();
    }
    let mut out = String::from("P");
    for (value, letter) in [(years, 'Y'), (months, 'M'), (days, 'D')] {
        if value != 0 {
            // Writing to a String cannot fail.
            let _ = write!(out, "{value}{letter}");
        }
    }
    if nanoseconds != 0 {
        out.push('T');
    }
    for (value, letter) in [(hours, 'H'), (minutes, 'M')] {
        if value != 0 {
            let _ = write!(out, "{value}{letter}");
        }
    }
    if seconds != 0 {
        let sign = if seconds < 0 { "-" } else { "" };
        let magnitude = seconds.unsigned_abs();
        let whole = magnitude / NANOS_PER_SECOND.unsigned_abs();
        let fraction = magnitude % NANOS_PER_SECOND.unsigned_abs();
        let _ = write!(out, "{sign}{whole}");
        if fraction != 0 {
            let digits = format!("{fraction:09}");
            let _ = write!(out, ".{}", digits.trim_end_matches('0'));
        }
        out.push('S');
    }
    out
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
    use noetaxis_core::SchemaRef;
    use noetaxis_core::arrow::array::builder::{
        Date32Builder, Int32Builder, ListBuilder, StringBuilder,
    };
    use noetaxis_core::arrow::array::types::Int32Type;
    use noetaxis_core::arrow::array::{
        ArrayRef, Int8Array, LargeStringArray, NullArray, TimestampSecondArray, UInt64Array,
    };
    use std::collections::HashMap;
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
        let unexpected: [(&str, ArrayRef, &str); 4] = [
            ("tiny", Arc::new(Int8Array::from(vec![1])), "Int8"),
            ("count", Arc::new(UInt64Array::from(vec![1])), "UInt64"),
            (
                "at",
                Arc::new(TimestampSecondArray::from(vec![0])),
                "Timestamp",
            ),
            (
                "long text",
                Arc::new(LargeStringArray::from(vec!["a"])),
                "LargeUtf8",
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

    /// The column and message of the conversion error of rendering `batch`.
    fn conversion(batch: &RecordBatch) -> (String, String) {
        match rows(batch) {
            Err(Error::Conversion { column, message }) => (column, message),
            other => panic!("expected a conversion error, got {other:?}"),
        }
    }

    /// A one-column batch.
    fn one(field: Field, array: ArrayRef) -> RecordBatch {
        batch(vec![field], vec![array])
    }

    /// A nullable field holding the PostgreSQL type name `kind`.
    fn tagged(name: &str, data_type: DataType, kind: &str) -> Field {
        Field::new(name, data_type, true).with_metadata(HashMap::from([(
            POSTGRES_TYPE_METADATA_KEY.to_string(),
            kind.to_string(),
        )]))
    }

    #[test]
    fn small_integers_are_bare() {
        let batch = batch(
            vec![
                Field::new("small", DataType::Int16, true),
                Field::new("medium", DataType::Int32, true),
            ],
            vec![
                Arc::new(Int16Array::from(vec![Some(i16::MIN), Some(0), None])),
                Arc::new(Int32Array::from(vec![Some(i32::MAX), None, Some(-1)])),
            ],
        );
        assert_eq!(
            rows(&batch).unwrap(),
            "-32768\t2147483647\n0\tNULL\nNULL\t-1\n"
        );
    }

    #[test]
    fn reals_of_32_bits_are_shortest_round_trips_and_nan_is_nan() {
        let values = [
            1.5,
            0.1,
            -2.25,
            f32::MAX,
            1e-7,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
        ];
        let batch = one(
            Field::new("ratio", DataType::Float32, true),
            Arc::new(Float32Array::from(values.to_vec())),
        );
        let out = rows(&batch).unwrap();
        assert_eq!(
            out,
            "1.5\n0.1\n-2.25\n3.4028235e38\n1e-7\n9.0e+999\n-9.0e+999\nNaN\n"
        );
        for (line, value) in out.lines().zip(values).take(5) {
            assert_eq!(line.parse::<f32>().unwrap().to_bits(), value.to_bits());
        }

        let batch = one(
            Field::new("measure", DataType::Float64, true),
            Arc::new(Float64Array::from(vec![f64::NAN])),
        );
        assert_eq!(rows(&batch).unwrap(), "NaN\n");
    }

    #[test]
    fn decimals_keep_every_digit_of_their_scale() {
        let price = Decimal128Array::from(vec![Some(4990), Some(-5), Some(18900), Some(0), None])
            .with_precision_and_scale(10, 2)
            .unwrap();
        let whole = Decimal128Array::from(vec![12, -7])
            .with_precision_and_scale(5, 0)
            .unwrap();
        let widest = Decimal128Array::from(vec![
            -99_999_999_999_999_999_999_999_999_999_999_999_999_i128,
            1,
        ])
        .with_precision_and_scale(38, 10)
        .unwrap();
        let hundreds = Decimal128Array::from(vec![123, 0, -4])
            .with_precision_and_scale(5, -2)
            .unwrap();
        for (array, expected) in [
            (price, "49.90\n-0.05\n189.00\n0.00\nNULL\n"),
            (whole, "12\n-7\n"),
            (
                widest,
                "-9999999999999999999999999999.9999999999\n0.0000000001\n",
            ),
            (hundreds, "12300\n0\n-400\n"),
        ] {
            let batch = one(
                Field::new("price", array.data_type().clone(), true),
                Arc::new(array),
            );
            assert_eq!(rows(&batch).unwrap(), expected);
        }
    }

    #[test]
    fn numeric_text_is_bare_and_other_tagged_text_is_a_literal() {
        let batch = batch(
            vec![
                tagged("amount", DataType::Utf8, "numeric"),
                tagged("token", DataType::Utf8, "uuid"),
                tagged("status", DataType::Utf8, "order_status"),
            ],
            vec![
                Arc::new(StringArray::from(vec![
                    Some("123.4500"),
                    Some("NaN"),
                    Some("Infinity"),
                    Some("-Infinity"),
                    None,
                ])),
                Arc::new(StringArray::from(vec![
                    Some("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11"),
                    None,
                    Some(""),
                    Some("x"),
                    Some("y"),
                ])),
                Arc::new(StringArray::from(vec![
                    Some("shipped"),
                    Some("it's"),
                    None,
                    Some("a"),
                    Some("b"),
                ])),
            ],
        );
        assert_eq!(
            rows(&batch).unwrap(),
            concat!(
                "123.4500\t'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'\t'shipped'\n",
                "NaN\tNULL\t'it''s'\n",
                "Infinity\t''\tNULL\n",
                "-Infinity\t'x'\t'a'\n",
                "NULL\t'y'\t'b'\n",
            )
        );

        for value in ["1\t2", "", "1 2", "'1'"] {
            let batch = one(
                tagged("amount", DataType::Utf8, "numeric"),
                Arc::new(StringArray::from(vec![value])),
            );
            let (column, message) = conversion(&batch);
            assert_eq!(column, "amount");
            assert!(message.contains("numeric"), "message: {message}");
        }
    }

    #[test]
    fn times_of_day_print_microseconds_only_when_not_zero() {
        let batch = one(
            Field::new("clock", DataType::Time64(TimeUnit::Microsecond), true),
            Arc::new(Time64MicrosecondArray::from(vec![
                Some(0),
                Some(49_530_123_456),
                Some(86_399_999_999),
                Some(1_000_000),
                Some(1),
                None,
            ])),
        );
        assert_eq!(
            rows(&batch).unwrap(),
            "00:00:00\n13:45:30.123456\n23:59:59.999999\n00:00:01\n00:00:00.000001\nNULL\n"
        );

        for value in [MICROS_PER_DAY, -1] {
            let batch = one(
                Field::new("clock", DataType::Time64(TimeUnit::Microsecond), true),
                Arc::new(Time64MicrosecondArray::from(vec![value])),
            );
            let (column, message) = conversion(&batch);
            assert_eq!(column, "clock");
            assert!(message.contains("time of day"), "message: {message}");
        }
    }

    #[test]
    fn timestamps_are_iso_and_utc_instants_end_with_z() {
        let wall_clock = [
            // 2026-03-01 09:30:00.123456
            Some(1_772_357_400_123_456),
            Some(0),
            Some(-1),
            None,
        ];
        let batch = batch(
            vec![
                Field::new(
                    "moment",
                    DataType::Timestamp(TimeUnit::Microsecond, None),
                    true,
                ),
                Field::new(
                    "instant",
                    DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into())),
                    true,
                ),
            ],
            vec![
                Arc::new(TimestampMicrosecondArray::from(wall_clock.to_vec())),
                Arc::new(TimestampMicrosecondArray::from(wall_clock.to_vec()).with_timezone("UTC")),
            ],
        );
        assert_eq!(
            rows(&batch).unwrap(),
            concat!(
                "2026-03-01T09:30:00.123456\t2026-03-01T09:30:00.123456Z\n",
                "1970-01-01T00:00:00\t1970-01-01T00:00:00Z\n",
                "1969-12-31T23:59:59.999999\t1969-12-31T23:59:59.999999Z\n",
                "NULL\tNULL\n",
            )
        );
    }

    #[test]
    fn unprintable_timestamps_are_errors_naming_the_column() {
        let far = one(
            Field::new(
                "far",
                DataType::Timestamp(TimeUnit::Microsecond, None),
                true,
            ),
            Arc::new(TimestampMicrosecondArray::from(vec![i64::MAX])),
        );
        let (column, message) = conversion(&far);
        assert_eq!(column, "far");
        assert!(message.contains("timestamp"), "message: {message}");

        let seoul = TimestampMicrosecondArray::from(vec![0]).with_timezone("+09:00");
        let seoul = one(
            Field::new("local", seoul.data_type().clone(), true),
            Arc::new(seoul),
        );
        let (column, message) = conversion(&seoul);
        assert_eq!(column, "local");
        assert!(message.contains("+09:00"), "message: {message}");
    }

    #[test]
    fn intervals_keep_months_days_and_nanoseconds_apart() {
        let parts = [
            Some((14, 3, 14_706_789_000_000)),
            Some((0, -1, -1_000)),
            Some((0, 0, 0)),
            Some((-14, 0, 0)),
            Some((0, 30, 0)),
            Some((1, 0, 86_400_000_000_000)),
            Some((0, 0, 1)),
            Some((0, 0, -3_600_000_000_001)),
            Some((i32::MIN, i32::MIN, i64::MIN)),
            None,
        ];
        let array: IntervalMonthDayNanoArray = parts
            .iter()
            .map(|value| {
                value.map(|(months, days, nanos)| {
                    IntervalMonthDayNanoType::make_value(months, days, nanos)
                })
            })
            .collect();
        let batch = one(
            Field::new("span", DataType::Interval(IntervalUnit::MonthDayNano), true),
            Arc::new(array),
        );
        assert_eq!(
            rows(&batch).unwrap(),
            concat!(
                "P1Y2M3DT4H5M6.789S\n",
                "P-1DT-0.000001S\n",
                "PT0S\n",
                "P-1Y-2M\n",
                "P30D\n",
                "P1MT24H\n",
                "PT0.000000001S\n",
                "PT-1H-0.000000001S\n",
                "P-178956970Y-8M-2147483648DT-2562047H-47M-16.854775808S\n",
                "NULL\n",
            )
        );
    }

    #[test]
    fn lists_print_their_elements_by_the_same_rules() {
        let counts = ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
            Some(vec![Some(1), None, Some(3)]),
            None,
            Some(vec![]),
            Some(vec![None]),
        ]);

        let mut tags = ListBuilder::new(StringBuilder::new());
        tags.values().append_value("a");
        tags.values().append_null();
        tags.values().append_value("c d");
        tags.append(true);
        tags.append(false);
        tags.values().append_value("a, b");
        tags.values().append_value("it's\n");
        tags.append(true);
        tags.append(true);
        let tags = tags.finish();

        let mut amounts = ListBuilder::new(StringBuilder::new()).with_field(Arc::new(tagged(
            "item",
            DataType::Utf8,
            "numeric",
        )));
        amounts.values().append_value("1.50");
        amounts.values().append_value("NaN");
        amounts.append(true);
        amounts.append(true);
        amounts.append(false);
        amounts.append(true);
        let amounts = amounts.finish();

        let mut nested = ListBuilder::new(ListBuilder::new(Int32Builder::new()));
        nested.values().values().append_value(1);
        nested.values().append(true);
        nested.values().values().append_value(2);
        nested.values().values().append_value(3);
        nested.values().append(true);
        nested.values().append(false);
        nested.append(true);
        for _ in 0..3 {
            nested.append(false);
        }
        let nested = nested.finish();

        let batch = batch(
            vec![
                Field::new("counts", counts.data_type().clone(), true),
                Field::new("tags", tags.data_type().clone(), true),
                Field::new("amounts", amounts.data_type().clone(), true),
                Field::new("nested", nested.data_type().clone(), true),
            ],
            vec![
                Arc::new(counts),
                Arc::new(tags),
                Arc::new(amounts),
                Arc::new(nested),
            ],
        );
        assert_eq!(
            rows(&batch).unwrap(),
            concat!(
                "[1, NULL, 3]\t['a', NULL, 'c d']\t[1.50, NaN]\t[[1], [2, 3], NULL]\n",
                "NULL\tNULL\t[]\tNULL\n",
                "[]\t['a, b', 'it''s'||char(10)]\tNULL\tNULL\n",
                "[NULL]\t[]\t[]\tNULL\n",
            )
        );
    }

    #[test]
    fn an_unprintable_list_element_is_an_error_naming_the_column() {
        let mut days = ListBuilder::new(Date32Builder::new());
        days.values().append_value(0);
        days.values().append_value(i32::MAX);
        days.append(true);
        let days = days.finish();
        let batch = one(
            Field::new("days", days.data_type().clone(), true),
            Arc::new(days),
        );
        let (column, message) = conversion(&batch);
        assert_eq!(column, "days");
        assert!(message.contains("date"), "message: {message}");

        let mut tiny = ListBuilder::new(noetaxis_core::arrow::array::builder::Int8Builder::new());
        tiny.append(true);
        let tiny = tiny.finish();
        let batch = one(
            Field::new("tiny", tiny.data_type().clone(), true),
            Arc::new(tiny),
        );
        let (column, message) = conversion(&batch);
        assert_eq!(column, "tiny");
        assert!(message.contains("Int8"), "message: {message}");
    }
}
