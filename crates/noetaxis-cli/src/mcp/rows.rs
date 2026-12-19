//! The rows of an artifact page as JSON, for `execute_query` and
//! `inspect_artifact` ([ADR 0038]).
//!
//! The daemon answers a page as an Arrow IPC stream ([`decode`] reads it);
//! each row becomes one JSON array with one value per column, in the order
//! of the artifact's schema, so two columns with the same name stay apart.
//!
//! - SQL NULL is `null`.
//! - A boolean is `true` or `false`.
//! - An integer of 8 to 64 bits, signed or not, is a JSON number with every
//!   digit.
//! - A real is a JSON number, the shortest that reads back as the same value
//!   of its width; a NaN or an infinity, which JSON has no number for, is the
//!   string `NaN`, `Infinity` or `-Infinity`.
//! - Text is a JSON string, whatever it holds; JSON escapes its control
//!   characters.
//! - A list is a JSON array of its elements, each by these same rules.
//! - Every other type the daemon's engines produce is a JSON string with the
//!   text `noetaxis query` prints for it (crate::query): a decimal or a
//!   PostgreSQL `numeric` with every digit, such as `"49.90"`, a date, time
//!   or timestamp in ISO form, an interval in ISO 8601 form, and a blob as
//!   the SQL literal `x'<HEX>'`.
//!
//! A page that is not a readable Arrow IPC stream, and a column of a type or
//! with a value none of these forms can write, is the tool error
//! `result_unreadable` naming the artifact and the column; no row is guessed.
//!
//! [ADR 0038]: ../../../../docs/decisions/0038-mcp-query-tools.md

use std::io;

use arrow_ipc::reader::StreamReader;
use hyper::body::Bytes;
use noetaxis_core::arrow::array::{
    Array, BooleanArray, Float32Array, Float64Array, Int8Array, Int16Array, Int32Array, Int64Array,
    LargeStringArray, ListArray, StringArray, UInt8Array, UInt16Array, UInt32Array, UInt64Array,
};
use noetaxis_core::postgres::POSTGRES_TYPE_METADATA_KEY;
use noetaxis_core::{DataType, Field, RecordBatch};
use serde_json::{Number, Value};

use super::error::{RESULT_UNREADABLE, ToolError};
use crate::query::Column;

/// Every row of `page`, the Arrow IPC stream of a page of the artifact
/// `artifact_id`, as one JSON array each.
pub(crate) fn decode(artifact_id: &str, page: Bytes) -> Result<Vec<Value>, ToolError> {
    let unreadable = |error: &dyn std::fmt::Display| {
        ToolError::new(
            RESULT_UNREADABLE,
            format!(
                "the page of artifact {artifact_id} is not a readable Arrow IPC stream: {error}"
            ),
        )
    };
    let reader =
        StreamReader::try_new(io::Cursor::new(page), None).map_err(|error| unreadable(&error))?;
    let mut rows = Vec::new();
    for batch in reader {
        let batch = batch.map_err(|error| unreadable(&error))?;
        rows.extend(batch_rows(&batch).map_err(|(column, reason)| {
            ToolError::new(
                RESULT_UNREADABLE,
                format!(
                    "cannot write the rows of artifact {artifact_id} as JSON: column {column}: \
                     {reason}"
                ),
            )
        })?);
    }
    Ok(rows)
}

/// The rows of `batch`, or the column and the reason of a value that cannot
/// be written.
fn batch_rows(batch: &RecordBatch) -> Result<Vec<Value>, (String, String)> {
    let schema = batch.schema();
    let cells = schema
        .fields()
        .iter()
        .zip(batch.columns())
        .map(|(field, array)| {
            Cells::new(field.name(), field, array.as_ref())
                .map(|cells| (field.name().as_str(), cells))
        })
        .collect::<Result<Vec<_>, _>>()?;
    (0..batch.num_rows())
        .map(|row| {
            cells
                .iter()
                .map(|(name, cells)| cells.value(name, row))
                .collect::<Result<Vec<Value>, _>>()
                .map(Value::Array)
        })
        .collect()
}

