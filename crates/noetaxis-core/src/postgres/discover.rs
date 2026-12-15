//! Metadata discovery of a PostgreSQL database from `pg_catalog`.
//!
//! The rules this code follows are documented on the [`postgres`](super) module.
//! It runs on the worker thread, inside its own read-only transaction.

use std::collections::HashMap;

use tokio_postgres::{Client, IsolationLevel, Row, Transaction};

use super::worker::describe;
use crate::error::{Error, Result};
use crate::ident::{SchemaId, SourceId};
use crate::metadata::{ColumnMetadata, Constraint, SchemaMetadata, SourceMetadata, TableMetadata};

/// The condition that leaves out the system schemas: `information_schema` and
/// every schema whose name starts with `pg_`, which covers `pg_catalog`,
/// `pg_toast` and the temporary schemas.
macro_rules! user_schema {
    ($namespace:literal) => {
        concat!(
            $namespace,
            ".nspname <> 'information_schema' AND left(",
            $namespace,
            ".nspname, 3) <> 'pg_'"
        )
    };
}

/// The relation kinds listed: ordinary tables, partitioned tables, views and
/// materialized views.
macro_rules! listed_relation {
    ($class:literal) => {
        concat!($class, ".relkind IN ('r', 'p', 'v', 'm')")
    };
}

/// Every user schema, by name.
const SCHEMAS: &str = concat!(
    "SELECT n.oid, n.nspname::text FROM pg_catalog.pg_namespace AS n WHERE ",
    user_schema!("n"),
    " ORDER BY n.nspname COLLATE \"C\""
);

/// Every listed relation of a user schema, by schema and name.
const RELATIONS: &str = concat!(
    "SELECT c.oid, c.relnamespace, c.relname::text \
     FROM pg_catalog.pg_class AS c \
     JOIN pg_catalog.pg_namespace AS n ON n.oid = c.relnamespace WHERE ",
    listed_relation!("c"),
    " AND ",
    user_schema!("n"),
    " ORDER BY n.nspname COLLATE \"C\", c.relname COLLATE \"C\""
);

/// Every column of a listed relation that was not dropped, in `attnum` order.
const COLUMNS: &str = concat!(
    "SELECT a.attrelid, a.attname::text, \
     pg_catalog.format_type(a.atttypid, a.atttypmod), a.attnotnull \
     FROM pg_catalog.pg_attribute AS a \
     JOIN pg_catalog.pg_class AS c ON c.oid = a.attrelid \
     JOIN pg_catalog.pg_namespace AS n ON n.oid = c.relnamespace \
     WHERE a.attnum > 0 AND NOT a.attisdropped AND ",
    listed_relation!("c"),
    " AND ",
    user_schema!("n"),
    " ORDER BY a.attrelid, a.attnum"
);

/// Every primary key, unique constraint and foreign key of a listed relation,
/// with its columns in key order, ordered primary key, unique constraints,
/// foreign keys, and by name within each kind.
const CONSTRAINTS: &str = concat!(
    "SELECT con.conrelid, con.conname::text, con.contype::text, \
     ARRAY(SELECT a.attname::text \
       FROM unnest(con.conkey) WITH ORDINALITY AS k(attnum, position) \
       JOIN pg_catalog.pg_attribute AS a \
         ON a.attrelid = con.conrelid AND a.attnum = k.attnum \
       ORDER BY k.position), \
     fn.nspname::text, fc.relname::text, \
     ARRAY(SELECT a.attname::text \
       FROM unnest(con.confkey) WITH ORDINALITY AS k(attnum, position) \
       JOIN pg_catalog.pg_attribute AS a \
         ON a.attrelid = con.confrelid AND a.attnum = k.attnum \
       ORDER BY k.position) \
     FROM pg_catalog.pg_constraint AS con \
     JOIN pg_catalog.pg_class AS c ON c.oid = con.conrelid \
     JOIN pg_catalog.pg_namespace AS n ON n.oid = c.relnamespace \
     LEFT JOIN pg_catalog.pg_class AS fc ON fc.oid = con.confrelid \
     LEFT JOIN pg_catalog.pg_namespace AS fn ON fn.oid = fc.relnamespace \
     WHERE con.contype IN ('p', 'u', 'f') AND ",
    listed_relation!("c"),
    " AND ",
    user_schema!("n"),
    " ORDER BY n.nspname COLLATE \"C\", c.relname COLLATE \"C\", \
     CASE con.contype WHEN 'p' THEN 0 WHEN 'u' THEN 1 ELSE 2 END, \
     con.conname COLLATE \"C\""
);

/// Reads the metadata of the session's database as the metadata of `source`,
/// in one read-only, repeatable-read transaction that is always rolled back.
///
/// Failures are [`Error::Metadata`] naming `target`.
pub(super) async fn discover(
    client: &mut Client,
    source: &SourceId,
    target: &str,
) -> Result<SourceMetadata> {
    let transaction = client
        .build_transaction()
        .read_only(true)
        .isolation_level(IsolationLevel::RepeatableRead)
        .start()
        .await
        .map_err(|cause| failure(target, "cannot start the discovery transaction", cause))?;
    let outcome = read(&transaction, source, target).await;
    let rollback = transaction.rollback().await;
    let metadata = outcome?;
    rollback.map_err(|cause| failure(target, "cannot end the discovery transaction", cause))?;
    Ok(metadata)
}

