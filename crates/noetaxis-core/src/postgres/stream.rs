//! Result columns to Arrow, and the stream that hands out the batches the worker
//! thread fetches.
//!
//! The rules this code follows are documented on the [`postgres`](super) module.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::Receiver;

use arrow_array::builder::{NullBufferBuilder, OffsetBufferBuilder};
use arrow_array::types::{
    ArrowPrimitiveType, Date32Type, Decimal128Type, Float32Type, Float64Type, Int16Type, Int32Type,
    Int64Type, IntervalMonthDayNanoType, Time64MicrosecondType, TimestampMicrosecondType,
};
use arrow_array::{
    ArrayRef, BinaryArray, BooleanArray, GenericListArray, PrimitiveArray, RecordBatch, StringArray,
};
use arrow_schema::{DataType, Field, FieldRef, IntervalUnit, Schema, SchemaRef, TimeUnit};
use tokio_postgres::types::{Kind, Type};
use tokio_postgres::{Column, Row, Statement};

use super::POSTGRES_TYPE_METADATA_KEY;
use super::decode::{self, Decoded, Raw};
use super::worker::{Event, stopped};
use crate::error::{Error, Result};
use crate::stream::RecordBatchStream;

/// The time zone of every `timestamp with time zone` field, which is also the
/// session's `TimeZone`.
const UTC: &str = "UTC";

/// The largest precision of an Arrow `Decimal128`.
const DECIMAL128_MAX_PRECISION: i32 = 38;

/// How the values of a column, or the elements of an array column, are decoded
/// and stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scalar {
    Boolean,
    Int16,
    Int32,
    Int64,
    Float32,
    Float64,
    /// A `numeric` whose type modifier fits an Arrow `Decimal128`.
    Decimal {
        precision: u8,
        scale: i8,
    },
    /// Any other `numeric`, as the server's exact text.
    NumericText,
    /// Text types, `json` and enum labels.
    Text,
    Jsonb,
    Uuid,
    Bytes,
    Date,
    Time,
    Timestamp,
    TimestampUtc,
    Interval,
}

impl Scalar {
    fn data_type(self) -> DataType {
        match self {
            Self::Boolean => DataType::Boolean,
            Self::Int16 => DataType::Int16,
            Self::Int32 => DataType::Int32,
            Self::Int64 => DataType::Int64,
            Self::Float32 => DataType::Float32,
            Self::Float64 => DataType::Float64,
            Self::Decimal { precision, scale } => DataType::Decimal128(precision, scale),
            Self::NumericText | Self::Text | Self::Jsonb | Self::Uuid => DataType::Utf8,
            Self::Bytes => DataType::Binary,
            Self::Date => DataType::Date32,
            Self::Time => DataType::Time64(TimeUnit::Microsecond),
            Self::Timestamp => DataType::Timestamp(TimeUnit::Microsecond, None),
            Self::TimestampUtc => DataType::Timestamp(TimeUnit::Microsecond, Some(UTC.into())),
            Self::Interval => DataType::Interval(IntervalUnit::MonthDayNano),
        }
    }

