//! A read-only SQLite connector, built only with the `sqlite` feature.
//!
//! A database file is opened with exactly `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_URI
//! | SQLITE_OPEN_NO_MUTEX`: read-only, with URI filenames allowed and without
//! SQLite's own per-connection mutex.
//! It is never opened read-write and never created, so discovery cannot modify the
//! file or leave a journal beside it.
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
//! Only metadata discovery is implemented; see [`SqliteConnector::capabilities`].

use std::path::Path;

use rusqlite::{OpenFlags, Params};

use crate::capability::{Capabilities, Capability};
use crate::config::{SourceConfig, SourceKind};
use crate::connector::{CancelHandle, Connection, Connector};
use crate::error::{Error, Result};
use crate::ident::{SchemaId, SourceId};
use crate::metadata::{ColumnMetadata, Constraint, SchemaMetadata, SourceMetadata, TableMetadata};
use crate::stream::{QueryOptions, RecordBatchStream};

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
/// Metadata discovery is supported.
/// Query execution, result streaming and cancellation are not implemented yet.
/// Writes and multiple catalogs are unsupported by design: the connection is
/// read-only, and attached databases are not exposed.
fn sqlite_capabilities() -> Capabilities {
    Capabilities::supporting(&[Capability::MetadataDiscovery])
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

        let db = rusqlite::Connection::open_with_flags(location, OPEN_FLAGS)
            .map_err(connection_error)?;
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

    /// Not implemented yet: returns [`Error::Unsupported`] for query execution.
    fn execute(
        &mut self,
        _sql: &str,
        _options: &QueryOptions,
    ) -> Result<Box<dyn RecordBatchStream + '_>> {
        Err(Error::unsupported(
            Capability::QueryExecution,
            SqliteConnector::NAME,
        ))
    }

    /// Not implemented yet: returns [`Error::Unsupported`] for cancellation.
    fn cancel_handle(&self) -> Result<CancelHandle> {
        Err(Error::unsupported(
            Capability::Cancellation,
            SqliteConnector::NAME,
        ))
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
