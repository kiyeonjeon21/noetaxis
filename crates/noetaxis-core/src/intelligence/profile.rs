//! Column profiling: row counts, null and distinct counts, ranges and top values.
//!
//! The statements, the statistics each kind gets and the rule that tells an
//! error from an observation are documented on the [`intelligence`](super)
//! module.

use arrow_schema::DataType;

use super::kind::ColumnKind;
use super::sql::{self, Sampling, TableScope};
use crate::connector::{Connection, SqlDialect};
use crate::error::{Error, Result};
use crate::ident::TableId;
use crate::metadata::TableMetadata;
use crate::stream::QueryOptions;

/// The default [`ProfileOptions::row_budget`]: one million rows.
pub const DEFAULT_ROW_BUDGET: u64 = 1_000_000;

/// How much of each table profiling reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProfileOptions {
    /// The most rows profiling reads from one table: a table with more rows is
    /// profiled on a sample of at most this many rows.
    pub row_budget: u64,
}

impl Default for ProfileOptions {
    /// A row budget of [`DEFAULT_ROW_BUDGET`].
    fn default() -> Self {
        Self {
            row_budget: DEFAULT_ROW_BUDGET,
        }
    }
}

/// How a statistic was obtained.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Exactness {
    /// Read from every row of the table.
    Exact,
    /// Read from a sample of the table, and describing the sample unscaled.
    Sampled,
    /// Estimated: the engine's estimate of the row count, or a lower bound of
    /// it.
    Estimated,
}

impl Exactness {
    /// `exact`, `sampled` or `estimated`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Sampled => "sampled",
            Self::Estimated => "estimated",
        }
    }
}

/// How each statistic of a [`ColumnProfile`] was obtained.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ColumnExactness {
    /// Of [`ColumnProfile::null_count`] and the null percent derived from it.
    pub null_count: Exactness,
    /// Of [`ColumnProfile::distinct_count`].
    pub distinct_count: Exactness,
    /// Of [`ColumnProfile::min`].
    pub min: Exactness,
    /// Of [`ColumnProfile::max`].
    pub max: Exactness,
    /// Of [`ColumnProfile::avg`].
    pub avg: Exactness,
    /// Of [`ColumnProfile::top_values`].
    pub top_values: Exactness,
}

impl ColumnExactness {
    /// Every statistic obtained as `exactness`.
    pub const fn all(exactness: Exactness) -> Self {
        Self {
            null_count: exactness,
            distinct_count: exactness,
            min: exactness,
            max: exactness,
            avg: exactness,
            top_values: exactness,
        }
    }
}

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

/// A table or column that profiling could not read, or that relationship
/// discovery could not report, and why, reported instead of failing the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    /// The table, with its schema.
    pub table: TableId,
    /// The column, or `None` when the observation is about the whole table.
    pub column: Option<String>,
    /// What was observed.
    pub kind: ObservationKind,
    /// The engine's message naming what failed, or for an observation of
    /// discovery what it could not report and why; it never holds a location
    /// or a credential.
    pub reason: String,
}

/// What an [`Observation`] reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ObservationKind {
    /// The connection's role may not read the table, so it has no profile.
    PermissionDenied,
    /// A statement of the column was refused for the column's type or
    /// returned a value that cannot be read, so the column is left out of its
    /// table's profile.
    ColumnSkipped,
    /// A declared foreign key of the table has more than one column, so it is
    /// not reported as a relationship.
    CompositeForeignKey,
    /// A declared foreign key of the table references, or is declared on, a
    /// table or column that has no profile, so it is not reported as a
    /// relationship.
    ForeignKeyUnprofiled,
    /// The table has the bare name of another profiled table, so relationship
    /// keys, which name tables by their bare name, cannot tell the two apart.
    AmbiguousTableName,
}

impl ObservationKind {
    /// `permission-denied`, `column-skipped`, `composite-foreign-key`,
    /// `foreign-key-unprofiled` or `ambiguous-table-name`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PermissionDenied => "permission-denied",
            Self::ColumnSkipped => "column-skipped",
            Self::CompositeForeignKey => "composite-foreign-key",
            Self::ForeignKeyUnprofiled => "foreign-key-unprofiled",
            Self::AmbiguousTableName => "ambiguous-table-name",
        }
    }
}