    /// The Arrow array of `values`, which are the raw bytes of values of this
    /// kind, `None` for NULL.
    fn array(self, values: &[Option<&[u8]>]) -> Decoded<ArrayRef> {
        Ok(match self {
            Self::Boolean => Arc::new(
                values
                    .iter()
                    .map(|value| value.map(decode::boolean).transpose())
                    .collect::<Decoded<BooleanArray>>()?,
            ),
            Self::Int16 => Arc::new(primitive::<Int16Type>(values, decode::int2)?),
            Self::Int32 => Arc::new(primitive::<Int32Type>(values, decode::int4)?),
            Self::Int64 => Arc::new(primitive::<Int64Type>(values, decode::int8)?),
            Self::Float32 => Arc::new(primitive::<Float32Type>(values, decode::float4)?),
            Self::Float64 => Arc::new(primitive::<Float64Type>(values, decode::float8)?),
            Self::Decimal { precision, scale } => Arc::new(
                primitive::<Decimal128Type>(values, |raw| {
                    decode::numeric(raw)?.decimal(precision, scale)
                })?
                .with_precision_and_scale(precision, scale)
                .map_err(|cause| format!("cannot build the Arrow array: {cause}"))?,
            ),
            Self::NumericText => Arc::new(
                values
                    .iter()
                    .map(|value| {
                        value
                            .map(|raw| decode::numeric(raw).map(|numeric| numeric.text()))
                            .transpose()
                    })
                    .collect::<Decoded<StringArray>>()?,
            ),
            Self::Text => Arc::new(
                values
                    .iter()
                    .map(|value| value.map(decode::text).transpose())
                    .collect::<Decoded<StringArray>>()?,
            ),
            Self::Jsonb => Arc::new(
                values
                    .iter()
                    .map(|value| value.map(decode::jsonb).transpose())
                    .collect::<Decoded<StringArray>>()?,
            ),
            Self::Uuid => Arc::new(
                values
                    .iter()
                    .map(|value| value.map(decode::uuid).transpose())
                    .collect::<Decoded<StringArray>>()?,
            ),
            Self::Bytes => Arc::new(values.iter().copied().collect::<BinaryArray>()),
            Self::Date => Arc::new(primitive::<Date32Type>(values, decode::date)?),
            Self::Time => Arc::new(primitive::<Time64MicrosecondType>(values, decode::time)?),
            Self::Timestamp => Arc::new(primitive::<TimestampMicrosecondType>(
                values,
                decode::timestamp,
            )?),
            Self::TimestampUtc => Arc::new(
                primitive::<TimestampMicrosecondType>(values, decode::timestamp)?
                    .with_timezone(UTC),
            ),
            Self::Interval => Arc::new(primitive::<IntervalMonthDayNanoType>(
                values,
                decode::interval,
            )?),
        })
    }
}

/// A primitive Arrow array of `values`, each decoded with `decode`.
fn primitive<T: ArrowPrimitiveType>(
    values: &[Option<&[u8]>],
    decode: impl Fn(&[u8]) -> Decoded<T::Native>,
) -> Decoded<PrimitiveArray<T>> {
    values
        .iter()
        .map(|value| value.map(&decode).transpose())
        .collect()
}

/// The PostgreSQL types mapped by their identity alone, with their field
/// metadata; `numeric` depends on its type modifier and enums on their kind.
const SIMPLE: [(Type, Scalar, Option<&str>); 19] = [
    (Type::BOOL, Scalar::Boolean, None),
    (Type::INT2, Scalar::Int16, None),
    (Type::INT4, Scalar::Int32, None),
    (Type::INT8, Scalar::Int64, None),
    (Type::FLOAT4, Scalar::Float32, None),
    (Type::FLOAT8, Scalar::Float64, None),
    (Type::TEXT, Scalar::Text, None),
    (Type::VARCHAR, Scalar::Text, None),
    (Type::BPCHAR, Scalar::Text, None),
    (Type::NAME, Scalar::Text, None),
    (Type::BYTEA, Scalar::Bytes, None),
    (Type::DATE, Scalar::Date, None),
    (Type::TIME, Scalar::Time, None),
    (Type::TIMESTAMP, Scalar::Timestamp, None),
    (Type::TIMESTAMPTZ, Scalar::TimestampUtc, None),
    (Type::INTERVAL, Scalar::Interval, None),
    (Type::UUID, Scalar::Uuid, Some("uuid")),
    (Type::JSON, Scalar::Text, Some("json")),
    (Type::JSONB, Scalar::Jsonb, Some("jsonb")),
];

/// The type a domain stands for, through any number of domains.
fn base(column_type: &Type) -> &Type {
    let mut current = column_type;
    while let Kind::Domain(inner) = current.kind() {
        current = inner;
    }
    current
}

/// How a value of `column_type` with the type modifier `typmod` is stored,
/// with the field metadata, or `None` when the type has no mapping.
fn scalar(column_type: &Type, typmod: i32) -> Option<(Scalar, Option<String>)> {
    let column_type = base(column_type);
    match column_type.kind() {
        Kind::Enum(_) => return Some((Scalar::Text, Some(column_type.name().to_string()))),
        Kind::Simple => {}
        _ => return None,
    }
    if *column_type == Type::NUMERIC {
        return Some(numeric(typmod));
    }
    SIMPLE
        .iter()
        .find(|(mapped, _, _)| mapped == column_type)
        .map(|(_, scalar, metadata)| (*scalar, metadata.map(str::to_string)))
}

