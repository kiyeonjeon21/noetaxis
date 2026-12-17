//! A read-only SQLite connector, built only with the `sqlite` feature.
//!
//! # Read-only access
//!
//! Writes are refused in two layers.
//!
//! 1. A database file is opened with exactly `SQLITE_OPEN_READ_ONLY |
//!    SQLITE_OPEN_URI | SQLITE_OPEN_NO_MUTEX` (`OPEN_FLAGS`): read-only, with URI
//!    filenames allowed and without SQLite's own per-connection mutex.
//!    It is never opened read-write and never created, so nothing run on the
//!    connection can modify the file or leave a journal beside it.
//! 2. [`Connection::execute`] checks the prepared statement before stepping it,
//!    and [`Connection::check_statement`] makes the same check on its own,
//!    preparing the statement without stepping it.
//!    The SQL must hold exactly one statement, SQLite must report that statement
//!    as read-only (`sqlite3_stmt_readonly`), and it must return at least one
//!    result column.
//!    The last condition refuses statements SQLite counts as read-only although
//!    they change the connection or touch other files, such as `ATTACH`,
//!    `DETACH`, `BEGIN` and most pragmas that set a value: none of them returns
//!    columns.
//!
//!    Some pragmas that set a value also return it, such as
//!    `PRAGMA locking_mode = EXCLUSIVE`, `PRAGMA soft_heap_limit = 1` or
//!    `PRAGMA mmap_size = 0`, so they pass both conditions.
//!    An authorizer on the connection (`sqlite3_set_authorizer`) therefore judges
//!    every pragma while a statement is prepared:
//!
//!    - A pragma with a value (`PRAGMA name = value` or `PRAGMA name(value)`) is
//!      allowed only if its argument names what it reads, as the table in
//!      `PRAGMA table_info(Customers)` does (`READ_PRAGMAS_WITH_ARGUMENT`:
//!      `foreign_key_check`, `foreign_key_list`, `index_info`, `index_list`,
//!      `index_xinfo`, `integrity_check`, `quick_check`, `table_info`,
//!      `table_list`, `table_xinfo`).
//!    - Any other pragma is allowed only without a value, which reads its current
//!      setting, such as `PRAGMA user_version` or `PRAGMA locking_mode`.
//!    - The pragmas that act even without a value (`ACTING_PRAGMAS`:
//!      `incremental_vacuum`, `optimize`, `shrink_memory`, `wal_checkpoint`) are
//!      never allowed.
//!
//!    The authorizer also sees the pragma SQLite prepares behind a table-valued
//!    pragma function such as `pragma_table_info('Customers')`, which is how
//!    discovery reads the schema.
//!    That inner pragma is prepared when the query first steps, which `execute`
//!    does before it returns, so it is refused before it runs.
//!
//!    A pragma the authorizer allows must still pass the two conditions above.
//!    `PRAGMA journal_mode` fails them even without a value, because SQLite does
//!    not count it as read-only, and `PRAGMA case_sensitive_like` returns no
//!    columns.
//!    The table-valued form reads such a setting where SQLite offers one, as
//!    `SELECT * FROM pragma_journal_mode` does, and the refusal of a PRAGMA names
//!    that form.
//!
//!    A refused statement is [`Error::ReadOnly`]; it never reaches SQLite's own
//!    read-only failure.
//!
//! # Discovery
//!
//! Discovery reports the `main` schema and its user tables (`type = 'table'`,
//! excluding SQLite's own `sqlite_` tables) sorted by name with byte-wise
//! comparison (SQLite's `BINARY` collation).
//! It reads SQLite's table-valued pragma functions with bound parameters, so names
//! such as `Customer ID` need no quoting.
//! SQLite exposes no constraint names through those pragmas, so every
//! [`Constraint`] it reports has `name: None`.
//! Constraints of a table come in the order primary key, unique constraints,
//! foreign keys; unique constraints and foreign keys keep their declaration order.
//!
//! # Query results
//!
//! A query's rows are stepped on demand: each batch steps at most
//! [`QueryOptions::max_batch_rows`] rows, and only the batch being built is held.
//! `execute` steps the first batch before it returns, because SQLite types values
//! rather than columns, so the schema is derived from the declared column types
//! and that batch.
//! Anything that fails while stepping the first batch, including a conversion
//! failure or a cancellation, is returned by `execute`; a failure in a later batch
//! is the last item of the stream.
//! An empty result yields the schema and no batch.
//!
//! Field names are SQLite's result column names verbatim, so `"Customer ID"` and an
//! alias such as `AS "Total Spent"` keep their case and spaces.
//! Every field is nullable, and SQL NULL is an Arrow null.
//!
//! A result column that names a table column declared with a fractional numeric
//! type is `Float64` before any row is read.
//! Those types are the ones with REAL affinity (the name holds `REAL`, `FLOA` or
//! `DOUB`, such as `DOUBLE PRECISION`) and the ones named `DECIMAL` or `NUMERIC`,
//! such as `DECIMAL(10,2)`; SQLite's affinity rules apply in their order, so
//! `FLOATING POINT`, which holds `INT`, is not one.
//! SQLite gives `DECIMAL` and `NUMERIC` NUMERIC affinity, which stores an integral
//! value such as 12.0 as INTEGER, so such a column holds INTEGER and REAL values
//! side by side.
//! It accepts REAL values and INTEGER values up to 2^53 in magnitude, which are
//! exact as `Float64`, so 12 reads as 12.0; a larger INTEGER is an
//! [`Error::Conversion`] rather than a rounded value.
//! Other declared types, such as `BOOLEAN`, `DATE` or `TIMESTAMP`, fix nothing,
//! because their values are as often integers or text.
//! An expression has no declared type.
//!
//! Every other column's type is fixed by the storage class of its first non-NULL
//! value in the first batch:
//!
//! | SQLite storage class | Arrow type |
//! | --- | --- |
//! | INTEGER | `Int64` |
//! | REAL | `Float64` |
//! | TEXT | `Utf8` |
//! | BLOB | `Binary` |
//! | no non-NULL value in the first batch (or no rows) | `Null` |
//!
//! SQLite lets one column hold values of different storage classes.
//! Apart from the integers of a declared fractional column, values are never
//! widened or coerced: once fixed, a column accepts NULL and values of its own
//! storage class only.
//! A value of another class, a non-NULL value in a column fixed to `Null`, or TEXT
//! that is not valid UTF-8 ends the result with [`Error::Conversion`], naming the
//! column, the expected and the found class.
//! Where the type comes from the first batch, the outcome for such a column
//! depends on which values the first batch holds: a column that is NULL in the
//! whole first batch is `Null`, and a later non-NULL value in it is an error.
//! `CAST` in the query gives a mixed column one type.
//! The error suggests a `CAST` target that does not truncate: REAL for INTEGER
//! and REAL (exact for integers up to 2^53 in magnitude), BLOB when either class
//! is BLOB, and TEXT otherwise.
//! For a column fixed to `Null` it suggests ordering the rows so a non-NULL value
//! comes first, such as `ORDER BY "notes" IS NULL`.
//!
//! # Cancellation
//!
//! [`Connection::cancel_handle`] wraps SQLite's interrupt (`sqlite3_interrupt`).
//! Cancelling makes the running step fail, and the query surfaces as
//! [`Error::Cancelled`], from `execute` while the first batch is stepped or from
//! the stream afterwards.
//! A stream that is between batches is still running, so cancelling it makes its
//! next batch fail.
//! An interrupt that arrives while no statement runs has no effect, so it does not
//! cancel the next query.
//!
//! # Limits
//!
//! [`QueryOptions::max_rows`], when set, bounds the rows of the whole result:
//! the stream yields exactly that many rows and then a final [`Error::RowLimit`]
//! when the result has more.
//! The stream applies the limit itself rather than through a
//! [`RowLimitStream`](crate::RowLimitStream), so it never reads past it: no batch
//! steps more rows than the limit leaves, the schema is fixed from the rows it
//! yields, and after the last allowed row one more step only checks whether a
//! row follows, without converting its values.
//! A value past the limit, such as a different storage class in a later row,
//! therefore never fails a query whose allowed rows convert.
//! The statement stops there and is finalized when the stream is dropped.
//! A result with at most that many rows ends cleanly.
//!
//! [`QueryOptions::statement_timeout`], when set, bounds how long a statement may
//! run, through the same SQLite interrupt as cancellation.
//! `execute` starts a timer thread before it steps the first batch, and the
//! stream owns it; when the timeout expires, the timer records that it fired and
//! interrupts the connection.
//! The interrupted step, or the next step if the stream was between batches,
//! fails with [`Error::Timeout`] carrying the configured timeout, from `execute`
//! or from the stream, like a cancellation; a cancellation through
//! [`Connection::cancel_handle`] is still [`Error::Cancelled`].
//! The timeout is wall-clock time from `execute` until the stream ends or is
//! dropped, so it includes the time the consumer spends between batches.
//! The timer is stopped and its thread joined as soon as the stream ends, fails or
//! is dropped, so it never interrupts a later query.

