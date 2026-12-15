//! Plain-text rendering of discovered metadata for `noetaxis schema`.
//!
//! The output follows the order the connector reports: one block per table,
//! blocks separated by a blank line.
//! For a source routed to DuckDB, the relations include views, which print as
//! `table` blocks too: a data file is one view, and a DuckDB database file lists
//! its stored tables and views.
//! DuckDB reports no constraint, so those blocks have no constraint line.
//! A block starts with `table` and the schema-qualified table name, lists every
//! column as its 1-based position, name, declared type and `NOT NULL` or `NULL`,
//! then every constraint as `PRIMARY KEY (cols)`, `FOREIGN KEY (cols) REFERENCES
//! table (cols)` or `UNIQUE (cols)`.
//! A column without a declared type shows [`UNTYPED`].
//!
//! Every identifier is double-quoted, with embedded double quotes doubled, so a
//! name such as `Customer ID` appears exactly as discovered and a space or a dot
//! inside a name cannot be mistaken for a separator.
//! Declared types are printed verbatim and unquoted.

use noetaxis_core::{ColumnMetadata, Constraint, SourceMetadata, TableId};

/// The marker shown in place of the declared type of an untyped column.
pub const UNTYPED: &str = "(none)";

/// Renders every table of `metadata`, ending with a newline unless there is no table.
pub fn render(metadata: &SourceMetadata) -> String {
    metadata
        .tables()
        .map(|table| {
            let mut lines = vec![format!("table {}", qualified(&table.id))];
            lines.extend(table.columns.iter().map(column));
            lines.extend(table.constraints.iter().map(constraint));
            lines
                .into_iter()
                .map(|line| line + "\n")
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A double-quoted identifier, with embedded double quotes doubled.
fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The schema-qualified name of a table.
fn qualified(table: &TableId) -> String {
    format!("{}.{}", quoted(table.schema().name()), quoted(table.name()))
}

/// A parenthesized, comma-separated list of quoted column names.
fn columns(names: &[String]) -> String {
    let names: Vec<String> = names.iter().map(|name| quoted(name)).collect();
    format!("({})", names.join(", "))
}

fn column(column: &ColumnMetadata) -> String {
    format!(
        "  {} {} {} {}",
        column.ordinal.saturating_add(1),
        quoted(&column.name),
        column.declared_type.as_deref().unwrap_or(UNTYPED),
        if column.nullable { "NULL" } else { "NOT NULL" },
    )
}

fn constraint(constraint: &Constraint) -> String {
    let name = constraint
        .name()
        .map(|name| format!("CONSTRAINT {} ", quoted(name)))
        .unwrap_or_default();
    let body = match constraint {
        Constraint::PrimaryKey { columns: keys, .. } => format!("PRIMARY KEY {}", columns(keys)),
        Constraint::ForeignKey {
            columns: keys,
            referenced_table,
            referenced_columns,
            ..
        } => format!(
            "FOREIGN KEY {} REFERENCES {} {}",
            columns(keys),
            qualified(referenced_table),
            columns(referenced_columns),
        ),
        Constraint::Unique { columns: keys, .. } => format!("UNIQUE {}", columns(keys)),
    };
    format!("  {name}{body}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use noetaxis_core::{SchemaId, SchemaMetadata, SourceId, TableMetadata};

    fn col(
        ordinal: usize,
        name: &str,
        declared_type: Option<&str>,
        nullable: bool,
    ) -> ColumnMetadata {
        ColumnMetadata {
            name: name.into(),
            declared_type: declared_type.map(Into::into),
            nullable,
            ordinal,
        }
    }

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    fn sample() -> SourceMetadata {
        let schema = SchemaId::new(SourceId::new("shop"), "main");
        SourceMetadata {
            source: SourceId::new("shop"),
            schemas: vec![SchemaMetadata {
                id: schema.clone(),
                tables: vec![
                    TableMetadata {
                        id: schema.table("Customers"),
                        columns: vec![
                            col(0, "Customer ID", Some("INTEGER"), true),
                            col(1, "email", Some("VARCHAR(40)"), false),
                            col(2, "notes", None, true),
                        ],
                        constraints: vec![
                            Constraint::PrimaryKey {
                                name: None,
                                columns: names(&["Customer ID"]),
                            },
                            Constraint::Unique {
                                name: None,
                                columns: names(&["email"]),
                            },
                        ],
                    },
                    TableMetadata {
                        id: schema.table("OrderItems"),
                        columns: vec![
                            col(0, "order_id", Some("INTEGER"), false),
                            col(1, "line_no", Some("INTEGER"), false),
                            col(2, "Customer ID", Some("INTEGER"), true),
                            col(3, r#"say "hi""#, Some("TEXT"), true),
                        ],
                        constraints: vec![
                            Constraint::PrimaryKey {
                                name: Some("pk_items".into()),
                                columns: names(&["order_id", "line_no"]),
                            },
                            Constraint::ForeignKey {
                                name: None,
                                columns: names(&["Customer ID"]),
                                referenced_table: schema.table("Customers"),
                                referenced_columns: names(&["Customer ID"]),
                            },
                            Constraint::Unique {
                                name: None,
                                columns: names(&["line_no", "Customer ID"]),
                            },
                        ],
                    },
                ],
            }],
        }
    }

    #[test]
    fn renders_every_table_column_and_constraint_in_order() {
        let expected = concat!(
            "table \"main\".\"Customers\"\n",
            "  1 \"Customer ID\" INTEGER NULL\n",
            "  2 \"email\" VARCHAR(40) NOT NULL\n",
            "  3 \"notes\" (none) NULL\n",
            "  PRIMARY KEY (\"Customer ID\")\n",
            "  UNIQUE (\"email\")\n",
            "\n",
            "table \"main\".\"OrderItems\"\n",
            "  1 \"order_id\" INTEGER NOT NULL\n",
            "  2 \"line_no\" INTEGER NOT NULL\n",
            "  3 \"Customer ID\" INTEGER NULL\n",
            "  4 \"say \"\"hi\"\"\" TEXT NULL\n",
            "  CONSTRAINT \"pk_items\" PRIMARY KEY (\"order_id\", \"line_no\")\n",
            "  FOREIGN KEY (\"Customer ID\") REFERENCES \"main\".\"Customers\" (\"Customer ID\")\n",
            "  UNIQUE (\"line_no\", \"Customer ID\")\n",
        );
        assert_eq!(render(&sample()), expected);
    }

    #[test]
    fn identifiers_keep_their_exact_case_and_spacing() {
        let text = render(&sample());
        assert!(text.contains("\"OrderItems\""));
        assert!(text.contains("\"Customer ID\""));
        assert!(!text.contains("orderitems"));
        assert!(!text.contains("ORDERITEMS"));
        assert!(!text.contains("customer_id"));
    }

    #[test]
    fn a_source_without_tables_renders_nothing() {
        let empty = SourceMetadata {
            source: SourceId::new("empty"),
            schemas: vec![SchemaMetadata {
                id: SchemaId::new(SourceId::new("empty"), "main"),
                tables: Vec::new(),
            }],
        };
        assert_eq!(render(&empty), "");
    }
}