/// How a `numeric` with the type modifier `typmod` is stored.
///
/// The type modifier packs the precision in the high 16 bits and the scale,
/// an 11-bit signed number, in the low ones, after adding 4; -1 means none.
fn numeric(typmod: i32) -> (Scalar, Option<String>) {
    if let Some(packed) = typmod.checked_sub(4).filter(|packed| *packed >= 0) {
        let precision = (packed >> 16) & 0xffff;
        let scale = ((packed & 0x7ff) ^ 0x400) - 0x400;
        if (1..=DECIMAL128_MAX_PRECISION).contains(&precision)
            && (0..=precision).contains(&scale)
            && let (Ok(precision), Ok(scale)) = (u8::try_from(precision), i8::try_from(scale))
        {
            return (Scalar::Decimal { precision, scale }, None);
        }
    }
    (Scalar::NumericText, Some("numeric".into()))
}

/// The shape of a result column.
#[derive(Debug, Clone)]
enum Shape {
    Scalar(Scalar),
    /// A one-dimensional array whose elements have the type `element_oid` and
    /// are stored as `element`, in the list field `item`.
    List {
        element: Scalar,
        element_oid: u32,
        item: FieldRef,
    },
}

impl Shape {
    /// The Arrow array of `values`, the raw bytes of this column's values.
    fn array(&self, values: &[Option<&[u8]>]) -> Decoded<ArrayRef> {
        let (element, element_oid, item) = match self {
            Self::Scalar(scalar) => return scalar.array(values),
            Self::List {
                element,
                element_oid,
                item,
            } => (*element, *element_oid, item),
        };
        let mut offsets = OffsetBufferBuilder::<i32>::new(values.len());
        let mut nulls = NullBufferBuilder::new(values.len());
        let mut elements = Vec::new();
        for value in values {
            let items = match value {
                Some(raw) => {
                    nulls.append_non_null();
                    decode::array(raw, element_oid)?
                }
                None => {
                    nulls.append_null();
                    Vec::new()
                }
            };
            offsets
                .try_push_length(items.len())
                .map_err(|cause| format!("cannot build the Arrow List: {cause}"))?;
            elements.extend(items);
        }
        let offsets = offsets
            .try_finish()
            .map_err(|cause| format!("cannot build the Arrow List: {cause}"))?;
        let list = GenericListArray::<i32>::try_new(
            item.clone(),
            offsets,
            element.array(&elements)?,
            nulls.finish(),
        )
        .map_err(|cause| format!("cannot build the Arrow List: {cause}"))?;
        Ok(Arc::new(list))
    }
}

/// How one result column is read.
#[derive(Debug, Clone)]
pub(super) struct ColumnPlan {
    /// The PostgreSQL type name, for the errors.
    type_name: String,
    shape: Shape,
}

/// A field holding `metadata`, if any, under the metadata key.
fn field(name: &str, data_type: DataType, metadata: Option<String>) -> Field {
    let field = Field::new(name, data_type, true);
    match metadata {
        Some(value) => field.with_metadata(HashMap::from([(
            POSTGRES_TYPE_METADATA_KEY.to_string(),
            value,
        )])),
        None => field,
    }
}

/// The column name as SQL: as is when it is a plain lowercase identifier,
/// otherwise in double quotes.
fn sql_name(name: &str) -> String {
    let mut characters = name.chars();
    let plain = characters
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first == '_')
        && characters.all(|next| {
            next.is_ascii_lowercase() || next.is_ascii_digit() || next == '_' || next == '$'
        });
    if plain {
        name.to_string()
    } else {
        format!("\"{}\"", name.replace('"', "\"\""))
    }
}

/// The advice every refusal ends with: read the column as text.
fn cast_advice(name: &str) -> String {
    format!(
        "read it as text instead, such as `CAST({} AS text)` in the query",
        sql_name(name)
    )
}