use std::path::Path;

use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::{OpenFlags, Params};

use crate::capability::{Capabilities, Capability};
use crate::config::{SourceConfig, SourceKind};
use crate::connector::{CancelHandle, Connection, Connector, SqlDialect};
use crate::error::{Error, Result};
use crate::ident::{SchemaId, SourceId};
use crate::metadata::{ColumnMetadata, Constraint, SchemaMetadata, SourceMetadata, TableMetadata};
use crate::stream::{QueryOptions, RecordBatchStream};
use crate::watchdog::Watchdog;

mod stream;

use stream::{SqliteStream, StatementTimer, query_error};

/// The flags every SQLite database is opened with.
///
/// `SQLITE_OPEN_READ_ONLY` alone, without the create flag, means a missing file
/// is an error rather than a new empty database.
/// With `SQLITE_OPEN_URI`, a `file:` URI cannot loosen read-only access: SQLite
/// rejects a `mode` parameter less restrictive than these flags.
const OPEN_FLAGS: OpenFlags = OpenFlags::SQLITE_OPEN_READ_ONLY
    .union(OpenFlags::SQLITE_OPEN_URI)
    .union(OpenFlags::SQLITE_OPEN_NO_MUTEX);

/// The only schema discovery reports.
const MAIN: &str = "main";