/// The profile of one table.
///
/// A table of at most [`ProfileOptions::row_budget`] rows is read whole: its
/// row count and every statistic are [`Exactness::Exact`], and it has no
/// sample.
/// A larger table is read through the sample of [`sampling`](Self::sampling):
/// its row count is [`Exactness::Estimated`], every column statistic is
/// [`Exactness::Sampled`], and [`sample_size`](Self::sample_size) is the
/// number of rows of the sample.
#[derive(Debug, Clone, PartialEq)]
pub struct TableProfile {
    /// The profiled table, with its schema.
    pub table: TableId,
    /// The number of rows: exact, or for a sampled table the engine's estimate
    /// when it is above the budget, and otherwise the budget plus one, a lower
    /// bound.
    pub row_count: u64,
    /// How the row count was obtained.
    pub row_count_exactness: Exactness,
    /// The number of rows of the sample the column statistics describe, or
    /// `None` when the table was read whole.
    pub sample_size: Option<u64>,
    /// How the sample was read, or `None` when the table was read whole.
    pub sampling: Option<Sampling>,
    /// The number of columns of the table, including any column left out of
    /// `columns` because of an observation.
    pub column_count: usize,
    /// The profile of every column that was read, in the order of the table's
    /// result schema.
    pub columns: Vec<ColumnProfile>,
}

impl TableProfile {
    /// The rows of the table the profile describes, which every later
    /// statement about the table reads: the whole table, or its sample.
    pub fn scope(&self) -> TableScope<'_> {
        TableScope {
            table: &self.table,
            sampling: self.sampling,
        }
    }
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
    /// `(null_count / row_count) * 100`, and 0 for an empty table; for a
    /// sampled table, `(null_count / sample_size) * 100`, and 0 for an empty
    /// sample.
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
    /// How each statistic was obtained.
    pub exactness: ColumnExactness,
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
/// order, each within the row budget of `profile_options`.
///
/// Every error that is not an observation is returned unchanged; see the
/// [`intelligence`](super) module.
pub fn profile(
    connection: &mut (impl Connection + ?Sized),
    options: &QueryOptions,
    profile_options: &ProfileOptions,
) -> Result<ProfileReport> {
    let metadata = connection.discover()?;
    profile_tables(connection, metadata.tables(), options, profile_options)
}

/// Profiles `tables`, in the given order, each within the row budget of
/// `profile_options`.
///
/// Every error that is not an observation is returned unchanged; see the
/// [`intelligence`](super) module.
pub fn profile_tables<'a>(
    connection: &mut (impl Connection + ?Sized),
    tables: impl IntoIterator<Item = &'a TableMetadata>,
    options: &QueryOptions,
    profile_options: &ProfileOptions,
) -> Result<ProfileReport> {
    let mut report = ProfileReport::default();
    for table in tables {
        report.extend(profile_table(connection, table, options, profile_options)?);
    }
    Ok(report)
}

/// Profiles one table within the row budget of `profile_options`: the report
/// holds its profile, or no profile and one observation when the connection's
/// role may not read it.
///
/// A bounded count reads at most one row more than the budget.
/// A table within the budget is profiled whole; a larger one on a sample of at
/// most the budget's rows, which every later statement about it reads; see
/// [`TableProfile`].
/// The columns and their kinds come from the result schema of the table, and
/// each column's declared type from `table`.
/// Every error that is not an observation is returned unchanged; see the
/// [`intelligence`](super) module.
pub fn profile_table(
    connection: &mut (impl Connection + ?Sized),
    table: &TableMetadata,
    options: &QueryOptions,
    profile_options: &ProfileOptions,
) -> Result<ProfileReport> {
    let mut observations = Vec::new();
    match profile_readable(
        connection,
        table,
        options,
        profile_options,
        &mut observations,
    ) {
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
    profile_options: &ProfileOptions,
    observations: &mut Vec<Observation>,
) -> Result<TableProfile> {
    let dialect = connection.dialect();
    let budget = profile_options.row_budget;
    let statement = sql::bounded_row_count(dialect, &table.id, budget.saturating_add(1));
    let counted = sql::run(connection, &statement, options)?
        .single(&statement)?
        .cell(0)?
        .count()?;
    let extent = if counted <= budget {
        Extent {
            row_count: counted,
            row_count_exactness: Exactness::Exact,
            sample_size: None,
            sampling: None,
        }
    } else {
        sample(connection, dialect, &table.id, budget, counted, options)?
    };
    let scope = TableScope {
        table: &table.id,
        sampling: extent.sampling,
    };
    let read = Read {
        rows: extent.sample_size.unwrap_or(extent.row_count),
        exactness: ColumnExactness::all(if extent.sampling.is_some() {
            Exactness::Sampled
        } else {
            Exactness::Exact
        }),
    };
    let (column_count, fields) =
        column_types(connection, dialect, table, scope, options, observations)?;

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
        match profile_column(connection, dialect, scope, read, column, options) {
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
        row_count: extent.row_count,
        row_count_exactness: extent.row_count_exactness,
        sample_size: extent.sample_size,
        sampling: extent.sampling,
        column_count,
        columns,
    })
}

