//! Column profiling: row counts, null and distinct counts, ranges and top values.
//!
//! The statements, the statistics each kind gets and the rule that tells an
//! error from an observation are documented on the [`intelligence`](super)
//! module.

use arrow_schema::DataType;

use super::kind::ColumnKind;
use super::sql;
use crate::connector::{Connection, SqlDialect};
use crate::error::{Error, Result};
use crate::ident::TableId;
use crate::metadata::TableMetadata;
use crate::stream::QueryOptions;

/// What profiling found: the profile of every table it could read, and what it
/// could not read.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProfileReport {
    /// The profile of every table that was read, in the given order.
    pub profiles: Vec<TableProfile>,
    /// What profiling could not read, in the order it was found.
    pub observations: Vec<Observation>,
}

impl ProfileReport {
    /// Appends the profiles and observations of `other` to this report.
    fn extend(&mut self, other: Self) {
        self.profiles.extend(other.profiles);
        self.observations.extend(other.observations);
    }
}

/// A table or column that profiling could not read, and why, reported instead
/// of failing the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    /// The table, with its schema.
    pub table: TableId,
    /// The column, or `None` when the observation is about the whole table.
    pub column: Option<String>,
    /// What was observed.
    pub kind: ObservationKind,
    /// The engine's message, naming what failed; it never holds a location or a
    /// credential.
    pub reason: String,
}

/// What an [`Observation`] reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ObservationKind {
    /// The connection's role may not read the table, so it has no profile.
    PermissionDenied,
    /// A statement of the column failed or returned a value that cannot be
    /// read, so the column is left out of its table's profile.
    ColumnSkipped,
}

impl ObservationKind {
    /// `permission-denied` or `column-skipped`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PermissionDenied => "permission-denied",
            Self::ColumnSkipped => "column-skipped",
        }
    }
}

/// The profile of one table.
#[derive(Debug, Clone, PartialEq)]
pub struct TableProfile {
    /// The profiled table, with its schema.
    pub table: TableId,
    /// The number of rows.
    pub row_count: u64,
    /// The number of columns of the table, including any column left out of
    /// `columns` because of an observation.
    pub column_count: usize,
    /// The profile of every column that was read, in the order of the table's
    /// result schema.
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
    /// engine casts it to text, a string, or `NaN`, `Infinity` or `-Infinity`
    /// for a floating-point value that is not finite.
    Text(String),
}

/// One of the most frequent values of a column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopValue {
    /// The value as text, as the engine casts it; SQLite writes a BLOB value
    /// as its hexadecimal digits.
    pub value: String,
    /// How many rows hold it.
    pub count: u64,
}

/// Profiles every table of every schema the connection discovers, in discovery
/// order.
///
/// Every error that is not an observation is returned unchanged; see the
/// [`intelligence`](super) module.
pub fn profile(
    connection: &mut (impl Connection + ?Sized),
    options: &QueryOptions,
) -> Result<ProfileReport> {
    let metadata = connection.discover()?;
    profile_tables(connection, metadata.tables(), options)
}

/// Profiles `tables`, in the given order.
///
/// Every error that is not an observation is returned unchanged; see the
/// [`intelligence`](super) module.
pub fn profile_tables<'a>(
    connection: &mut (impl Connection + ?Sized),
    tables: impl IntoIterator<Item = &'a TableMetadata>,
    options: &QueryOptions,
) -> Result<ProfileReport> {
    let mut report = ProfileReport::default();
    for table in tables {
        report.extend(profile_table(connection, table, options)?);
    }
    Ok(report)
}

/// Profiles one table: the report holds its profile, or no profile and one
/// observation when the connection's role may not read it.
///
/// The columns and their kinds come from the result schema of the table, and
/// each column's declared type from `table`.
/// Every error that is not an observation is returned unchanged; see the
/// [`intelligence`](super) module.
pub fn profile_table(
    connection: &mut (impl Connection + ?Sized),
    table: &TableMetadata,
    options: &QueryOptions,
) -> Result<ProfileReport> {
    let mut observations = Vec::new();
    match profile_readable(connection, table, options, &mut observations) {
        Ok(profile) => Ok(ProfileReport {
            profiles: vec![profile],
            observations,
        }),
        Err(Error::PermissionDenied { message, .. }) => Ok(ProfileReport {
            profiles: Vec::new(),
            observations: vec![Observation {
                table: table.id.clone(),
                column: None,
                kind: ObservationKind::PermissionDenied,
                reason: message,
            }],
        }),
        Err(error) => Err(error),
    }
}