/// What every SQLite connector and connection reports.
///
/// Metadata discovery, query execution, result streaming and cancellation are
/// supported.
/// Writes and multiple catalogs are unsupported by design: the connection is
/// read-only, and attached databases are not exposed.
fn sqlite_capabilities() -> Capabilities {
    Capabilities::supporting(&[
        Capability::MetadataDiscovery,
        Capability::QueryExecution,
        Capability::ResultStreaming,
        Capability::Cancellation,
    ])
}

/// Pragmas whose argument names what they read, such as the table of
/// `PRAGMA table_info(Customers)`, so they may run with a value.
///
/// These are SQLite's pragmas that act as a query when given one argument
/// (`PragFlg_Result1` in SQLite's pragma table), except `optimize`, which runs
/// `ANALYZE`.
const READ_PRAGMAS_WITH_ARGUMENT: [&str; 10] = [
    "foreign_key_check",
    "foreign_key_list",
    "index_info",
    "index_list",
    "index_xinfo",
    "integrity_check",
    "quick_check",
    "table_info",
    "table_list",
    "table_xinfo",
];

/// Pragmas that act even without a value, so they never run.
const ACTING_PRAGMAS: [&str; 4] = [
    "incremental_vacuum",
    "optimize",
    "shrink_memory",
    "wal_checkpoint",
];

/// Whether pragma `name` may run with `value`; see the module documentation.
///
/// SQLite matches pragma names ASCII case-insensitively, and so does this.
fn pragma_allowed(name: &str, value: Option<&str>) -> bool {
    let listed = |list: &[&str]| list.iter().any(|pragma| pragma.eq_ignore_ascii_case(name));
    !listed(&ACTING_PRAGMAS) && (value.is_none() || listed(&READ_PRAGMAS_WITH_ARGUMENT))
}

/// The authorizer installed on every connection: it judges pragmas only and
/// allows every other action, which the open flags and [`ensure_read_only`] judge.
fn authorize(context: AuthContext<'_>) -> Authorization {
    match context.action {
        AuthAction::Pragma {
            pragma_name,
            pragma_value,
        } if !pragma_allowed(pragma_name, pragma_value) => Authorization::Deny,
        _ => Authorization::Allow,
    }
}

