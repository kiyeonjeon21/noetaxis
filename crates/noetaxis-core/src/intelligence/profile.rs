//! Column profiling: row counts, null and distinct counts, ranges and top values.
//!
//! The statements, the statistics each kind gets and the error rule are
//! documented on the [`intelligence`](super) module.

use super::kind::ColumnKind;
use super::sql;
use crate::connector::Connection;
use crate::error::Result;
use crate::ident::TableId;
use crate::metadata::TableMetadata;
use crate::stream::QueryOptions;

/// The profile of one table.
#[derive(Debug, Clone, PartialEq)]
pub struct TableProfile {
    /// The profiled table, with its schema.
    pub table: TableId,
    /// The number of rows.
    pub row_count: u64,
    /// The number of columns.
    pub column_count: usize,
    /// The profile of every column, in the order of the table's result schema.
    pub columns: Vec<ColumnProfile>,
}

/// The profile of one column.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnProfile {
    /// The column name exactly as the table's result schema names it.
    pub name: String,
    /// The declared type text verbatim, as discovery reports it, or `None` when
    /// the column is untyped or discovery does not list it.
    pub declared_type: Option<String>,
    /// The kind derived from the column's Arrow type.
    pub kind: ColumnKind,
    /// The number of NULL values.
    pub null_count: u64,
    /// `(null_count / row_count) * 100`, and 0 for an empty table.
    pub null_percent: f64,
    /// The number of distinct non-null values.
    pub distinct_count: u64,
    /// The smallest non-null value of a numeric or date column.
    pub min: Option<Scalar>,
    /// The largest non-null value of a numeric or date column.
    pub max: Option<Scalar>,
    /// The average of a numeric column, when it is a finite number.
    pub avg: Option<f64>,
    /// The most frequent values of a boolean, text or other column, empty for a
    /// numeric or date column.
    pub top_values: Vec<TopValue>,
}

/// A minimum or maximum value.
#[derive(Debug, Clone, PartialEq)]
pub enum Scalar {
    /// A value of an integer column.
    Integer(i128),
    /// A finite value of a floating-point column.
    Float(f64),
    /// Text: a decimal written with its declared scale, a date or time as the
    /// engine casts it to `VARCHAR`, a string, or `NaN`, `Infinity` or
    /// `-Infinity` for a floating-point value that is not finite.
    Text(String),
}

/// One of the most frequent values of a column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopValue {
    /// The value cast to `VARCHAR` by the engine.
    pub value: String,
    /// How many rows hold it.
    pub count: u64,
}

/// Profiles every table of every schema the connection discovers, in discovery
/// order.
///
/// Every error is returned unchanged; see the [`intelligence`](super) module.
pub fn profile(
    connection: &mut (impl Connection + ?Sized),
    options: &QueryOptions,
) -> Result<Vec<TableProfile>> {
    let metadata = connection.discover()?;
    profile_tables(connection, metadata.tables(), options)
}

/// Profiles `tables`, in the given order.
///
/// Every error is returned unchanged; see the [`intelligence`](super) module.
pub fn profile_tables<'a>(
    connection: &mut (impl Connection + ?Sized),
    tables: impl IntoIterator<Item = &'a TableMetadata>,
    options: &QueryOptions,
) -> Result<Vec<TableProfile>> {
    tables
        .into_iter()
        .map(|table| profile_table(connection, table, options))
        .collect()
}

/// Profiles one table.
///
/// The columns and their kinds come from the result schema of the table, and
/// each column's declared type from `table`.
/// Every error is returned unchanged; see the [`intelligence`](super) module.
pub fn profile_table(
    connection: &mut (impl Connection + ?Sized),
    table: &TableMetadata,
    options: &QueryOptions,
) -> Result<TableProfile> {
    let statement = sql::row_count(&table.id);
    let row_count = sql::run(connection, &statement, options)?
        .single(&statement)?
        .cell(0)?
        .count()?;
    let schema = sql::run(connection, &sql::columns(&table.id), options)?.schema;

    let mut columns = Vec::with_capacity(schema.fields().len());
    for field in schema.fields() {
        let declared_type = table
            .column(field.name())
            .and_then(|column| column.declared_type.clone());
        let kind = ColumnKind::from_data_type(field.data_type());
        columns.push(profile_column(
            connection,
            &table.id,
            row_count,
            field.name(),
            declared_type,
            kind,
            options,
        )?);
    }

    Ok(TableProfile {
        table: table.id.clone(),
        row_count,
        column_count: columns.len(),
        columns,
    })
}