/// Profiles one table, adding an observation for every column it leaves out.
///
/// [`Error::PermissionDenied`] of any statement is returned, for
/// [`profile_table`] to report.
fn profile_readable(
    connection: &mut (impl Connection + ?Sized),
    table: &TableMetadata,
    options: &QueryOptions,
    observations: &mut Vec<Observation>,
) -> Result<TableProfile> {
    let dialect = connection.dialect();
    let statement = sql::row_count(dialect, &table.id);
    let row_count = sql::run(connection, &statement, options)?
        .single(&statement)?
        .cell(0)?
        .count()?;
    let (column_count, fields) = column_types(connection, dialect, table, options, observations)?;

    let mut columns = Vec::with_capacity(fields.len());
    for (name, data_type) in fields {
        let declared_type = table
            .column(&name)
            .and_then(|column| column.declared_type.clone());
        let column = Column {
            name: &name,
            declared_type,
            data_type: &data_type,
        };
        match profile_column(connection, dialect, &table.id, row_count, column, options) {
            Ok(profile) => columns.push(profile),
            Err(error) => observations.push(Observation {
                table: table.id.clone(),
                column: Some(name.clone()),
                kind: ObservationKind::ColumnSkipped,
                reason: skipped(error)?,
            }),
        }
    }

    Ok(TableProfile {
        table: table.id.clone(),
        row_count,
        column_count,
        columns,
    })
}

/// The reason a column is left out for `error`: the message of
/// [`Error::Query`] or the text of [`Error::Conversion`]; any other error is
/// returned.
fn skipped(error: Error) -> Result<String> {
    match error {
        Error::Query { message, .. } => Ok(message),
        error @ Error::Conversion { .. } => Ok(error.to_string()),
        error => Err(error),
    }
}

/// The number of columns of `table`, and the name and Arrow type of every
/// column that can be read, in result order.
///
/// When the statement that reads every column fails with
/// [`Error::Conversion`], each column `table` lists is read on its own, and
/// one that fails is left out with an observation.
fn column_types(
    connection: &mut (impl Connection + ?Sized),
    dialect: SqlDialect,
    table: &TableMetadata,
    options: &QueryOptions,
    observations: &mut Vec<Observation>,
) -> Result<(usize, Vec<(String, DataType)>)> {
    match sql::run(connection, &sql::columns(dialect, table), options) {
        Ok(rows) => {
            let fields: Vec<(String, DataType)> = rows
                .schema
                .fields()
                .iter()
                .map(|field| (field.name().clone(), field.data_type().clone()))
                .collect();
            Ok((fields.len(), fields))
        }
        Err(Error::Conversion { .. }) => {
            let mut fields = Vec::with_capacity(table.columns.len());
            for column in &table.columns {
                let statement = sql::column_probe(dialect, &table.id, &column.name);
                let probed = sql::run(connection, &statement, options).and_then(|rows| {
                    rows.schema
                        .fields()
                        .first()
                        .map(|field| (field.name().clone(), field.data_type().clone()))
                        .ok_or_else(|| Error::Query {
                            message: format!("the statement returned no column: {statement}"),
                            source: None,
                        })
                });
                match probed {
                    Ok(field) => fields.push(field),
                    Err(error) => observations.push(Observation {
                        table: table.id.clone(),
                        column: Some(column.name.clone()),
                        kind: ObservationKind::ColumnSkipped,
                        reason: skipped(error)?,
                    }),
                }
            }
            Ok((table.columns.len(), fields))
        }
        Err(error) => Err(error),
    }
}

/// A column to profile: its name, declared type and Arrow type.
struct Column<'a> {
    name: &'a str,
    declared_type: Option<String>,
    data_type: &'a DataType,
}