/// Runs the catalog queries and assembles their rows.
async fn read(
    transaction: &Transaction<'_>,
    source: &SourceId,
    target: &str,
) -> Result<SourceMetadata> {
    let query = |sql: &'static str| async move {
        transaction
            .query(sql, &[])
            .await
            .map_err(|cause| failure(target, "cannot read the catalog", cause))
    };

    let mut schemas = Vec::new();
    let mut schema_index: HashMap<u32, usize> = HashMap::new();
    for row in query(SCHEMAS).await? {
        let oid: u32 = get(&row, 0, target)?;
        schema_index.insert(oid, schemas.len());
        schemas.push(SchemaMetadata {
            id: SchemaId::new(source.clone(), get::<String>(&row, 1, target)?),
            tables: Vec::new(),
        });
    }

    // Where each relation went: its schema and its position there.
    let mut table_index: HashMap<u32, (usize, usize)> = HashMap::new();
    for row in query(RELATIONS).await? {
        let oid: u32 = get(&row, 0, target)?;
        let namespace: u32 = get(&row, 1, target)?;
        let name: String = get(&row, 2, target)?;
        let (index, schema) = schema_index
            .get(&namespace)
            .and_then(|index| Some((*index, schemas.get_mut(*index)?)))
            .ok_or_else(|| inconsistent(target, &name))?;
        table_index.insert(oid, (index, schema.tables.len()));
        schema.tables.push(TableMetadata {
            id: schema.id.table(name),
            columns: Vec::new(),
            constraints: Vec::new(),
        });
    }

    for row in query(COLUMNS).await? {
        let relation: u32 = get(&row, 0, target)?;
        let name: String = get(&row, 1, target)?;
        let table = table(&mut schemas, &table_index, relation, target, &name)?;
        let not_null: bool = get(&row, 3, target)?;
        table.columns.push(ColumnMetadata {
            ordinal: table.columns.len(),
            declared_type: Some(get(&row, 2, target)?),
            nullable: !not_null,
            name,
        });
    }

    for row in query(CONSTRAINTS).await? {
        let relation: u32 = get(&row, 0, target)?;
        let name: String = get(&row, 1, target)?;
        let kind: String = get(&row, 2, target)?;
        let columns: Vec<String> = get(&row, 3, target)?;
        let constraint = match kind.as_str() {
            "p" => Constraint::PrimaryKey {
                name: Some(name.clone()),
                columns,
            },
            "u" => Constraint::Unique {
                name: Some(name.clone()),
                columns,
            },
            _ => {
                let schema: Option<String> = get(&row, 4, target)?;
                let referenced: Option<String> = get(&row, 5, target)?;
                let (Some(schema), Some(referenced)) = (schema, referenced) else {
                    return Err(inconsistent(target, &name));
                };
                Constraint::ForeignKey {
                    name: Some(name.clone()),
                    columns,
                    referenced_table: SchemaId::new(source.clone(), schema).table(referenced),
                    referenced_columns: get(&row, 6, target)?,
                }
            }
        };
        table(&mut schemas, &table_index, relation, target, &name)?
            .constraints
            .push(constraint);
    }

    Ok(SourceMetadata {
        source: source.clone(),
        schemas,
    })
}

/// The table a column or constraint row belongs to.
fn table<'a>(
    schemas: &'a mut [SchemaMetadata],
    table_index: &HashMap<u32, (usize, usize)>,
    relation: u32,
    target: &str,
    what: &str,
) -> Result<&'a mut TableMetadata> {
    table_index
        .get(&relation)
        .and_then(|(schema, table)| schemas.get_mut(*schema)?.tables.get_mut(*table))
        .ok_or_else(|| inconsistent(target, what))
}

/// Reads one value of a catalog row.
fn get<'a, T: tokio_postgres::types::FromSql<'a>>(
    row: &'a Row,
    index: usize,
    target: &str,
) -> Result<T> {
    row.try_get(index)
        .map_err(|cause| failure(target, "cannot read a catalog row", cause))
}

/// A driver failure while discovering, as [`Error::Metadata`].
fn failure(target: &str, context: &str, cause: tokio_postgres::Error) -> Error {
    Error::Metadata {
        target: target.to_string(),
        message: format!("{context}: {}", describe(&cause)),
        source: Some(Box::new(cause)),
    }
}

/// A catalog row that names a schema or relation the earlier queries did not
/// return, which a repeatable-read transaction should rule out.
fn inconsistent(target: &str, what: &str) -> Error {
    Error::Metadata {
        target: target.to_string(),
        message: format!("the catalog changed while `{what}` was read; discover again"),
        source: None,
    }
}