/// Profiles one column of `table`, which has `row_count` rows.
fn profile_column(
    connection: &mut (impl Connection + ?Sized),
    table: &TableId,
    row_count: u64,
    name: &str,
    declared_type: Option<String>,
    kind: ColumnKind,
    options: &QueryOptions,
) -> Result<ColumnProfile> {
    let statement = sql::null_and_distinct_counts(table, name);
    let counts = sql::run(connection, &statement, options)?;
    let row = counts.single(&statement)?;
    let null_count = row.cell(0)?.count()?;
    let distinct_count = row.cell(1)?.count()?;

    let mut min = None;
    let mut max = None;
    let mut avg = None;
    let mut top_values = Vec::new();
    match kind {
        ColumnKind::Numeric => {
            let statement = sql::numeric_stats(table, name);
            let stats = sql::run(connection, &statement, options)?;
            let row = stats.single(&statement)?;
            min = row.cell(0)?.scalar()?;
            max = row.cell(1)?.scalar()?;
            avg = row.cell(2)?.number()?;
        }
        ColumnKind::Date => {
            let statement = sql::date_stats(table, name);
            let stats = sql::run(connection, &statement, options)?;
            let row = stats.single(&statement)?;
            min = row.cell(0)?.scalar()?;
            max = row.cell(1)?.scalar()?;
        }
        ColumnKind::Boolean | ColumnKind::Text | ColumnKind::Other => {
            let values = sql::run(connection, &sql::top_values(table, name), options)?;
            for row in values.iter() {
                top_values.push(TopValue {
                    value: row.cell(0)?.text()?.unwrap_or_default(),
                    count: row.cell(1)?.count()?,
                });
            }
        }
    }

    Ok(ColumnProfile {
        name: name.to_string(),
        declared_type,
        kind,
        null_count,
        null_percent: null_percent(null_count, row_count),
        distinct_count,
        min,
        max,
        avg,
        top_values,
    })
}

/// `(null_count / row_count) * 100`, in that order, and 0 for an empty table.
fn null_percent(null_count: u64, row_count: u64) -> f64 {
    if row_count == 0 {
        0.0
    } else {
        (null_count as f64 / row_count as f64) * 100.0
    }
}

#[cfg(test)]
mod tests {
    use super::super::stub::{Failure, StubConnection, batch, empty, int64, metadata, utf8};
    use super::*;
    use crate::error::Error;
    use arrow_array::{
        ArrayRef, BinaryArray, BooleanArray, Decimal128Array, Float64Array, Int64Array,
    };
    use arrow_schema::{DataType, Field, Schema};
    use std::sync::Arc;