/// How much of a table profiling reads, and its row count.
struct Extent {
    row_count: u64,
    row_count_exactness: Exactness,
    sample_size: Option<u64>,
    sampling: Option<Sampling>,
}

/// The sample of at most `budget` rows of `table`, which has at least
/// `lower_bound` rows, more than the budget.
///
/// The row count is the engine's estimate, read by [`sql::row_estimate`], when
/// it is above the budget, and `lower_bound` otherwise; the sample size is
/// counted on the sample.
fn sample(
    connection: &mut (impl Connection + ?Sized),
    dialect: SqlDialect,
    table: &TableId,
    budget: u64,
    lower_bound: u64,
    options: &QueryOptions,
) -> Result<Extent> {
    let estimate = match sql::row_estimate(dialect, table) {
        Some(statement) => match sql::run(connection, &statement, options)?.iter().next() {
            Some(row) => row.cell(0)?.number()?,
            None => None,
        },
        None => None,
    };
    let sampling = sql::sampling(dialect, budget, estimate);
    let statement = sql::row_count(dialect, TableScope::sampled(table, sampling));
    let sample_size = sql::run(connection, &statement, options)?
        .single(&statement)?
        .cell(0)?
        .count()?;
    let row_count = estimate
        .map(|estimate| estimate.round() as u64)
        .filter(|estimate| *estimate > budget)
        .unwrap_or(lower_bound);
    Ok(Extent {
        row_count,
        row_count_exactness: Exactness::Estimated,
        sample_size: Some(sample_size),
        sampling: Some(sampling),
    })
}

/// The reason a column is left out for `error`: the message of
/// [`Error::TypeMismatch`] or the text of [`Error::Conversion`], which mean
/// the column cannot be aggregated or read; any other error is returned,
/// [`Error::Query`] included, since it may report a resource the session ran
/// out of, such as DuckDB's memory limit.
fn skipped(error: Error) -> Result<String> {
    match error {
        Error::TypeMismatch { message, .. } => Ok(message),
        error @ Error::Conversion { .. } => Ok(error.to_string()),
        error => Err(error),
    }
}