/// The statement-level read-only check, run on the prepared statement before it is
/// stepped.
///
/// Only a statement SQLite reports as read-only and that returns at least one
/// column may run; see the module documentation for why both conditions hold.
/// Pragmas are judged earlier, by [`authorize`] while the statement is prepared.
/// A refused PRAGMA names its table-valued form, which reads the same setting.
fn ensure_read_only(statement: &rusqlite::Statement<'_>, sql: &str) -> Result<()> {
    if statement.readonly() && statement.column_count() > 0 {
        return Ok(());
    }
    Err(Error::read_only(match pragma_name(sql) {
        Some(name) => format!(
            "PRAGMA {name} is not a read-only statement in SQLite, even without a value; \
             read its setting with SELECT * FROM pragma_{name} where SQLite offers that \
             table-valued form"
        ),
        None => "only a statement that reads data and returns rows can run".to_string(),
    }))
}

/// Prepares the one statement of `sql` on `db` and runs the statement-level
/// read-only check on it, before anything is stepped.
///
/// rusqlite prepares the first statement and refuses any that follows, so
/// trailing SQL is never run; that refusal is [`Error::ReadOnly`].
fn prepare_read_only<'db>(
    db: &'db rusqlite::Connection,
    sql: &str,
) -> Result<rusqlite::Statement<'db>> {
    let statement = db.prepare(sql).map_err(|error| match error {
        rusqlite::Error::MultipleStatement => Error::read_only("only a single statement can run"),
        error => query_error(error),
    })?;
    ensure_read_only(&statement, sql)?;
    Ok(statement)
}

/// The pragma `sql` runs, if it is a PRAGMA statement: the name after the keyword,
/// without a schema prefix such as `main.`.
fn pragma_name(sql: &str) -> Option<&str> {
    let rest = skip_trivia(sql);
    if !rest.get(..6)?.eq_ignore_ascii_case("pragma") {
        return None;
    }
    let rest = skip_trivia(rest.get(6..)?);
    let end = rest
        .find(|character: char| {
            !(character.is_ascii_alphanumeric() || matches!(character, '_' | '.'))
        })
        .unwrap_or(rest.len());
    let name = rest.get(..end)?.rsplit('.').next()?;
    (!name.is_empty()).then_some(name)
}

/// `sql` without its leading whitespace and comments.
fn skip_trivia(mut sql: &str) -> &str {
    loop {
        let trimmed = sql.trim_start();
        if let Some(rest) = trimmed.strip_prefix("--") {
            sql = rest.find('\n').map_or("", |end| &rest[end + 1..]);
        } else if let Some(rest) = trimmed.strip_prefix("/*") {
            sql = rest.find("*/").map_or("", |end| &rest[end + 2..]);
        } else {
            return trimmed;
        }
    }
}

/// The SQLite connector: a validated configuration naming a database file.
#[derive(Debug, Clone)]
pub struct SqliteConnector {
    config: SourceConfig,
}

impl Connector for SqliteConnector {
    type Connection = SqliteConnection;

    const NAME: &'static str = "sqlite";

    /// Accepts a [`SourceKind::Sqlite`] configuration whose location is the
    /// database path (or a `file:` URI) and which carries no credential.
    fn from_config(config: SourceConfig) -> Result<Self> {
        config.validate()?;
        if config.kind() != SourceKind::Sqlite {
            return Err(Error::config(
                "kind",
                format!(
                    "the sqlite connector cannot open a {} source",
                    config.kind()
                ),
            ));
        }
        if config.credential().is_some() {
            return Err(Error::config(
                "credential",
                "a sqlite source takes no credential",
            ));
        }
        Ok(Self { config })
    }

    fn capabilities(&self) -> Capabilities {
        sqlite_capabilities()
    }

    /// Opens the database read-only and reads its schema table once.
    ///
    /// SQLite opens a file lazily, so the first read is what proves the file is a
    /// database: a missing file, an unreadable one or one that is not SQLite all
    /// return [`Error::Connection`] naming the location and the cause.
    fn connect(&self) -> Result<SqliteConnection> {
        let location = self.config.location();
        let connection_error = |error: rusqlite::Error| {
            // SQLite reports a missing file only as "unable to open database file",
            // so name the actual cause when the path plainly does not exist.
            let missing = error.sqlite_error_code() == Some(rusqlite::ErrorCode::CannotOpen)
                && !location.starts_with("file:")
                && !Path::new(location).exists();
            Error::Connection {
                target: location.to_string(),
                message: if missing {
                    "no such file".to_string()
                } else {
                    error.to_string()
                },
                source: Some(Box::new(error)),
            }
        };

        let mut db = rusqlite::Connection::open_with_flags(location, OPEN_FLAGS)
            .map_err(connection_error)?;
        db.authorizer(Some(authorize)).map_err(connection_error)?;
        db.query_row("SELECT count(*) FROM main.sqlite_schema", [], |row| {
            row.get::<_, i64>(0)
        })
        .map_err(connection_error)?;

        Ok(SqliteConnection {
            db,
            source: SourceId::new(self.config.name()),
            location: location.to_string(),
        })
    }
}