/// Profiles one column of `table`, which has `row_count` rows.
fn profile_column(
    connection: &mut (impl Connection + ?Sized),
    dialect: SqlDialect,
    table: &TableId,
    row_count: u64,
    column: Column<'_>,
    options: &QueryOptions,
) -> Result<ColumnProfile> {
    let Column {
        name,
        declared_type,
        data_type,
    } = column;
    let kind = ColumnKind::from_data_type(data_type);
    let statement = sql::null_and_distinct_counts(dialect, table, name);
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
            let decimal = matches!(
                data_type,
                DataType::Decimal32(..)
                    | DataType::Decimal64(..)
                    | DataType::Decimal128(..)
                    | DataType::Decimal256(..)
            );
            let statement = sql::numeric_stats(dialect, table, name, decimal);
            let stats = sql::run(connection, &statement, options)?;
            let row = stats.single(&statement)?;
            min = row.cell(0)?.scalar()?;
            max = row.cell(1)?.scalar()?;
            avg = row.cell(2)?.number()?;
        }
        ColumnKind::Date => {
            let statement = sql::date_stats(dialect, table, name);
            let stats = sql::run(connection, &statement, options)?;
            let row = stats.single(&statement)?;
            min = row.cell(0)?.scalar()?;
            max = row.cell(1)?.scalar()?;
        }
        ColumnKind::Boolean | ColumnKind::Text | ColumnKind::Other => {
            let statement = sql::top_values(dialect, table, name);
            let values = sql::run(connection, &statement, options)?;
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
    use super::super::stub::{
        DENIED, FailAt, FailWith, Failure, StubConnection, UNSUPPORTED, batch, empty, int64,
        metadata, utf8,
    };
    use super::*;
    use arrow_array::{
        ArrayRef, BinaryArray, BooleanArray, Decimal128Array, Float64Array, Int64Array,
    };
    use arrow_schema::{Field, Schema};
    use std::sync::Arc;

    const DIALECTS: [SqlDialect; 4] = [
        SqlDialect::Generic,
        SqlDialect::Sqlite,
        SqlDialect::DuckDb,
        SqlDialect::Postgres,
    ];

    /// A four-row `main.users` table with one column of every kind, and the
    /// answers to every statement profiling sends for it in `dialect`.
    fn users_in(dialect: SqlDialect) -> (TableMetadata, StubConnection) {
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
        let d = dialect;
        let connection = StubConnection::new(vec![table.clone()])
            .with_dialect(dialect)
            .answer(
                sql::row_count(d, id),
                batch(vec![("row_count", int64(&[4]))]),
            )
            .answer(sql::columns(d, &table), empty(schema))
            .answer(sql::null_and_distinct_counts(d, id, "id"), counts(0, 4))
            .answer(
                sql::numeric_stats(d, id, "id", false),
                batch(vec![
                    ("min_value", int64(&[1])),
                    ("max_value", int64(&[4])),
                    ("avg_value", Arc::new(Float64Array::from(vec![2.5]))),
                ]),
            )
            .answer(sql::null_and_distinct_counts(d, id, "name"), counts(1, 2))
            .answer(
                sql::top_values(d, id, "name"),
                batch(vec![
                    ("value", utf8(&["ann", "bob"])),
                    ("value_count", int64(&[2, 1])),
                ]),
            )
            .answer(sql::null_and_distinct_counts(d, id, "price"), counts(0, 3))
            .answer(
                sql::numeric_stats(d, id, "price", true),
                batch(vec![
                    ("min_value", decimals(vec![Some(325)])),
                    ("max_value", decimals(vec![Some(142_550)])),
                    ("avg_value", Arc::new(Float64Array::from(vec![500.75]))),
                ]),
            )
            .answer(sql::null_and_distinct_counts(d, id, "signup"), counts(2, 2))
            .answer(
                sql::date_stats(d, id, "signup"),
                batch(vec![
                    ("min_value", utf8(&["2025-01-10"])),
                    ("max_value", utf8(&["2025-02-01"])),
                ]),
            )
            .answer(sql::null_and_distinct_counts(d, id, "active"), counts(0, 2))
            .answer(
                sql::top_values(d, id, "active"),
                batch(vec![
                    ("value", utf8(&["true", "false"])),
                    ("value_count", int64(&[3, 1])),
                ]),
            )
            .answer(sql::null_and_distinct_counts(d, id, "extra"), counts(4, 0))
            .answer(
                sql::top_values(d, id, "extra"),
                batch(vec![("value", utf8(&[])), ("value_count", int64(&[]))]),
            );
        (table, connection)
    }

    /// [`users_in`] the generic dialect.
    fn users() -> (TableMetadata, StubConnection) {
        users_in(SqlDialect::Generic)
    }

    /// The only profile of `report`, which has no observation.
    fn only_profile(report: ProfileReport) -> TableProfile {
        assert!(report.observations.is_empty(), "{report:?}");
        let [profile] = <[TableProfile; 1]>::try_from(report.profiles).unwrap();
        profile
    }

    fn column_names(profile: &TableProfile) -> Vec<&str> {
        profile.columns.iter().map(|c| c.name.as_str()).collect()
    }

    #[test]
    fn profiling_reads_every_statistic_of_every_kind() {
        let (table, mut connection) = users();
        let options = QueryOptions::default();
        let profile = only_profile(profile_table(&mut connection, &table, &options).unwrap());

        assert_eq!(profile.table, table.id);
        assert_eq!(profile.row_count, 4);
        assert_eq!(profile.column_count, 6);
        assert_eq!(
            column_names(&profile),
            ["id", "name", "price", "signup", "active", "extra"]
        );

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

    /// Every dialect profiles the table to the same result with its own
    /// statements, in the same order.
    #[test]
    fn every_dialect_sends_its_own_statements() {
        let (table, mut generic) = users();
        let expected =
            only_profile(profile_table(&mut generic, &table, &QueryOptions::default()).unwrap());
        let generic = generic.executed();
        assert_eq!(generic.len(), 14);

        for dialect in DIALECTS {
            let (table, mut connection) = users_in(dialect);
            let report = profile_table(&mut connection, &table, &QueryOptions::default()).unwrap();
            assert_eq!(only_profile(report), expected, "{dialect:?}");
            let executed = connection.executed();
            assert_eq!(executed.len(), generic.len(), "{dialect:?}");
            let sent = |text: &str| executed.iter().any(|sql| sql.contains(text));
            match dialect {
                SqlDialect::Generic | SqlDialect::DuckDb => {
                    assert_eq!(executed, generic, "{dialect:?}");
                    assert_eq!(executed[1], "SELECT * FROM \"main\".\"users\" LIMIT 0");
                    assert_eq!(
                        executed[3],
                        "SELECT MIN(\"id\") AS min_value, MAX(\"id\") AS max_value, \
                         AVG(\"id\") AS avg_value FROM \"main\".\"users\" WHERE \"id\" IS NOT \
                         NULL"
                    );
                }
                SqlDialect::Postgres => {
                    assert!(sent("CAST(AVG(\"id\") AS DOUBLE PRECISION) AS avg_value"));
                    assert!(sent("CAST(MIN(\"price\") AS TEXT) AS min_value"));
                    assert!(sent("CAST(MAX(\"price\") AS TEXT) AS max_value"));
                    assert!(!sent("CAST(MIN(\"id\")"));
                    assert!(sent(
                        "SELECT CAST(\"name\" AS VARCHAR) COLLATE \"C\" AS value"
                    ));
                    assert!(!sent("AVG(\"id\") AS avg_value FROM"));
                }
                SqlDialect::Sqlite => {
                    assert!(
                        executed[1].starts_with(
                            "SELECT (SELECT \"id\" FROM \"main\".\"users\" WHERE \"id\" IS NOT \
                             NULL LIMIT 1) AS \"id\", "
                        ),
                        "{}",
                        executed[1]
                    );
                    assert!(!executed[1].contains("LIMIT 0"));
                    assert!(sent(
                        "CASE WHEN typeof(\"extra\") = 'blob' THEN hex(\"extra\") ELSE \
                         CAST(\"extra\" AS TEXT) END AS value"
                    ));
                    assert!(sent("CAST(MIN(\"signup\") AS TEXT) AS min_value"));
                    assert!(!sent("VARCHAR"));
                }
            }
        }
    }

    #[test]
    fn profile_discovers_every_table_in_order() {
        let (users, connection) = users();
        let empty_table = metadata("empty", &[("x", "BIGINT")]);
        let id = &empty_table.id;
        let generic = SqlDialect::Generic;
        let mut connection = connection
            .with_tables(vec![users.clone(), empty_table.clone()])
            .answer(
                sql::row_count(generic, id),
                batch(vec![("row_count", int64(&[0]))]),
            )
            .answer(
                sql::columns(generic, &empty_table),
                empty(Arc::new(Schema::new(vec![Field::new(
                    "x",
                    DataType::Int64,
                    true,
                )]))),
            )
            .answer(
                sql::null_and_distinct_counts(generic, id, "x"),
                batch(vec![
                    ("null_count", int64(&[0])),
                    ("distinct_count", int64(&[0])),
                ]),
            )
            .answer(
                sql::numeric_stats(generic, id, "x", false),
                batch(vec![
                    (
                        "min_value",
                        Arc::new(Int64Array::from(vec![None])) as ArrayRef,
                    ),
                    ("max_value", Arc::new(Int64Array::from(vec![None]))),
                    ("avg_value", Arc::new(Float64Array::from(vec![None]))),
                ]),
            );

        let report = profile(&mut connection, &QueryOptions::default()).unwrap();
        assert!(report.observations.is_empty());
        let profiles = report.profiles;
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
        let tables: Vec<&str> = reversed.profiles.iter().map(|p| p.table.name()).collect();
        assert_eq!(tables, ["empty", "users"]);
    }

    #[test]
    fn null_percent_divides_before_it_multiplies() {
        assert_eq!(null_percent(0, 0), 0.0);
        assert_eq!(null_percent(1, 3), (1.0 / 3.0) * 100.0);
        assert_eq!(null_percent(3, 3), 100.0);
    }

    /// The single observation of `report`, about `column` of `users`.
    fn column_observation(report: &ProfileReport, column: &str) -> String {
        let [observation] = report.observations.as_slice() else {
            panic!("{report:?}");
        };
        assert_eq!(observation.table.name(), "users");
        assert_eq!(observation.column.as_deref(), Some(column));
        assert_eq!(observation.kind, ObservationKind::ColumnSkipped);
        observation.reason.clone()
    }

    #[test]
    fn an_unsupported_statistic_type_leaves_the_column_out_with_an_observation() {
        let (table, connection) = users();
        let mut connection = connection.answer(
            sql::numeric_stats(SqlDialect::Generic, &table.id, "id", false),
            batch(vec![
                (
                    "min_value",
                    Arc::new(BinaryArray::from(vec![b"1".as_slice()])) as ArrayRef,
                ),
                ("max_value", int64(&[4])),
                ("avg_value", Arc::new(Float64Array::from(vec![2.5]))),
            ]),
        );
        let report = profile_table(&mut connection, &table, &QueryOptions::default()).unwrap();
        let reason = column_observation(&report, "id");
        assert!(
            reason.starts_with("cannot convert column `min_value`: "),
            "{reason}"
        );
        let profile = &report.profiles[0];
        assert_eq!(profile.column_count, 6);
        assert_eq!(
            column_names(profile),
            ["name", "price", "signup", "active", "extra"]
        );

        let (table, connection) = users();
        let mut connection = connection.answer(
            sql::top_values(SqlDialect::Generic, &table.id, "active"),
            batch(vec![
                (
                    "value",
                    Arc::new(BooleanArray::from(vec![true])) as ArrayRef,
                ),
                ("value_count", int64(&[3])),
            ]),
        );
        let report = profile_table(&mut connection, &table, &QueryOptions::default()).unwrap();
        let reason = column_observation(&report, "active");
        assert!(reason.contains("`value`"), "{reason}");
        assert_eq!(report.profiles[0].column_count, 6);
        assert_eq!(
            column_names(&report.profiles[0]),
            ["id", "name", "price", "signup", "extra"]
        );
    }

    /// A query or conversion error of any statement of a column leaves only that
    /// column out, with an observation carrying the engine's message.
    #[test]
    fn a_failing_column_statement_leaves_the_column_out_with_an_observation() {
        let (table, mut connection) = users();
        profile_table(&mut connection, &table, &QueryOptions::default()).unwrap();
        // Every statement after the row count and the columns belongs to one
        // column.
        let statements = connection.executed();
        for statement in &statements[2..] {
            for with in [FailWith::Query, FailWith::Conversion] {
                for at in [FailAt::Execute, FailAt::Stream] {
                    let (table, connection) = users();
                    let mut connection = connection.failing(statement, Failure::new(at, with));
                    let report =
                        profile_table(&mut connection, &table, &QueryOptions::default()).unwrap();
                    let column = report.observations[0].column.clone().unwrap();
                    let reason = column_observation(&report, &column);
                    assert!(statement.contains(&format!("\"{column}\"")), "{statement}");
                    match with {
                        FailWith::Query => assert_eq!(reason, UNSUPPORTED),
                        _ => assert!(reason.starts_with("cannot convert column `value`")),
                    }
                    let profile = &report.profiles[0];
                    assert_eq!(profile.column_count, 6);
                    assert_eq!(profile.columns.len(), 5);
                    assert!(!column_names(profile).contains(&column.as_str()));
                }
            }
        }
    }

    /// A permission error of any statement of a table gives one table
    /// observation and no profile, and the next table is still profiled.
    #[test]
    fn a_permission_error_of_any_statement_skips_the_table_with_one_observation() {
        let (table, mut connection) = users();
        profile_table(&mut connection, &table, &QueryOptions::default()).unwrap();
        let statements = connection.executed();
        let (other, _) = users();

        for statement in &statements {
            for at in [FailAt::Execute, FailAt::Stream] {
                let (table, connection) = users();
                let mut connection =
                    connection.failing(statement, Failure::new(at, FailWith::PermissionDenied));
                let report =
                    profile_table(&mut connection, &table, &QueryOptions::default()).unwrap();
                assert!(report.profiles.is_empty(), "{statement}: {report:?}");
                assert_eq!(
                    report.observations,
                    [Observation {
                        table: table.id.clone(),
                        column: None,
                        kind: ObservationKind::PermissionDenied,
                        reason: DENIED.to_string(),
                    }],
                    "{statement}"
                );
            }
        }

        // The denied table is reported and the next one is still profiled.
        let denied = metadata("secrets", &[("token", "VARCHAR")]);
        let (_, connection) = users();
        let mut connection = connection.failing(
            &sql::row_count(SqlDialect::Generic, &denied.id),
            Failure::new(FailAt::Execute, FailWith::PermissionDenied),
        );
        let report =
            profile_tables(&mut connection, [&denied, &other], &QueryOptions::default()).unwrap();
        let names: Vec<&str> = report.profiles.iter().map(|p| p.table.name()).collect();
        assert_eq!(names, ["users"]);
        assert_eq!(report.observations.len(), 1);
        assert_eq!(report.observations[0].table, denied.id);
        assert_eq!(
            report.observations[0].kind,
            ObservationKind::PermissionDenied
        );
        assert_eq!(
            ObservationKind::PermissionDenied.as_str(),
            "permission-denied"
        );
        assert_eq!(ObservationKind::ColumnSkipped.as_str(), "column-skipped");
    }

    /// When the statement that reads every column cannot be converted, each
    /// column is read on its own and only the one that fails is left out.
    #[test]
    fn a_columns_statement_that_cannot_be_converted_falls_back_to_one_probe_per_column() {
        for dialect in DIALECTS {
            let table = metadata(
                "users",
                &[("id", "BIGINT"), ("notes", ""), ("name", "TEXT")],
            );
            let id = &table.id;
            let probe = |column: &str, data_type: DataType| {
                empty(Arc::new(Schema::new(vec![Field::new(
                    column, data_type, true,
                )])))
            };
            let mut connection = StubConnection::new(vec![table.clone()])
                .with_dialect(dialect)
                .answer(
                    sql::row_count(dialect, id),
                    batch(vec![("row_count", int64(&[2]))]),
                )
                .failing(
                    &sql::columns(dialect, &table),
                    Failure::new(FailAt::Execute, FailWith::Conversion),
                )
                .answer(
                    sql::column_probe(dialect, id, "id"),
                    probe("id", DataType::Int64),
                )
                .failing(
                    &sql::column_probe(dialect, id, "notes"),
                    Failure::new(FailAt::Execute, FailWith::Conversion),
                )
                .answer(
                    sql::column_probe(dialect, id, "name"),
                    probe("name", DataType::Utf8),
                )
                .answer(
                    sql::null_and_distinct_counts(dialect, id, "id"),
                    batch(vec![
                        ("null_count", int64(&[0])),
                        ("distinct_count", int64(&[2])),
                    ]),
                )
                .answer(
                    sql::numeric_stats(dialect, id, "id", false),
                    batch(vec![
                        ("min_value", int64(&[1])),
                        ("max_value", int64(&[2])),
                        ("avg_value", Arc::new(Float64Array::from(vec![1.5]))),
                    ]),
                )
                .answer(
                    sql::null_and_distinct_counts(dialect, id, "name"),
                    batch(vec![
                        ("null_count", int64(&[0])),
                        ("distinct_count", int64(&[1])),
                    ]),
                )
                .answer(
                    sql::top_values(dialect, id, "name"),
                    batch(vec![
                        ("value", utf8(&["ann"])),
                        ("value_count", int64(&[2])),
                    ]),
                );

            let report = profile_table(&mut connection, &table, &QueryOptions::default()).unwrap();
            let profile = &report.profiles[0];
            assert_eq!(profile.column_count, 3, "{dialect:?}");
            assert_eq!(column_names(profile), ["id", "name"]);
            assert_eq!(profile.columns[0].kind, ColumnKind::Numeric);
            assert_eq!(profile.columns[1].kind, ColumnKind::Text);
            let [observation] = report.observations.as_slice() else {
                panic!("{report:?}");
            };
            assert_eq!(observation.column.as_deref(), Some("notes"));
            assert_eq!(observation.kind, ObservationKind::ColumnSkipped);
        }
    }

    /// A query error of the columns statement or of the row count is not an
    /// observation: only a conversion error of the columns statement falls back
    /// to probes.
    #[test]
    fn a_query_error_of_a_table_statement_is_returned_unchanged() {
        let (table, mut connection) = users();
        profile_table(&mut connection, &table, &QueryOptions::default()).unwrap();
        for statement in &connection.executed()[..2] {
            let (table, connection) = users();
            let mut connection =
                connection.failing(statement, Failure::new(FailAt::Execute, FailWith::Query));
            let error = profile_table(&mut connection, &table, &QueryOptions::default())
                .err()
                .unwrap();
            assert!(
                Failure::new(FailAt::Execute, FailWith::Query).produced(&error),
                "{statement}: {error:?}"
            );
        }
    }

    #[test]
    fn every_failure_of_every_statement_is_returned_unchanged() {
        for dialect in DIALECTS {
            let (table, mut connection) = users_in(dialect);
            profile_table(&mut connection, &table, &QueryOptions::default()).unwrap();
            let statements = connection.executed();
            assert_eq!(statements.len(), 14);

            for statement in &statements {
                for failure in Failure::ALL {
                    let (table, connection) = users_in(dialect);
                    let mut connection = connection.failing(statement, failure);
                    let error = profile_table(&mut connection, &table, &QueryOptions::default())
                        .err()
                        .unwrap();
                    assert!(
                        failure.produced(&error),
                        "{dialect:?} {failure:?} {statement}: {error:?}"
                    );

                    let error = profile(&mut connection, &QueryOptions::default())
                        .err()
                        .unwrap();
                    assert!(
                        failure.produced(&error),
                        "{dialect:?} {failure:?} {statement}: {error:?}"
                    );
                }
            }
        }
    }
}