    /// A four-row `main.users` table with one column of every kind, and the
    /// answers to every statement profiling sends for it.
    fn users() -> (TableMetadata, StubConnection) {
        let table = metadata(
            "users",
            &[
                ("id", "BIGINT"),
                ("name", "VARCHAR"),
                ("price", "DECIMAL(10,2)"),
                ("signup", "DATE"),
                ("active", "BOOLEAN"),
            ],
        );
        let id = &table.id;
        let schema = Arc::new(Schema::new(vec![
            Field::new("id", DataType::Int64, true),
            Field::new("name", DataType::Utf8, true),
            Field::new("price", DataType::Decimal128(10, 2), true),
            Field::new("signup", DataType::Date32, true),
            Field::new("active", DataType::Boolean, true),
            Field::new("extra", DataType::Binary, true),
        ]));
        let decimals = |values: Vec<Option<i128>>| -> ArrayRef {
            Arc::new(
                Decimal128Array::from(values)
                    .with_precision_and_scale(10, 2)
                    .unwrap(),
            )
        };
        let counts = |nulls: i64, distinct: i64| {
            batch(vec![
                ("null_count", int64(&[nulls])),
                ("distinct_count", int64(&[distinct])),
            ])
        };
        let connection = StubConnection::new(vec![table.clone()])
            .answer(sql::row_count(id), batch(vec![("row_count", int64(&[4]))]))
            .answer(sql::columns(id), empty(schema))
            .answer(sql::null_and_distinct_counts(id, "id"), counts(0, 4))
            .answer(
                sql::numeric_stats(id, "id"),
                batch(vec![
                    ("min_value", int64(&[1])),
                    ("max_value", int64(&[4])),
                    ("avg_value", Arc::new(Float64Array::from(vec![2.5]))),
                ]),
            )
            .answer(sql::null_and_distinct_counts(id, "name"), counts(1, 2))
            .answer(
                sql::top_values(id, "name"),
                batch(vec![
                    ("value", utf8(&["ann", "bob"])),
                    ("value_count", int64(&[2, 1])),
                ]),
            )
            .answer(sql::null_and_distinct_counts(id, "price"), counts(0, 3))
            .answer(
                sql::numeric_stats(id, "price"),
                batch(vec![
                    ("min_value", decimals(vec![Some(325)])),
                    ("max_value", decimals(vec![Some(142_550)])),
                    ("avg_value", Arc::new(Float64Array::from(vec![500.75]))),
                ]),
            )
            .answer(sql::null_and_distinct_counts(id, "signup"), counts(2, 2))
            .answer(
                sql::date_stats(id, "signup"),
                batch(vec![
                    ("min_value", utf8(&["2025-01-10"])),
                    ("max_value", utf8(&["2025-02-01"])),
                ]),
            )
            .answer(sql::null_and_distinct_counts(id, "active"), counts(0, 2))
            .answer(
                sql::top_values(id, "active"),
                batch(vec![
                    ("value", utf8(&["true", "false"])),
                    ("value_count", int64(&[3, 1])),
                ]),
            )
            .answer(sql::null_and_distinct_counts(id, "extra"), counts(4, 0))
            .answer(
                sql::top_values(id, "extra"),
                batch(vec![("value", utf8(&[])), ("value_count", int64(&[]))]),
            );
        (table, connection)
    }

    #[test]
    fn profiling_reads_every_statistic_of_every_kind() {
        let (table, mut connection) = users();
        let options = QueryOptions::default();
        let profile = profile_table(&mut connection, &table, &options).unwrap();

        assert_eq!(profile.table, table.id);
        assert_eq!(profile.row_count, 4);
        assert_eq!(profile.column_count, 6);
        let names: Vec<&str> = profile.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["id", "name", "price", "signup", "active", "extra"]);

        let id = &profile.columns[0];
        assert_eq!(id.declared_type.as_deref(), Some("BIGINT"));
        assert_eq!(id.kind, ColumnKind::Numeric);
        assert_eq!((id.null_count, id.distinct_count), (0, 4));
        assert_eq!(id.null_percent, 0.0);
        assert_eq!(id.min, Some(Scalar::Integer(1)));
        assert_eq!(id.max, Some(Scalar::Integer(4)));
        assert_eq!(id.avg, Some(2.5));
        assert!(id.top_values.is_empty());

        let name = &profile.columns[1];
        assert_eq!(name.kind, ColumnKind::Text);
        assert_eq!(name.null_percent, 25.0);
        assert_eq!(
            (name.min.clone(), name.max.clone(), name.avg),
            (None, None, None)
        );
        assert_eq!(
            name.top_values,
            [
                TopValue {
                    value: "ann".into(),
                    count: 2
                },
                TopValue {
                    value: "bob".into(),
                    count: 1
                }
            ]
        );

        let price = &profile.columns[2];
        assert_eq!(price.min, Some(Scalar::Text("3.25".into())));
        assert_eq!(price.max, Some(Scalar::Text("1425.50".into())));
        assert_eq!(price.avg, Some(500.75));

        let signup = &profile.columns[3];
        assert_eq!(signup.kind, ColumnKind::Date);
        assert_eq!(signup.null_percent, 50.0);
        assert_eq!(signup.min, Some(Scalar::Text("2025-01-10".into())));
        assert_eq!(signup.max, Some(Scalar::Text("2025-02-01".into())));
        assert_eq!(signup.avg, None);
        assert!(signup.top_values.is_empty());

        let active = &profile.columns[4];
        assert_eq!(active.kind, ColumnKind::Boolean);
        assert_eq!(active.top_values.len(), 2);
        assert_eq!(active.top_values[0].value, "true");

        let extra = &profile.columns[5];
        assert_eq!(extra.kind, ColumnKind::Other);
        assert_eq!(extra.declared_type, None);
        assert_eq!(extra.null_percent, 100.0);
        assert!(extra.top_values.is_empty());