/// The number of columns of `table`, and the name and Arrow type of every
/// column that can be read, in result order.
///
/// When the statement that reads every column fails with
/// [`Error::Conversion`], each column `table` lists is read on its own, and
/// one that fails with [`Error::TypeMismatch`] or [`Error::Conversion`] is left
/// out with an observation.
fn column_types(
    connection: &mut (impl Connection + ?Sized),
    dialect: SqlDialect,
    table: &TableMetadata,
    scope: TableScope<'_>,
    options: &QueryOptions,
    observations: &mut Vec<Observation>,
) -> Result<(usize, Vec<(String, DataType)>)> {
    match sql::run(
        connection,
        &sql::columns(dialect, scope, &table.columns),
        options,
    ) {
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
                let statement = sql::column_probe(dialect, scope, &column.name);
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

/// The rows the column statements of a table read: how many, and the
/// exactness of the statistics read from them.
#[derive(Clone, Copy)]
struct Read {
    rows: u64,
    exactness: ColumnExactness,
}

/// Profiles one column of `table`, reading the rows of `read`.
fn profile_column(
    connection: &mut (impl Connection + ?Sized),
    dialect: SqlDialect,
    table: TableScope<'_>,
    read: Read,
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
        null_percent: null_percent(null_count, read.rows),
        distinct_count,
        min,
        max,
        avg,
        top_values,
        exactness: read.exactness,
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

    /// The default profile options.
    const DEFAULT: ProfileOptions = ProfileOptions {
        row_budget: DEFAULT_ROW_BUDGET,
    };

    /// The limit of the bounded count under the default budget.
    const BOUND: u64 = DEFAULT_ROW_BUDGET + 1;

    const DIALECTS: [SqlDialect; 4] = [
        SqlDialect::Generic,
        SqlDialect::Sqlite,
        SqlDialect::DuckDb,
        SqlDialect::Postgres,
    ];

    /// A four-row `main.users` table with one column of every kind, and the
    /// answers to every statement profiling sends for it in `dialect` under the
    /// default budget.
    fn users_in(dialect: SqlDialect) -> (TableMetadata, StubConnection) {
        users_read(dialect, DEFAULT_ROW_BUDGET, None)
    }

    /// The `main.users` table of [`users_in`] and the answers to every
    /// statement profiling sends for it in `dialect` under `budget`.
    ///
    /// With no `sampling`, the bounded count gives its four rows.
    /// With `sampling`, the bounded count gives one row past the budget, the
    /// sample that `sampling` reads holds the four rows, and every column
    /// statement reads the sample; a PostgreSQL estimate is for the test to
    /// answer.
    fn users_read(
        dialect: SqlDialect,
        budget: u64,
        sampling: Option<Sampling>,
    ) -> (TableMetadata, StubConnection) {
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
        let scope = TableScope {
            table: id,
            sampling,
        };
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
        let counted = if sampling.is_some() { budget + 1 } else { 4 };
        let connection = StubConnection::new(vec![table.clone()])
            .with_dialect(dialect)
            .answer(
                sql::bounded_row_count(d, id, budget + 1),
                batch(vec![("row_count", int64(&[counted.try_into().unwrap()]))]),
            )
            .answer(
                sql::row_count(d, scope),
                batch(vec![("row_count", int64(&[4]))]),
            )
            .answer(sql::columns(d, scope, &table.columns), empty(schema))
            .answer(sql::null_and_distinct_counts(d, scope, "id"), counts(0, 4))
            .answer(
                sql::numeric_stats(d, scope, "id", false),
                batch(vec![
                    ("min_value", int64(&[1])),
                    ("max_value", int64(&[4])),
                    ("avg_value", Arc::new(Float64Array::from(vec![2.5]))),
                ]),
            )
            .answer(
                sql::null_and_distinct_counts(d, scope, "name"),
                counts(1, 2),
            )
            .answer(
                sql::top_values(d, scope, "name"),
                batch(vec![
                    ("value", utf8(&["ann", "bob"])),
                    ("value_count", int64(&[2, 1])),
                ]),
            )
            .answer(
                sql::null_and_distinct_counts(d, scope, "price"),
                counts(0, 3),
            )
            .answer(
                sql::numeric_stats(d, scope, "price", true),
                batch(vec![
                    ("min_value", decimals(vec![Some(325)])),
                    ("max_value", decimals(vec![Some(142_550)])),
                    ("avg_value", Arc::new(Float64Array::from(vec![500.75]))),
                ]),
            )
            .answer(
                sql::null_and_distinct_counts(d, scope, "signup"),
                counts(2, 2),
            )
            .answer(
                sql::date_stats(d, scope, "signup"),
                batch(vec![
                    ("min_value", utf8(&["2025-01-10"])),
                    ("max_value", utf8(&["2025-02-01"])),
                ]),
            )
            .answer(
                sql::null_and_distinct_counts(d, scope, "active"),
                counts(0, 2),
            )
            .answer(
                sql::top_values(d, scope, "active"),
                batch(vec![
                    ("value", utf8(&["true", "false"])),
                    ("value_count", int64(&[3, 1])),
                ]),
            )
            .answer(
                sql::null_and_distinct_counts(d, scope, "extra"),
                counts(4, 0),
            )
            .answer(
                sql::top_values(d, scope, "extra"),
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
        let profile =
            only_profile(profile_table(&mut connection, &table, &options, &DEFAULT).unwrap());

        assert_eq!(profile.table, table.id);
        assert_eq!(profile.row_count, 4);
        assert_eq!(profile.column_count, 6);
        // Under the default budget, the table is read whole and exactly.
        assert_eq!(profile.row_count_exactness, Exactness::Exact);
        assert_eq!((profile.sample_size, profile.sampling), (None, None));
        assert_eq!(profile.scope(), TableScope::whole(&table.id));
        assert!(
            profile
                .columns
                .iter()
                .all(|column| column.exactness == ColumnExactness::all(Exactness::Exact))
        );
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
        let expected = only_profile(
            profile_table(&mut generic, &table, &QueryOptions::default(), &DEFAULT).unwrap(),
        );
        let generic = generic.executed();
        assert_eq!(generic.len(), 14);

        for dialect in DIALECTS {
            let (table, mut connection) = users_in(dialect);
            let report =
                profile_table(&mut connection, &table, &QueryOptions::default(), &DEFAULT).unwrap();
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

    /// The budget of the sampling tests: the four rows of `users` fit a sample
    /// of this size, and the bounded count reads one row more.
    const SMALL: ProfileOptions = ProfileOptions { row_budget: 4 };

    /// Asserts that every reference to `main.users` in `statements` is the
    /// bounded count, which reads one row past the budget of [`SMALL`], or reads
    /// the sample of `clause`.
    fn assert_every_read_is_bounded(statements: &[String], clause: &str) {
        let table = "\"main\".\"users\"";
        let bounded = " LIMIT 5) AS bounded";
        let sampled = format!(" {clause}) AS sampled");
        for statement in statements {
            for (at, _) in statement.match_indices(table) {
                let rest = &statement[at + table.len()..];
                assert!(
                    rest.starts_with(bounded) || rest.starts_with(&sampled),
                    "{statement}"
                );
            }
        }
        assert_eq!(
            statements
                .iter()
                .filter(|statement| statement.contains(bounded))
                .count(),
            1
        );
    }

    /// The answer to the PostgreSQL row estimate: one row of `estimate`, or no
    /// row, as for a view.
    fn estimate(estimate: Option<f64>) -> arrow_array::RecordBatch {
        match estimate {
            Some(estimate) => batch(vec![(
                "estimate",
                Arc::new(Float64Array::from(vec![estimate])) as ArrayRef,
            )]),
            None => empty(Arc::new(Schema::new(vec![Field::new(
                "estimate",
                DataType::Float64,
                true,
            )]))),
        }
    }

    /// A sampling case: the dialect, the PostgreSQL estimate it answers, the
    /// sampling it expects, its clause, and the row count it reports.
    struct SampleCase {
        dialect: SqlDialect,
        estimate: Option<Option<f64>>,
        sampling: Sampling,
        clause: &'static str,
        row_count: u64,
    }

    fn sample_cases() -> Vec<SampleCase> {
        let limit = Sampling::Limit { rows: 4 };
        let postgres = |estimate, sampling, clause, row_count| SampleCase {
            dialect: SqlDialect::Postgres,
            estimate: Some(estimate),
            sampling,
            clause,
            row_count,
        };
        vec![
            SampleCase {
                dialect: SqlDialect::Generic,
                estimate: None,
                sampling: limit,
                clause: "LIMIT 4",
                row_count: 5,
            },
            SampleCase {
                dialect: SqlDialect::Sqlite,
                estimate: None,
                sampling: limit,
                clause: "LIMIT 4",
                row_count: 5,
            },
            SampleCase {
                dialect: SqlDialect::DuckDb,
                estimate: None,
                sampling: Sampling::Reservoir { rows: 4 },
                clause: "USING SAMPLE reservoir(4 ROWS) REPEATABLE (1)",
                row_count: 5,
            },
            // The estimate is above the budget, so it is the row count.
            postgres(
                Some(2500.0),
                Sampling::Bernoulli {
                    percent: 0.16,
                    rows: 4,
                },
                "TABLESAMPLE BERNOULLI(0.16) REPEATABLE(1) LIMIT 4",
                2500,
            ),
            // A stale estimate under the budget samples every row, and the row
            // count is the lower bound.
            postgres(
                Some(3.0),
                Sampling::Bernoulli {
                    percent: 100.0,
                    rows: 4,
                },
                "TABLESAMPLE BERNOULLI(100) REPEATABLE(1) LIMIT 4",
                5,
            ),
            // A table never analyzed, and a view, which has no estimate.
            postgres(Some(-1.0), limit, "LIMIT 4", 5),
            postgres(None, limit, "LIMIT 4", 5),
        ]
    }

    /// The `users` table of [`users_read`] for `case`, with its estimate
    /// answered.
    fn sampled_users(case: &SampleCase) -> (TableMetadata, StubConnection) {
        let (table, connection) = users_read(case.dialect, 4, Some(case.sampling));
        let connection = match (case.estimate, sql::row_estimate(case.dialect, &table.id)) {
            (Some(answer), Some(statement)) => connection.answer(statement, estimate(answer)),
            _ => connection,
        };
        (table, connection)
    }

    /// AC-4: a table over the budget is profiled on a sample in every dialect:
    /// its row count is estimated, its statistics are sampled and describe the
    /// sample, and no statement reads the table beyond the bounded count and
    /// the sample.
    #[test]
    fn a_table_over_the_budget_is_profiled_on_a_sample() {
        let (table, mut exact) = users();
        let whole = only_profile(
            profile_table(&mut exact, &table, &QueryOptions::default(), &DEFAULT).unwrap(),
        );

        for case in sample_cases() {
            let dialect = case.dialect;
            let (table, mut connection) = sampled_users(&case);
            let profile = only_profile(
                profile_table(&mut connection, &table, &QueryOptions::default(), &SMALL).unwrap(),
            );

            assert_eq!(profile.row_count, case.row_count, "{dialect:?}");
            assert_eq!(profile.row_count_exactness, Exactness::Estimated);
            assert_eq!(profile.sample_size, Some(4));
            assert_eq!(profile.sampling, Some(case.sampling));
            assert_eq!(
                profile.scope(),
                TableScope::sampled(&table.id, case.sampling)
            );
            assert_eq!(profile.column_count, 6);
            // The sample holds the four rows, so the statistics are those of the
            // whole table, each marked as sampled.
            for (sampled, whole) in profile.columns.iter().zip(&whole.columns) {
                assert_eq!(sampled.exactness, ColumnExactness::all(Exactness::Sampled));
                assert_eq!(
                    ColumnProfile {
                        exactness: whole.exactness,
                        ..sampled.clone()
                    },
                    *whole,
                    "{dialect:?}"
                );
            }

            let executed = connection.executed();
            let estimated = usize::from(case.estimate.is_some());
            // The exact statements, the sample size and the estimate.
            assert_eq!(executed.len(), 14 + 1 + estimated, "{dialect:?}");
            assert_eq!(executed[0], sql::bounded_row_count(dialect, &table.id, 5));
            if case.estimate.is_some() {
                assert!(
                    executed[1].contains("pg_catalog.pg_class"),
                    "{}",
                    executed[1]
                );
                assert!(!executed[1].contains("\"users\""), "{}", executed[1]);
            }
            assert_eq!(
                executed[1 + estimated],
                format!(
                    "SELECT COUNT(*) AS row_count FROM (SELECT * FROM \"main\".\"users\" {}) \
                     AS sampled",
                    case.clause
                )
            );
            assert_every_read_is_bounded(&executed, case.clause);
        }
    }

    /// A sampled table's null percent divides by the sample size, not by the
    /// estimated row count.
    #[test]
    fn a_sampled_null_percent_divides_by_the_sample_size() {
        let case = sample_cases().swap_remove(3);
        assert_eq!(case.row_count, 2500);
        let (table, mut connection) = sampled_users(&case);
        let profile = only_profile(
            profile_table(&mut connection, &table, &QueryOptions::default(), &SMALL).unwrap(),
        );
        let signup = &profile.columns[3];
        assert_eq!(signup.null_count, 2);
        assert_eq!(signup.null_percent, 50.0);
    }

    /// A table of exactly the budget's rows is read whole.
    #[test]
    fn a_table_at_the_budget_is_exact() {
        let (table, mut exact) = users();
        let whole = only_profile(
            profile_table(&mut exact, &table, &QueryOptions::default(), &DEFAULT).unwrap(),
        );
        for dialect in DIALECTS {
            let (table, mut connection) = users_read(dialect, 4, None);
            let profile = only_profile(
                profile_table(&mut connection, &table, &QueryOptions::default(), &SMALL).unwrap(),
            );
            assert_eq!(profile, whole, "{dialect:?}");
            let executed = connection.executed();
            assert_eq!(executed.len(), 14);
            assert!(!executed.iter().any(|sql| sql.contains("sampled")));
        }
    }

    /// Every error of the estimate and of the sample statements ends the run,
    /// and a permission error of any of them is a table observation.
    #[test]
    fn every_failure_of_a_sampled_table_is_handled_as_for_a_whole_one() {
        for case in sample_cases() {
            let (table, mut connection) = sampled_users(&case);
            profile_table(&mut connection, &table, &QueryOptions::default(), &SMALL).unwrap();
            for statement in &connection.executed() {
                for failure in Failure::ALL {
                    let (table, connection) = sampled_users(&case);
                    let mut connection = connection.failing(statement, failure);
                    let error =
                        profile_table(&mut connection, &table, &QueryOptions::default(), &SMALL)
                            .err()
                            .unwrap();
                    assert!(
                        failure.produced(&error),
                        "{failure:?} {statement}: {error:?}"
                    );
                }
                let (table, connection) = sampled_users(&case);
                let mut connection = connection.failing(
                    statement,
                    Failure::new(FailAt::Execute, FailWith::PermissionDenied),
                );
                let report =
                    profile_table(&mut connection, &table, &QueryOptions::default(), &SMALL)
                        .unwrap();
                assert!(report.profiles.is_empty(), "{statement}");
                assert_eq!(
                    report.observations[0].kind,
                    ObservationKind::PermissionDenied
                );
            }
        }
    }

    #[test]
    fn exactness_names_its_markers() {
        assert_eq!(Exactness::Exact.as_str(), "exact");
        assert_eq!(Exactness::Sampled.as_str(), "sampled");
        assert_eq!(Exactness::Estimated.as_str(), "estimated");
        assert_eq!(ProfileOptions::default(), DEFAULT);
        assert_eq!(DEFAULT_ROW_BUDGET, 1_000_000);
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
                sql::bounded_row_count(generic, id, BOUND),
                batch(vec![("row_count", int64(&[0]))]),
            )
            .answer(
                sql::columns(generic, &empty_table.id, &empty_table.columns),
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

        let report = profile(&mut connection, &QueryOptions::default(), &DEFAULT).unwrap();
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
            &DEFAULT,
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
        let report =
            profile_table(&mut connection, &table, &QueryOptions::default(), &DEFAULT).unwrap();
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
        let report =
            profile_table(&mut connection, &table, &QueryOptions::default(), &DEFAULT).unwrap();
        let reason = column_observation(&report, "active");
        assert!(reason.contains("`value`"), "{reason}");
        assert_eq!(report.profiles[0].column_count, 6);
        assert_eq!(
            column_names(&report.profiles[0]),
            ["id", "name", "price", "signup", "extra"]
        );
    }

    /// A type mismatch or a conversion error of any statement of a column
    /// leaves only that column out, with an observation carrying the engine's
    /// message.
    #[test]
    fn a_failing_column_statement_leaves_the_column_out_with_an_observation() {
        let (table, mut connection) = users();
        profile_table(&mut connection, &table, &QueryOptions::default(), &DEFAULT).unwrap();
        // Every statement after the row count and the columns belongs to one
        // column.
        let statements = connection.executed();
        for statement in &statements[2..] {
            for with in [FailWith::TypeMismatch, FailWith::Conversion] {
                for at in [FailAt::Execute, FailAt::Stream] {
                    let (table, connection) = users();
                    let mut connection = connection.failing(statement, Failure::new(at, with));
                    let report =
                        profile_table(&mut connection, &table, &QueryOptions::default(), &DEFAULT)
                            .unwrap();
                    let column = report.observations[0].column.clone().unwrap();
                    let reason = column_observation(&report, &column);
                    assert!(statement.contains(&format!("\"{column}\"")), "{statement}");
                    match with {
                        FailWith::TypeMismatch => assert_eq!(reason, UNSUPPORTED),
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
        profile_table(&mut connection, &table, &QueryOptions::default(), &DEFAULT).unwrap();
        let statements = connection.executed();
        let (other, _) = users();

        for statement in &statements {
            for at in [FailAt::Execute, FailAt::Stream] {
                let (table, connection) = users();
                let mut connection =
                    connection.failing(statement, Failure::new(at, FailWith::PermissionDenied));
                let report =
                    profile_table(&mut connection, &table, &QueryOptions::default(), &DEFAULT)
                        .unwrap();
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
            &sql::bounded_row_count(SqlDialect::Generic, &denied.id, BOUND),
            Failure::new(FailAt::Execute, FailWith::PermissionDenied),
        );
        let report = profile_tables(
            &mut connection,
            [&denied, &other],
            &QueryOptions::default(),
            &DEFAULT,
        )
        .unwrap();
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
                    sql::bounded_row_count(dialect, id, BOUND),
                    batch(vec![("row_count", int64(&[2]))]),
                )
                .failing(
                    &sql::columns(dialect, &table.id, &table.columns),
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

            let report =
                profile_table(&mut connection, &table, &QueryOptions::default(), &DEFAULT).unwrap();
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

    /// An [`Error::Query`] of any statement of a column, such as DuckDB running
    /// out of its memory limit, ends the run unchanged with no observation and
    /// no partial profile, and so does one of a column probe.
    #[test]
    fn a_query_error_of_a_column_statement_ends_the_run() {
        let query = |at| Failure::new(at, FailWith::Query);
        for dialect in DIALECTS {
            let (table, mut connection) = users_in(dialect);
            profile_table(&mut connection, &table, &QueryOptions::default(), &DEFAULT).unwrap();
            // Every statement after the row count and the columns belongs to
            // one column.
            for statement in &connection.executed()[2..] {
                for at in [FailAt::Execute, FailAt::Stream] {
                    let (table, connection) = users_in(dialect);
                    let mut connection = connection.failing(statement, query(at));
                    let error =
                        profile_table(&mut connection, &table, &QueryOptions::default(), &DEFAULT)
                            .err()
                            .unwrap();
                    assert!(
                        query(at).produced(&error),
                        "{dialect:?} {statement}: {error:?}"
                    );
                    let error = profile(&mut connection, &QueryOptions::default(), &DEFAULT)
                        .err()
                        .unwrap();
                    assert!(
                        query(at).produced(&error),
                        "{dialect:?} {statement}: {error:?}"
                    );
                }
            }

            let table = metadata("users", &[("id", "BIGINT"), ("notes", "")]);
            let id = &table.id;
            let mut connection = StubConnection::new(vec![table.clone()])
                .with_dialect(dialect)
                .answer(
                    sql::bounded_row_count(dialect, id, BOUND),
                    batch(vec![("row_count", int64(&[2]))]),
                )
                .failing(
                    &sql::columns(dialect, id, &table.columns),
                    Failure::new(FailAt::Execute, FailWith::Conversion),
                )
                .answer(
                    sql::column_probe(dialect, id, "id"),
                    empty(Arc::new(Schema::new(vec![Field::new(
                        "id",
                        DataType::Int64,
                        true,
                    )]))),
                )
                .failing(
                    &sql::column_probe(dialect, id, "notes"),
                    query(FailAt::Execute),
                );
            let error = profile_table(&mut connection, &table, &QueryOptions::default(), &DEFAULT)
                .err()
                .unwrap();
            assert!(
                query(FailAt::Execute).produced(&error),
                "{dialect:?}: {error:?}"
            );
        }
    }

    /// A query error of the columns statement or of the row count is not an
    /// observation: only a conversion error of the columns statement falls back
    /// to probes.
    #[test]
    fn a_query_error_of_a_table_statement_is_returned_unchanged() {
        let (table, mut connection) = users();
        profile_table(&mut connection, &table, &QueryOptions::default(), &DEFAULT).unwrap();
        for statement in &connection.executed()[..2] {
            let (table, connection) = users();
            let mut connection =
                connection.failing(statement, Failure::new(FailAt::Execute, FailWith::Query));
            let error = profile_table(&mut connection, &table, &QueryOptions::default(), &DEFAULT)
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
            profile_table(&mut connection, &table, &QueryOptions::default(), &DEFAULT).unwrap();
            let statements = connection.executed();
            assert_eq!(statements.len(), 14);

            for statement in &statements {
                for failure in Failure::ALL {
                    let (table, connection) = users_in(dialect);
                    let mut connection = connection.failing(statement, failure);
                    let error =
                        profile_table(&mut connection, &table, &QueryOptions::default(), &DEFAULT)
                            .err()
                            .unwrap();
                    assert!(
                        failure.produced(&error),
                        "{dialect:?} {failure:?} {statement}: {error:?}"
                    );

                    let error = profile(&mut connection, &QueryOptions::default(), &DEFAULT)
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