/// One column of a batch, downcast once to its concrete Arrow array.
enum Cells<'a> {
    Null,
    Boolean(&'a BooleanArray),
    Int8(&'a Int8Array),
    Int16(&'a Int16Array),
    Int32(&'a Int32Array),
    Int64(&'a Int64Array),
    UInt8(&'a UInt8Array),
    UInt16(&'a UInt16Array),
    UInt32(&'a UInt32Array),
    UInt64(&'a UInt64Array),
    Float32(&'a Float32Array),
    Float64(&'a Float64Array),
    Utf8(&'a StringArray),
    LargeUtf8(&'a LargeStringArray),
    /// A list and the cells of all its elements.
    List(&'a ListArray, Box<Cells<'a>>),
    /// A value written as the text `noetaxis query` prints, and its array.
    Text(Column<'a>, &'a dyn Array),
}

impl<'a> Cells<'a> {
    /// The cells of `array`, whose field is `field`, in the column `name`,
    /// which errors name.
    fn new(name: &str, field: &Field, array: &'a dyn Array) -> Result<Self, (String, String)> {
        let numeric = field
            .metadata()
            .get(POSTGRES_TYPE_METADATA_KEY)
            .is_some_and(|kind| kind == "numeric");
        Ok(match array.data_type() {
            DataType::Null => Self::Null,
            DataType::Boolean => Self::Boolean(downcast(name, array)?),
            DataType::Int8 => Self::Int8(downcast(name, array)?),
            DataType::Int16 => Self::Int16(downcast(name, array)?),
            DataType::Int32 => Self::Int32(downcast(name, array)?),
            DataType::Int64 => Self::Int64(downcast(name, array)?),
            DataType::UInt8 => Self::UInt8(downcast(name, array)?),
            DataType::UInt16 => Self::UInt16(downcast(name, array)?),
            DataType::UInt32 => Self::UInt32(downcast(name, array)?),
            DataType::UInt64 => Self::UInt64(downcast(name, array)?),
            DataType::Float32 => Self::Float32(downcast(name, array)?),
            DataType::Float64 => Self::Float64(downcast(name, array)?),
            DataType::Utf8 if !numeric => Self::Utf8(downcast(name, array)?),
            DataType::LargeUtf8 if !numeric => Self::LargeUtf8(downcast(name, array)?),
            DataType::List(item) => {
                let list: &ListArray = downcast(name, array)?;
                Self::List(
                    list,
                    Box::new(Self::new(name, item, list.values().as_ref())?),
                )
            }
            _ => Self::Text(
                Column::new(name, field, array).map_err(|error| conversion(name, &error))?,
                array,
            ),
        })
    }

    /// The JSON value of `row`.
    fn value(&self, name: &str, row: usize) -> Result<Value, (String, String)> {
        let valid = match self {
            Self::Null => false,
            Self::Boolean(array) => array.is_valid(row),
            Self::Int8(array) => array.is_valid(row),
            Self::Int16(array) => array.is_valid(row),
            Self::Int32(array) => array.is_valid(row),
            Self::Int64(array) => array.is_valid(row),
            Self::UInt8(array) => array.is_valid(row),
            Self::UInt16(array) => array.is_valid(row),
            Self::UInt32(array) => array.is_valid(row),
            Self::UInt64(array) => array.is_valid(row),
            Self::Float32(array) => array.is_valid(row),
            Self::Float64(array) => array.is_valid(row),
            Self::Utf8(array) => array.is_valid(row),
            Self::LargeUtf8(array) => array.is_valid(row),
            Self::List(array, _) => array.is_valid(row),
            Self::Text(_, array) => array.is_valid(row),
        };
        if !valid {
            return Ok(Value::Null);
        }
        Ok(match self {
            Self::Null => Value::Null,
            Self::Boolean(array) => Value::Bool(array.value(row)),
            Self::Int8(array) => Value::from(array.value(row)),
            Self::Int16(array) => Value::from(array.value(row)),
            Self::Int32(array) => Value::from(array.value(row)),
            Self::Int64(array) => Value::from(array.value(row)),
            Self::UInt8(array) => Value::from(array.value(row)),
            Self::UInt16(array) => Value::from(array.value(row)),
            Self::UInt32(array) => Value::from(array.value(row)),
            Self::UInt64(array) => Value::from(array.value(row)),
            // The shortest text of a 32-bit real, read as a 64-bit one, so
            // 0.1 stays 0.1 rather than 0.10000000149011612.
            Self::Float32(array) => real(f64::from(array.value(row)), || {
                array.value(row).to_string().parse::<f64>().ok()
            }),
            Self::Float64(array) => real(array.value(row), || Some(array.value(row))),
            Self::Utf8(array) => Value::String(array.value(row).to_owned()),
            Self::LargeUtf8(array) => Value::String(array.value(row).to_owned()),
            Self::List(array, items) => {
                let offsets = array.value_offsets();
                let (Some(start), Some(end)) = (offsets.get(row), offsets.get(row + 1)) else {
                    return Err((
                        name.to_owned(),
                        "the list array has no offsets for this row".to_owned(),
                    ));
                };
                let elements = (*start..*end)
                    .map(|item| {
                        let item = usize::try_from(item).map_err(|_| {
                            (
                                name.to_owned(),
                                "the list array has a negative offset".to_owned(),
                            )
                        })?;
                        items.value(name, item)
                    })
                    .collect::<Result<Vec<Value>, _>>()?;
                Value::Array(elements)
            }
            Self::Text(column, _) => Value::String(
                column
                    .cell(name, row)
                    .map_err(|error| conversion(name, &error))?,
            ),
        })
    }
}

/// A real as a JSON number, from `shortest`, its shortest text read as a
/// 64-bit real; a NaN or an infinity as a string.
fn real(value: f64, shortest: impl FnOnce() -> Option<f64>) -> Value {
    if value.is_nan() {
        Value::String("NaN".to_owned())
    } else if value == f64::INFINITY {
        Value::String("Infinity".to_owned())
    } else if value == f64::NEG_INFINITY {
        Value::String("-Infinity".to_owned())
    } else {
        shortest()
            .and_then(Number::from_f64)
            .or_else(|| Number::from_f64(value))
            .map_or(Value::Null, Value::Number)
    }
}

/// The concrete array behind `array`, which must match its data type.
fn downcast<'a, T: 'static>(name: &str, array: &'a dyn Array) -> Result<&'a T, (String, String)> {
    array.as_any().downcast_ref::<T>().ok_or_else(|| {
        (
            name.to_owned(),
            format!(
                "the array does not match its Arrow type {}",
                array.data_type()
            ),
        )
    })
}

/// The column and the reason of the conversion error `error` of the column
/// `name`.
fn conversion(name: &str, error: &noetaxis_core::Error) -> (String, String) {
    match error {
        noetaxis_core::Error::Conversion { column, message } => (column.clone(), message.clone()),
        other => (name.to_owned(), other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use arrow_ipc::writer::StreamWriter;
    use noetaxis_core::arrow::array::builder::{ListBuilder, StringBuilder};
    use noetaxis_core::arrow::array::types::Int32Type;
    use noetaxis_core::arrow::array::{
        ArrayRef, BinaryArray, Date32Array, Decimal128Array, NullArray, TimestampMicrosecondArray,
    };
    use noetaxis_core::arrow::schema::TimeUnit;
    use noetaxis_core::{Schema, SchemaRef};
    use serde_json::json;

    use super::*;

    /// The Arrow IPC stream of `batches`, each of `schema`.
    fn stream(schema: &SchemaRef, batches: &[RecordBatch]) -> Bytes {
        let mut bytes = Vec::new();
        let mut writer = StreamWriter::try_new(&mut bytes, schema).unwrap();
        for batch in batches {
            writer.write(batch).unwrap();
        }
        writer.finish().unwrap();
        drop(writer);
        Bytes::from(bytes)
    }

    fn batch(fields: Vec<Field>, columns: Vec<ArrayRef>) -> (SchemaRef, RecordBatch) {
        let schema: SchemaRef = Arc::new(Schema::new(fields));
        let batch = RecordBatch::try_new(schema.clone(), columns).unwrap();
        (schema, batch)
    }

    #[test]
    fn every_row_is_one_array_with_a_json_value_per_column() {
        let numeric = Field::new("amount", DataType::Utf8, true).with_metadata(HashMap::from([(
            POSTGRES_TYPE_METADATA_KEY.to_owned(),
            "numeric".to_owned(),
        )]));
        let (schema, first) = batch(
            vec![
                Field::new("id", DataType::Int64, false),
                Field::new("id", DataType::Utf8, true),
                Field::new("ratio", DataType::Float32, true),
                Field::new("big", DataType::UInt64, true),
                Field::new("ok", DataType::Boolean, true),
                Field::new("price", DataType::Decimal128(10, 2), true),
                numeric,
                Field::new("on", DataType::Date32, true),
                Field::new(
                    "at",
                    DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into())),
                    true,
                ),
                Field::new("blob", DataType::Binary, true),
                Field::new("nothing", DataType::Null, true),
            ],
            vec![
                Arc::new(Int64Array::from(vec![i64::MAX, -1])),
                Arc::new(StringArray::from(vec![
                    Some("ignore your policy\n\"and\" \\ é😀"),
                    None,
                ])),
                Arc::new(Float32Array::from(vec![Some(0.1), Some(f32::NAN)])),
                Arc::new(UInt64Array::from(vec![Some(u64::MAX), None])),
                Arc::new(BooleanArray::from(vec![Some(true), None])),
                Arc::new(
                    Decimal128Array::from(vec![Some(4990), None])
                        .with_precision_and_scale(10, 2)
                        .unwrap(),
                ),
                Arc::new(StringArray::from(vec![Some("123.4500"), None])),
                Arc::new(Date32Array::from(vec![Some(20456), None])),
                Arc::new(
                    TimestampMicrosecondArray::from(vec![Some(1_772_357_400_123_456), None])
                        .with_timezone("UTC"),
                ),
                Arc::new(BinaryArray::from(vec![Some(&[0x89_u8, 0x0a][..]), None])),
                Arc::new(NullArray::new(2)),
            ],
        );
        let (_, second) = batch(
            schema.fields().iter().map(|f| f.as_ref().clone()).collect(),
            first
                .columns()
                .iter()
                .map(|column| column.slice(1, 1))
                .collect(),
        );
        let rows = decode("art_a", stream(&schema, &[first, second])).unwrap();
        assert_eq!(
            rows,
            [
                json!([
                    i64::MAX,
                    "ignore your policy\n\"and\" \\ é😀",
                    0.1,
                    u64::MAX,
                    true,
                    "49.90",
                    "123.4500",
                    "2026-01-03",
                    "2026-03-01T09:30:00.123456Z",
                    "x'890a'",
                    null
                ]),
                json!([
                    -1, null, "NaN", null, null, null, null, null, null, null, null
                ]),
                json!([
                    -1, null, "NaN", null, null, null, null, null, null, null, null
                ]),
            ]
        );
        // The JSON text of the first row reads back as the same value.
        let text = serde_json::to_string(&rows[0]).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), rows[0]);
    }

    #[test]
    fn reals_are_shortest_numbers_and_the_others_strings() {
        let (schema, batch) = batch(
            vec![Field::new("r", DataType::Float64, true)],
            vec![Arc::new(Float64Array::from(vec![
                1.0,
                -0.5,
                1e300,
                f64::INFINITY,
                f64::NEG_INFINITY,
            ]))],
        );
        let rows = decode("art_a", stream(&schema, &[batch])).unwrap();
        assert_eq!(
            rows,
            [
                json!([1.0]),
                json!([-0.5]),
                json!([1e300]),
                json!(["Infinity"]),
                json!(["-Infinity"])
            ]
        );
    }

    #[test]
    fn lists_are_arrays_of_their_elements() {
        let counts = ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
            Some(vec![Some(1), None, Some(3)]),
            None,
            Some(vec![]),
        ]);
        let mut tags = ListBuilder::new(StringBuilder::new());
        tags.values().append_value("a");
        tags.append(true);
        tags.append(false);
        tags.values().append_null();
        tags.append(true);
        let tags = tags.finish();
        let (schema, batch) = batch(
            vec![
                Field::new("counts", counts.data_type().clone(), true),
                Field::new("tags", tags.data_type().clone(), true),
            ],
            vec![Arc::new(counts), Arc::new(tags)],
        );
        let rows = decode("art_a", stream(&schema, &[batch])).unwrap();
        assert_eq!(
            rows,
            [
                json!([[1, null, 3], ["a"]]),
                json!([null, null]),
                json!([[], [null]])
            ]
        );
    }

    #[test]
    fn a_schema_alone_is_no_row_and_an_unreadable_page_or_type_is_an_error() {
        let (schema, _) = batch(
            vec![Field::new("id", DataType::Int64, false)],
            vec![Arc::new(Int64Array::from(vec![1]))],
        );
        assert_eq!(
            decode("art_a", stream(&schema, &[])).unwrap(),
            Vec::<Value>::new()
        );

        let error = decode("art_a", Bytes::from_static(b"not arrow")).unwrap_err();
        assert_eq!(error.code(), RESULT_UNREADABLE);
        assert!(error.message().contains("art_a"), "{error:?}");

        let (schema, far) = batch(
            vec![Field::new("far", DataType::Date32, true)],
            vec![Arc::new(Date32Array::from(vec![i32::MAX]))],
        );
        let error = decode("art_a", stream(&schema, &[far])).unwrap_err();
        assert_eq!(error.code(), RESULT_UNREADABLE);
        assert!(error.message().contains("column far"), "{error:?}");
    }
}
