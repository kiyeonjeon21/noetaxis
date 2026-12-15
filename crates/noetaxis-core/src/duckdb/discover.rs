//! Metadata discovery of a DuckDB session from the engine catalog.
//!
//! The rules this code follows are documented on the [`duckdb`](super) module.

use ::duckdb::Connection;

use crate::error::{Error, Result};
use crate::ident::{SchemaId, SourceId};
use crate::metadata::{ColumnMetadata, SchemaMetadata, SourceMetadata, TableMetadata};

/// Every column of every user table and view of the session's own database, in
/// schema, relation and column order.
///
/// `duckdb_columns()` lists the columns of tables and views alike; `internal`
/// marks the built-in catalog relations, and the database filter leaves out the
/// `system` and `temp` databases.
const COLUMNS: &str = "SELECT schema_name, table_name, column_name, data_type, is_nullable, \
     column_index::BIGINT \
     FROM duckdb_columns() \
     WHERE NOT internal AND database_name = current_database() \
     ORDER BY schema_name, table_name, column_index";

/// One row of [`COLUMNS`].
struct ColumnRow {
    schema: String,
    table: String,
    name: String,
    declared_type: String,
    nullable: bool,
    /// The 1-based position DuckDB reports.
    index: i64,
}

/// Reads the user tables and views of `db` as the metadata of `source`.
///
/// Failures are [`Error::Metadata`] naming `target`.
pub(super) fn discover(db: &Connection, source: &SourceId, target: &str) -> Result<SourceMetadata> {
    let fail = |message: &str, error: ::duckdb::Error| Error::Metadata {
        target: target.to_string(),
        message: format!("{message}: {error}"),
        source: Some(Box::new(error)),
    };
    let mut statement = db
        .prepare(COLUMNS)
        .map_err(|error| fail("cannot read the catalog", error))?;
    let rows = statement
        .query_map([], |row| {
            Ok(ColumnRow {
                schema: row.get(0)?,
                table: row.get(1)?,
                name: row.get(2)?,
                declared_type: row.get(3)?,
                nullable: row.get(4)?,
                index: row.get(5)?,
            })
        })
        .map_err(|error| fail("cannot read the catalog", error))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|error| fail("cannot read the catalog", error))?;

    let mut schemas: Vec<SchemaMetadata> = Vec::new();
    for row in rows {
        let ordinal = row
            .index
            .checked_sub(1)
            .and_then(|ordinal| usize::try_from(ordinal).ok())
            .ok_or_else(|| Error::Metadata {
                target: target.to_string(),
                message: format!(
                    "column `{}` of `{}` has the position {}",
                    row.name, row.table, row.index
                ),
                source: None,
            })?;
        let column = ColumnMetadata {
            name: row.name,
            declared_type: Some(row.declared_type),
            nullable: row.nullable,
            ordinal,
        };

        if schemas
            .last()
            .is_none_or(|schema| schema.id.name() != row.schema)
        {
            schemas.push(SchemaMetadata {
                id: SchemaId::new(source.clone(), row.schema),
                tables: Vec::new(),
            });
        }
        let Some(schema) = schemas.last_mut() else {
            continue;
        };
        match schema.tables.last_mut() {
            Some(table) if table.id.name() == row.table => table.columns.push(column),
            _ => schema.tables.push(TableMetadata {
                id: schema.id.table(row.table),
                columns: vec![column],
                constraints: Vec::new(),
            }),
        }
    }

    Ok(SourceMetadata {
        source: source.clone(),
        schemas,
    })
}