/// An open, read-only connection to one SQLite database.
#[derive(Debug)]
pub struct SqliteConnection {
    db: rusqlite::Connection,
    source: SourceId,
    location: String,
}

impl Connection for SqliteConnection {
    fn capabilities(&self) -> Capabilities {
        sqlite_capabilities()
    }

    /// Reads every user table of the `main` schema inside one read transaction,
    /// so the result is a consistent snapshot.
    fn discover(&self) -> Result<SourceMetadata> {
        let reader = Reader {
            db: &self.db,
            target: &self.location,
        };
        let transaction = self
            .db
            .unchecked_transaction()
            .map_err(|error| reader.error("cannot begin a read transaction", error))?;

        let schema = SchemaId::new(self.source.clone(), MAIN);
        let names = reader.table_names()?;
        let tables = names
            .iter()
            .map(|name| reader.table(&schema, name, &names))
            .collect::<Result<Vec<_>>>()?;

        transaction
            .commit()
            .map_err(|error| reader.error("cannot end the read transaction", error))?;

        Ok(SourceMetadata {
            source: self.source.clone(),
            schemas: vec![SchemaMetadata { id: schema, tables }],
        })
    }

    /// Runs one read-only statement and streams its rows.
    ///
    /// SQL holding more than one statement, or a statement that could write or
    /// change the connection, is refused with [`Error::ReadOnly`] before anything
    /// runs.
    /// Other failures are [`Error::Query`], a cancelled query is
    /// [`Error::Cancelled`], a query that runs past
    /// [`QueryOptions::statement_timeout`] is [`Error::Timeout`], and a value its
    /// column's type cannot hold is [`Error::Conversion`].
    /// A result cut off by [`QueryOptions::max_rows`] ends with
    /// [`Error::RowLimit`]; see the module documentation on limits.
    fn execute(
        &mut self,
        sql: &str,
        options: &QueryOptions,
    ) -> Result<Box<dyn RecordBatchStream + '_>> {
        let statement = prepare_read_only(&self.db, sql)?;
        let timer = options
            .statement_timeout
            .map(|timeout| {
                let interrupt = self.db.get_interrupt_handle();
                Watchdog::arm(timeout, move || interrupt.interrupt())
                    .map(|watchdog| StatementTimer::new(watchdog, timeout))
            })
            .transpose()?;
        Ok(Box::new(SqliteStream::start(statement, options, timer)?))
    }

    /// Prepares `sql` without stepping it and refuses it as
    /// [`execute`](Self::execute) does before anything runs: more than one
    /// statement, or a statement that could write or change the connection,
    /// is [`Error::ReadOnly`], and SQL SQLite cannot prepare, such as a
    /// syntax error or an unknown table, is [`Error::Query`].
    fn check_statement(&self, sql: &str) -> Result<()> {
        prepare_read_only(&self.db, sql).map(drop)
    }

    /// A handle around SQLite's interrupt for this connection.
    fn cancel_handle(&self) -> Result<CancelHandle> {
        let interrupt = self.db.get_interrupt_handle();
        Ok(CancelHandle::new(move || interrupt.interrupt()))
    }

    /// [`SqlDialect::Sqlite`].
    fn dialect(&self) -> SqlDialect {
        SqlDialect::Sqlite
    }
}

/// Reads a non-negative integer column as a `usize`.
fn position(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<usize> {
    let value: i64 = row.get(index)?;
    usize::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(index, value))
}

/// One column row of `pragma_table_xinfo`.
struct ColumnRow {
    column: ColumnMetadata,
    /// The 1-based position in the primary key, or 0 when not part of it.
    pk: usize,
}

