//! Result columns to Arrow, and the stream that hands out the batches the worker
//! thread fetches.
//!
//! The rules this code follows are documented on the [`postgres`](super) module.

use std::sync::Arc;
use std::sync::mpsc::Receiver;

use arrow_array::{
    ArrayRef, BooleanArray, Int16Array, Int32Array, Int64Array, RecordBatch, StringArray,
};
use arrow_schema::{DataType, Field, Schema, SchemaRef};
use tokio_postgres::types::Type;
use tokio_postgres::{Row, Statement};

use super::worker::{Event, stopped};
use crate::error::{Error, Result};
use crate::stream::RecordBatchStream;

/// How the values of one result column are read and stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ColumnKind {
    Boolean,
    Int16,
    Int32,
    Int64,
    Text,
}

impl ColumnKind {
    /// The kind of a PostgreSQL type, if this connector maps it.
    fn of(column_type: &Type) -> Option<Self> {
        const KINDS: [(Type, ColumnKind); 8] = [
            (Type::BOOL, ColumnKind::Boolean),
            (Type::INT2, ColumnKind::Int16),
            (Type::INT4, ColumnKind::Int32),
            (Type::INT8, ColumnKind::Int64),
            (Type::TEXT, ColumnKind::Text),
            (Type::VARCHAR, ColumnKind::Text),
            (Type::BPCHAR, ColumnKind::Text),
            (Type::NAME, ColumnKind::Text),
        ];
        KINDS
            .iter()
            .find(|(mapped, _)| mapped == column_type)
            .map(|(_, kind)| *kind)
    }

    fn data_type(self) -> DataType {
        match self {
            Self::Boolean => DataType::Boolean,
            Self::Int16 => DataType::Int16,
            Self::Int32 => DataType::Int32,
            Self::Int64 => DataType::Int64,
            Self::Text => DataType::Utf8,
        }
    }
}

/// The Arrow schema and the column kinds of a prepared statement's result.
///
/// A column of a type this connector does not map is [`Error::Conversion`]
/// naming the column and its PostgreSQL type, before any row is fetched.
pub(super) fn plan(statement: &Statement) -> Result<(SchemaRef, Vec<ColumnKind>)> {
    let mut fields = Vec::with_capacity(statement.columns().len());
    let mut kinds = Vec::with_capacity(statement.columns().len());
    for column in statement.columns() {
        let kind = ColumnKind::of(column.type_()).ok_or_else(|| {
            Error::conversion(
                column.name(),
                format!(
                    "the PostgreSQL type `{}` has no Arrow mapping in this connector yet; \
                     cast the column to text, an integer type or boolean in the query, \
                     such as `CAST(... AS text)`",
                    column.type_().name()
                ),
            )
        })?;
        fields.push(Field::new(column.name(), kind.data_type(), true));
        kinds.push(kind);
    }
    Ok((Arc::new(Schema::new(fields)), kinds))
}

/// One record batch of `rows`, whose columns have `kinds`.
pub(super) fn batch(schema: &SchemaRef, kinds: &[ColumnKind], rows: &[Row]) -> Result<RecordBatch> {
    let mut arrays: Vec<ArrayRef> = Vec::with_capacity(kinds.len());
    for (index, (field, kind)) in schema.fields().iter().zip(kinds).enumerate() {
        let failed = |cause: tokio_postgres::Error| {
            Error::conversion(
                field.name(),
                format!("cannot read a value as {}: {cause}", kind.data_type()),
            )
        };
        let array: ArrayRef = match kind {
            ColumnKind::Boolean => Arc::new(
                rows.iter()
                    .map(|row| row.try_get::<_, Option<bool>>(index))
                    .collect::<std::result::Result<BooleanArray, _>>()
                    .map_err(failed)?,
            ),
            ColumnKind::Int16 => Arc::new(
                rows.iter()
                    .map(|row| row.try_get::<_, Option<i16>>(index))
                    .collect::<std::result::Result<Int16Array, _>>()
                    .map_err(failed)?,
            ),
            ColumnKind::Int32 => Arc::new(
                rows.iter()
                    .map(|row| row.try_get::<_, Option<i32>>(index))
                    .collect::<std::result::Result<Int32Array, _>>()
                    .map_err(failed)?,
            ),
            ColumnKind::Int64 => Arc::new(
                rows.iter()
                    .map(|row| row.try_get::<_, Option<i64>>(index))
                    .collect::<std::result::Result<Int64Array, _>>()
                    .map_err(failed)?,
            ),
            ColumnKind::Text => Arc::new(
                rows.iter()
                    .map(|row| row.try_get::<_, Option<&str>>(index))
                    .collect::<std::result::Result<StringArray, _>>()
                    .map_err(failed)?,
            ),
        };
        arrays.push(array);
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