/// The [`Error::Conversion`] of a column whose type has no Arrow mapping.
fn unsupported(column: &Column, described: String) -> Error {
    Error::conversion(
        column.name(),
        format!(
            "the PostgreSQL type {described} has no Arrow mapping in this connector; {}",
            cast_advice(column.name())
        ),
    )
}

/// The plan of one result column, or the [`Error::Conversion`] of a column of
/// an unmapped type.
fn column_plan(column: &Column) -> Result<(Field, ColumnPlan)> {
    let column_type = column.type_();
    let typmod = column.type_modifier();
    let (data_type, metadata, shape) = match base(column_type).kind() {
        Kind::Array(member) => {
            let (element, metadata) = match base(member).kind() {
                Kind::Array(_) => None,
                _ => scalar(member, typmod),
            }
            .ok_or_else(|| {
                unsupported(
                    column,
                    format!("`{}` (an array of `{}`)", column_type.name(), member.name()),
                )
            })?;
            let item = Arc::new(field("item", element.data_type(), metadata));
            (
                DataType::List(item.clone()),
                None,
                Shape::List {
                    element,
                    element_oid: member.oid(),
                    item,
                },
            )
        }
        _ => {
            let (scalar, metadata) = scalar(column_type, typmod)
                .ok_or_else(|| unsupported(column, format!("`{}`", column_type.name())))?;
            (scalar.data_type(), metadata, Shape::Scalar(scalar))
        }
    };
    Ok((
        field(column.name(), data_type, metadata),
        ColumnPlan {
            type_name: column_type.name().to_string(),
            shape,
        },
    ))
}

/// The Arrow schema and the column plans of a prepared statement's result.
///
/// A column of a type this connector does not map is [`Error::Conversion`]
/// naming the column and its PostgreSQL type, before any row is fetched.
pub(super) fn plan(statement: &Statement) -> Result<(SchemaRef, Vec<ColumnPlan>)> {
    let mut fields = Vec::with_capacity(statement.columns().len());
    let mut plans = Vec::with_capacity(statement.columns().len());
    for column in statement.columns() {
        let (field, plan) = column_plan(column)?;
        fields.push(field);
        plans.push(plan);
    }
    Ok((Arc::new(Schema::new(fields)), plans))
}

/// One record batch of `rows`, whose columns follow `plans`.
///
/// A value without an exact Arrow value is [`Error::Conversion`] naming the
/// column.
pub(super) fn batch(schema: &SchemaRef, plans: &[ColumnPlan], rows: &[Row]) -> Result<RecordBatch> {
    let mut arrays: Vec<ArrayRef> = Vec::with_capacity(plans.len());
    for (index, (field, plan)) in schema.fields().iter().zip(plans).enumerate() {
        let refused = |reason: String| {
            Error::conversion(
                field.name(),
                format!(
                    "a value of the PostgreSQL type `{}` cannot be read exactly as Arrow {}: \
                     {reason}; {}",
                    plan.type_name,
                    field.data_type(),
                    cast_advice(field.name())
                ),
            )
        };
        let values = rows
            .iter()
            .map(|row| {
                row.try_get::<_, Option<Raw<'_>>>(index)
                    .map(|value| value.map(|Raw(bytes)| bytes))
            })
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|cause| refused(cause.to_string()))?;
        arrays.push(plan.shape.array(&values).map_err(refused)?);
    }
    RecordBatch::try_new(schema.clone(), arrays).map_err(|error| Error::Query {
        message: format!("cannot build a record batch: {error}"),
        source: Some(Box::new(error)),
    })
}

/// The rows of one query, received batch by batch from the worker thread.
///
/// The channel holds no batch: the worker fetches the next batch only after this
/// stream took the previous one, so at most one batch waits in the worker.
/// Dropping the stream makes the worker stop fetching and roll the transaction
/// back.
pub(super) struct PostgresStream {
    schema: SchemaRef,
    events: Receiver<Event>,
    finished: bool,
}

impl PostgresStream {
    pub(super) fn new(schema: SchemaRef, events: Receiver<Event>) -> Self {
        Self {
            schema,
            events,
            finished: false,
        }
    }
}