        assert!(
            connection
                .options_seen()
                .iter()
                .all(|seen| *seen == options)
        );
    }

    #[test]
    fn profile_discovers_every_table_in_order() {
        let (users, connection) = users();
        let empty_table = metadata("empty", &[("x", "BIGINT")]);
        let id = &empty_table.id;
        let mut connection = connection
            .with_tables(vec![users.clone(), empty_table.clone()])
            .answer(sql::row_count(id), batch(vec![("row_count", int64(&[0]))]))
            .answer(
                sql::columns(id),
                empty(Arc::new(Schema::new(vec![Field::new(
                    "x",
                    DataType::Int64,
                    true,
                )]))),
            )
            .answer(
                sql::null_and_distinct_counts(id, "x"),
                batch(vec![
                    ("null_count", int64(&[0])),
                    ("distinct_count", int64(&[0])),
                ]),
            )
            .answer(
                sql::numeric_stats(id, "x"),
                batch(vec![
                    (
                        "min_value",
                        Arc::new(Int64Array::from(vec![None])) as ArrayRef,
                    ),
                    ("max_value", Arc::new(Int64Array::from(vec![None]))),
                    ("avg_value", Arc::new(Float64Array::from(vec![None]))),
                ]),
            );

        let profiles = profile(&mut connection, &QueryOptions::default()).unwrap();
        let tables: Vec<&str> = profiles.iter().map(|p| p.table.name()).collect();
        assert_eq!(tables, ["users", "empty"]);

        let empty = &profiles[1];
        assert_eq!(empty.row_count, 0);
        assert_eq!(empty.columns[0].null_percent, 0.0);
        assert_eq!(empty.columns[0].min, None);
        assert_eq!(empty.columns[0].avg, None);

        let reversed = profile_tables(
            &mut connection,
            [&empty_table, &users],
            &QueryOptions::default(),
        )
        .unwrap();
        let tables: Vec<&str> = reversed.iter().map(|p| p.table.name()).collect();
        assert_eq!(tables, ["empty", "users"]);
    }

    #[test]
    fn null_percent_divides_before_it_multiplies() {
        assert_eq!(null_percent(0, 0), 0.0);
        assert_eq!(null_percent(1, 3), (1.0 / 3.0) * 100.0);
        assert_eq!(null_percent(3, 3), 100.0);
    }

    #[test]
    fn an_unsupported_statistic_type_is_a_conversion_error() {
        let (table, connection) = users();
        let mut connection = connection.answer(
            sql::numeric_stats(&table.id, "id"),
            batch(vec![
                (
                    "min_value",
                    Arc::new(BinaryArray::from(vec![b"1".as_slice()])) as ArrayRef,
                ),
                ("max_value", int64(&[4])),
                ("avg_value", Arc::new(Float64Array::from(vec![2.5]))),
            ]),
        );
        let error = profile_table(&mut connection, &table, &QueryOptions::default()).err();
        assert!(
            matches!(error, Some(Error::Conversion { ref column, .. }) if column == "min_value"),
            "{error:?}"
        );

        let (table, connection) = users();
        let mut connection = connection.answer(
            sql::top_values(&table.id, "active"),
            batch(vec![
                (
                    "value",
                    Arc::new(BooleanArray::from(vec![true])) as ArrayRef,
                ),
                ("value_count", int64(&[3])),
            ]),
        );
        let error = profile_table(&mut connection, &table, &QueryOptions::default()).err();
        assert!(
            matches!(error, Some(Error::Conversion { ref column, .. }) if column == "value"),
            "{error:?}"
        );
    }

    #[test]
    fn every_failure_of_every_statement_is_returned_unchanged() {
        let (table, mut connection) = users();
        profile_table(&mut connection, &table, &QueryOptions::default()).unwrap();
        let statements = connection.executed();
        assert_eq!(statements.len(), 14);

        for statement in &statements {
            for failure in Failure::ALL {
                let (table, connection) = users();
                let mut connection = connection.failing(statement, failure);
                let error = profile_table(&mut connection, &table, &QueryOptions::default())
                    .err()
                    .unwrap();
                assert!(
                    failure.produced(&error),
                    "{failure:?} {statement}: {error:?}"
                );

                let error = profile(&mut connection, &QueryOptions::default())
                    .err()
                    .unwrap();
                assert!(
                    failure.produced(&error),
                    "{failure:?} {statement}: {error:?}"
                );
            }
        }
    }
}