/// The primary key columns of a table, in key order.
fn primary_key(rows: &[ColumnRow]) -> Vec<String> {
    let mut key: Vec<&ColumnRow> = rows.iter().filter(|row| row.pk > 0).collect();
    key.sort_by_key(|row| row.pk);
    key.into_iter().map(|row| row.column.name.clone()).collect()
}

/// One row of `pragma_foreign_key_list`.
struct ForeignKeyRow {
    id: i64,
    table: String,
    from: String,
    to: Option<String>,
}

/// Runs the catalog queries of one discovery and maps their failures to
/// [`Error::Metadata`] naming the location.
struct Reader<'a> {
    db: &'a rusqlite::Connection,
    target: &'a str,
}

impl Reader<'_> {
    fn error(&self, message: impl Into<String>, error: rusqlite::Error) -> Error {
        Error::Metadata {
            target: self.target.to_string(),
            message: format!("{}: {error}", message.into()),
            source: Some(Box::new(error)),
        }
    }

    fn invalid(&self, message: String) -> Error {
        Error::Metadata {
            target: self.target.to_string(),
            message,
            source: None,
        }
    }

    /// Runs `sql` and collects one value per row.
    fn rows<T, P: Params>(
        &self,
        what: &str,
        sql: &str,
        params: P,
        row: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<Vec<T>> {
        let read = || -> rusqlite::Result<Vec<T>> {
            let mut statement = self.db.prepare(sql)?;
            let rows = statement.query_map(params, row)?;
            rows.collect()
        };
        read().map_err(|error| self.error(format!("cannot read {what}"), error))
    }

    /// User tables of `main`, sorted by name byte-wise.
    fn table_names(&self) -> Result<Vec<String>> {
        self.rows(
            "the table list",
            "SELECT name FROM main.sqlite_schema \
             WHERE type = 'table' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' \
             ORDER BY name COLLATE BINARY",
            [],
            |row| row.get(0),
        )
    }

    fn table(&self, schema: &SchemaId, name: &str, tables: &[String]) -> Result<TableMetadata> {
        let rows = self.columns(name)?;

        let mut constraints = Vec::new();
        let key = primary_key(&rows);
        if !key.is_empty() {
            constraints.push(Constraint::PrimaryKey {
                name: None,
                columns: key,
            });
        }
        constraints.extend(self.unique_constraints(name)?);
        constraints.extend(self.foreign_keys(schema, name, tables)?);

        Ok(TableMetadata {
            id: schema.table(name),
            columns: rows.into_iter().map(|row| row.column).collect(),
            constraints,
        })
    }

    /// Columns in declaration order, with the declared type text verbatim.
    ///
    /// `pragma_table_info` hides generated columns, so this reads
    /// `pragma_table_xinfo`, whose `hidden` is 0 for an ordinary column, 2 for a
    /// `VIRTUAL` and 3 for a `STORED` generated column, and 1 only for the hidden
    /// columns of a virtual table, which are not declared columns.
    /// Its `cid` counts every column, so it is the declared position.
    fn columns(&self, table: &str) -> Result<Vec<ColumnRow>> {
        self.rows(
            &format!("the columns of `{table}`"),
            "SELECT cid, name, type, \"notnull\", pk \
             FROM pragma_table_xinfo(?1, 'main') WHERE hidden <> 1 ORDER BY cid",
            [table],
            |row| {
                let declared_type: Option<String> = row.get(2)?;
                Ok(ColumnRow {
                    column: ColumnMetadata {
                        ordinal: position(row, 0)?,
                        name: row.get(1)?,
                        declared_type: declared_type.filter(|text| !text.is_empty()),
                        nullable: !row.get::<_, bool>(3)?,
                    },
                    pk: position(row, 4)?,
                })
            },
        )
    }

    /// `UNIQUE` constraints in declaration order.
    ///
    /// Only indexes SQLite created for a `UNIQUE` constraint (origin `u`) count:
    /// the primary key's own index (origin `pk`) and `CREATE INDEX` indexes
    /// (origin `c`) are not unique constraints.
    /// SQLite lists indexes newest first, hence the descending `seq`.
    fn unique_constraints(&self, table: &str) -> Result<Vec<Constraint>> {
        let indexes: Vec<String> = self.rows(
            &format!("the indexes of `{table}`"),
            "SELECT name FROM pragma_index_list(?1, 'main') \
             WHERE origin = 'u' ORDER BY seq DESC",
            [table],
            |row| row.get(0),
        )?;

        indexes
            .iter()
            .map(|index| {
                let columns: Vec<Option<String>> = self.rows(
                    &format!("the columns of index `{index}`"),
                    "SELECT name FROM pragma_index_info(?1, 'main') ORDER BY seqno",
                    [index],
                    |row| row.get(0),
                )?;
                let columns = columns
                    .into_iter()
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| {
                        self.invalid(format!(
                            "unique index `{index}` of `{table}` covers an expression"
                        ))
                    })?;
                Ok(Constraint::Unique {
                    name: None,
                    columns,
                })
            })
            .collect()
    }

    /// Foreign keys in declaration order, with referenced names resolved to the
    /// names the referenced table declares.
    ///
    /// SQLite numbers foreign keys newest first, hence the descending `id`.
    /// A foreign key that names no referenced columns references the primary key
    /// of the referenced table.
    fn foreign_keys(
        &self,
        schema: &SchemaId,
        table: &str,
        tables: &[String],
    ) -> Result<Vec<Constraint>> {
        let rows = self.rows(
            &format!("the foreign keys of `{table}`"),
            "SELECT id, \"table\", \"from\", \"to\" \
             FROM pragma_foreign_key_list(?1, 'main') ORDER BY id DESC, seq",
            [table],
            |row| {
                Ok(ForeignKeyRow {
                    id: row.get(0)?,
                    table: row.get(1)?,
                    from: row.get(2)?,
                    to: row.get(3)?,
                })
            },
        )?;

        let mut groups: Vec<Vec<ForeignKeyRow>> = Vec::new();
        for row in rows {
            match groups.last_mut() {
                Some(group) if group.first().is_some_and(|first| first.id == row.id) => {
                    group.push(row);
                }
                _ => groups.push(vec![row]),
            }
        }

        groups
            .into_iter()
            .map(|group| self.foreign_key(schema, table, tables, group))
            .collect()
    }

    fn foreign_key(
        &self,
        schema: &SchemaId,
        table: &str,
        tables: &[String],
        group: Vec<ForeignKeyRow>,
    ) -> Result<Constraint> {
        let written = group
            .first()
            .map(|row| row.table.clone())
            .unwrap_or_default();
        // SQLite compares identifiers ASCII case-insensitively, so `REFERENCES orders`
        // reaches a table declared `Orders`; report the declared spelling.
        let referenced = tables
            .iter()
            .find(|name| name.eq_ignore_ascii_case(&written))
            .cloned()
            .unwrap_or(written);
        let referenced_rows = self.columns(&referenced)?;

        let columns: Vec<String> = group.iter().map(|row| row.from.clone()).collect();
        let referenced_columns = if group.iter().all(|row| row.to.is_none()) {
            primary_key(&referenced_rows)
        } else {
            group
                .iter()
                .map(|row| {
                    let to = row.to.clone().unwrap_or_default();
                    referenced_rows
                        .iter()
                        .map(|referenced| &referenced.column.name)
                        .find(|name| name.eq_ignore_ascii_case(&to))
                        .cloned()
                        .unwrap_or(to)
                })
                .collect::<Vec<_>>()
        };

        if referenced_columns.len() != columns.len() {
            return Err(self.invalid(format!(
                "a foreign key of `{table}` has {} column(s) but references {} column(s) of `{referenced}`",
                columns.len(),
                referenced_columns.len(),
            )));
        }

        Ok(Constraint::ForeignKey {
            name: None,
            columns,
            referenced_table: schema.table(referenced),
            referenced_columns,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pragma_name_reads_the_pragma_after_comments_and_a_schema_prefix() {
        for (sql, name) in [
            ("PRAGMA journal_mode", Some("journal_mode")),
            ("pragma main.journal_mode", Some("journal_mode")),
            (
                "  -- note\n/* x */ PRAGMA\tuser_version = 1",
                Some("user_version"),
            ),
            ("PRAGMA table_info(Customers)", Some("table_info")),
            ("SELECT 1", None),
            ("-- PRAGMA journal_mode\nSELECT 1", None),
            ("PRAGMA", None),
            ("", None),
        ] {
            assert_eq!(pragma_name(sql), name, "{sql:?}");
        }
    }
}