impl Iterator for PostgresStream {
    type Item = Result<RecordBatch>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        let item = match self.events.recv() {
            Ok(Event::Batch(batch)) => return Some(Ok(batch)),
            Ok(Event::Done) => None,
            Ok(Event::Failed(error)) => Some(Err(error)),
            Ok(Event::Started(_)) => Some(Err(Error::Query {
                message: "the connection thread started a second result".into(),
                source: None,
            })),
            Err(_) => Some(Err(stopped())),
        };
        self.finished = true;
        item
    }
}

impl RecordBatchStream for PostgresStream {
    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow_array::Array;

    /// The type modifier of `numeric(precision, scale)`.
    fn typmod(precision: i32, scale: i32) -> i32 {
        ((precision << 16) | (scale & 0x7ff)) + 4
    }

    #[test]
    fn numeric_type_modifiers_choose_decimal128_or_text() {
        let text = (Scalar::NumericText, Some("numeric".to_string()));
        let decimal = |precision, scale| (Scalar::Decimal { precision, scale }, None);
        assert_eq!(numeric(-1), text);
        assert_eq!(numeric(typmod(10, 2)), decimal(10, 2));
        assert_eq!(numeric(typmod(1, 0)), decimal(1, 0));
        assert_eq!(numeric(typmod(38, 38)), decimal(38, 38));
        assert_eq!(numeric(typmod(39, 0)), text);
        assert_eq!(numeric(typmod(50, 10)), text);
        assert_eq!(numeric(typmod(5, -2)), text);
        assert_eq!(numeric(typmod(3, 5)), text);
        assert_eq!(numeric(typmod(1000, -1000)), text);
        assert_eq!(numeric(3), text);
    }

    #[test]
    fn simple_types_map_to_their_arrow_types() {
        assert_eq!(scalar(&Type::BOOL, -1), Some((Scalar::Boolean, None)));
        assert_eq!(
            scalar(&Type::JSONB, -1),
            Some((Scalar::Jsonb, Some("jsonb".into())))
        );
        assert_eq!(
            scalar(&Type::NUMERIC, typmod(12, 4)),
            Some((
                Scalar::Decimal {
                    precision: 12,
                    scale: 4
                },
                None
            ))
        );
        for unmapped in [
            Type::POINT,
            Type::MONEY,
            Type::INET,
            Type::INT4_RANGE,
            Type::INT4_ARRAY,
        ] {
            assert_eq!(scalar(&unmapped, -1), None, "{unmapped}");
        }
    }

    #[test]
    fn refusals_quote_names_that_need_it() {
        assert_eq!(sql_name("price"), "price");
        assert_eq!(sql_name("_day2$"), "_day2$");
        assert_eq!(sql_name("unitPrice"), "\"unitPrice\"");
        assert_eq!(sql_name("?column?"), "\"?column?\"");
        assert_eq!(sql_name("2x"), "\"2x\"");
        assert_eq!(sql_name("a\"b"), "\"a\"\"b\"");
        assert_eq!(sql_name(""), "\"\"");
    }

    #[test]
    fn lists_hold_null_arrays_and_null_elements() {
        let item = Arc::new(field("item", DataType::Int32, None));
        let shape = Shape::List {
            element: Scalar::Int32,
            element_oid: Type::INT4.oid(),
            item: item.clone(),
        };
        let mut array = Vec::new();
        array.extend(1_i32.to_be_bytes());
        array.extend(1_i32.to_be_bytes());
        array.extend(Type::INT4.oid().to_be_bytes());
        array.extend(2_i32.to_be_bytes());
        array.extend(1_i32.to_be_bytes());
        array.extend(4_i32.to_be_bytes());
        array.extend(7_i32.to_be_bytes());
        array.extend((-1_i32).to_be_bytes());
        let list = shape.array(&[Some(&array), None]).unwrap();
        assert_eq!(list.data_type(), &DataType::List(item));
        let list = list
            .as_any()
            .downcast_ref::<GenericListArray<i32>>()
            .unwrap();
        assert!(list.is_null(1));
        let first = list.value(0);
        let first = first
            .as_any()
            .downcast_ref::<PrimitiveArray<Int32Type>>()
            .unwrap();
        assert_eq!(first.iter().collect::<Vec<_>>(), [Some(7), None]);
    }
}
