//! Metadata of a source as the source declares it.
//!
//! Names and type text are copied verbatim from the source: a column declared
//! `VARCHAR(20)` keeps that exact `declared_type`, and an untyped column has none.

use crate::ident::{SchemaId, SourceId, TableId};

/// Everything discovered about one source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceMetadata {
    /// The source these schemas belong to.
    pub source: SourceId,
    /// Schemas in the order the source reports them.
    pub schemas: Vec<SchemaMetadata>,
}

impl SourceMetadata {
    /// Every table of every schema, in discovery order.
    pub fn tables(&self) -> impl Iterator<Item = &TableMetadata> {
        self.schemas.iter().flat_map(|schema| schema.tables.iter())
    }

    /// The table with exactly this identifier, if discovered.
    pub fn table(&self, id: &TableId) -> Option<&TableMetadata> {
        self.tables().find(|table| &table.id == id)
    }
}

/// One schema and its tables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaMetadata {
    /// The schema identifier.
    pub id: SchemaId,
    /// Tables in the order the source reports them.
    pub tables: Vec<TableMetadata>,
}

/// One table, its columns and its declared constraints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableMetadata {
    /// The table identifier.
    pub id: TableId,
    /// Columns in declaration order.
    pub columns: Vec<ColumnMetadata>,
    /// Constraints in the order the source reports them.
    pub constraints: Vec<Constraint>,
}

impl TableMetadata {
    /// The column with exactly this name (case-sensitive), if any.
    pub fn column(&self, name: &str) -> Option<&ColumnMetadata> {
        self.columns.iter().find(|column| column.name == name)
    }

    /// The primary key constraint, if the table declares one.
    pub fn primary_key(&self) -> Option<&Constraint> {
        self.constraints
            .iter()
            .find(|constraint| matches!(constraint, Constraint::PrimaryKey { .. }))
    }
}

/// One column as declared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnMetadata {
    /// The column name exactly as declared.
    pub name: String,
    /// The declared type text verbatim, or `None` when the column is untyped.
    pub declared_type: Option<String>,
    /// Whether the column accepts NULL.
    pub nullable: bool,
    /// Zero-based position of the column in its table.
    pub ordinal: usize,
}

/// A declared table constraint.
///
/// Column lists keep the declared order, which matters for composite keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Constraint {
    /// A primary key.
    PrimaryKey {
        /// The constraint name, when the source declares one.
        name: Option<String>,
        /// Key columns in key order.
        columns: Vec<String>,
    },
    /// A foreign key referencing another (or the same) table.
    ForeignKey {
        /// The constraint name, when the source declares one.
        name: Option<String>,
        /// Referencing columns in key order.
        columns: Vec<String>,
        /// The referenced table.
        referenced_table: TableId,
        /// Referenced columns, paired by position with `columns`.
        referenced_columns: Vec<String>,
    },
    /// A uniqueness constraint.
    Unique {
        /// The constraint name, when the source declares one.
        name: Option<String>,
        /// Unique columns in declared order.
        columns: Vec<String>,
    },
}

impl Constraint {
    /// The constraint name, when the source declares one.
    pub fn name(&self) -> Option<&str> {
        match self {
            Self::PrimaryKey { name, .. }
            | Self::ForeignKey { name, .. }
            | Self::Unique { name, .. } => name.as_deref(),
        }
    }

    /// The constrained columns of this table, in declared order.
    pub fn columns(&self) -> &[String] {
        match self {
            Self::PrimaryKey { columns, .. }
            | Self::ForeignKey { columns, .. }
            | Self::Unique { columns, .. } => columns,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> SourceMetadata {
        let schema = SchemaId::new(SourceId::new("shop"), "main");
        let orders = schema.table("Orders");
        let items = schema.table("OrderItems");
        SourceMetadata {
            source: SourceId::new("shop"),
            schemas: vec![SchemaMetadata {
                id: schema,
                tables: vec![
                    TableMetadata {
                        id: orders.clone(),
                        columns: vec![ColumnMetadata {
                            name: "id".into(),
                            declared_type: Some("INTEGER".into()),
                            nullable: false,
                            ordinal: 0,
                        }],
                        constraints: vec![Constraint::PrimaryKey {
                            name: None,
                            columns: vec!["id".into()],
                        }],
                    },
                    TableMetadata {
                        id: items.clone(),
                        columns: vec![
                            ColumnMetadata {
                                name: "order_id".into(),
                                declared_type: Some("INTEGER".into()),
                                nullable: false,
                                ordinal: 0,
                            },
                            ColumnMetadata {
                                name: "Customer ID".into(),
                                declared_type: None,
                                nullable: true,
                                ordinal: 1,
                            },
                        ],
                        constraints: vec![
                            Constraint::PrimaryKey {
                                name: Some("pk_items".into()),
                                columns: vec!["order_id".into(), "Customer ID".into()],
                            },
                            Constraint::ForeignKey {
                                name: None,
                                columns: vec!["order_id".into()],
                                referenced_table: orders,
                                referenced_columns: vec!["id".into()],
                            },
                        ],
                    },
                ],
            }],
        }
    }

    #[test]
    fn lookups_are_exact_and_case_sensitive() {
        let metadata = sample();
        let schema = SchemaId::new(SourceId::new("shop"), "main");

        let items = metadata.table(&schema.table("OrderItems"));
        assert!(items.is_some());
        assert!(metadata.table(&schema.table("orderitems")).is_none());

        let items = items.into_iter().next();
        let column = items.and_then(|table| table.column("Customer ID"));
        assert_eq!(column.map(|c| c.ordinal), Some(1));
        assert_eq!(column.and_then(|c| c.declared_type.clone()), None);
        assert!(
            items
                .and_then(|table| table.column("customer id"))
                .is_none()
        );
    }

    #[test]
    fn constraints_keep_name_and_column_order() {
        let metadata = sample();
        let items = metadata
            .tables()
            .nth(1)
            .map(|table| table.constraints.clone());
        let constraints = items.unwrap_or_default();

        assert_eq!(constraints[0].name(), Some("pk_items"));
        assert_eq!(constraints[0].columns(), ["order_id", "Customer ID"]);
        assert_eq!(constraints[1].name(), None);
        match &constraints[1] {
            Constraint::ForeignKey {
                referenced_table,
                referenced_columns,
                ..
            } => {
                assert_eq!(referenced_table.name(), "Orders");
                assert_eq!(referenced_columns, &["id"]);
            }
            other => panic!("expected a foreign key, got {other:?}"),
        }
        assert_eq!(metadata.tables().count(), 2);
        assert!(metadata.tables().all(|table| table.primary_key().is_some()));
    }
}
