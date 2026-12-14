//! Source-qualified identifiers.
//!
//! Every identifier keeps the exact text the source declared.
//! Nothing here lower-cases, trims or otherwise normalizes a name, so `OrderItems`
//! and `orderitems` are different identifiers, and `Customer ID` keeps its space.
//! Equality, hashing and ordering are case-sensitive comparisons of that text.
//!
//! [`Display`](fmt::Display) quotes every part in double quotes, doubling any
//! embedded double quote, so a rendered identifier is never ambiguous: a dot or a
//! space inside a name cannot be confused with a separator.

use std::fmt;

/// Writes `part` as a double-quoted identifier, doubling embedded quotes.
fn write_quoted(f: &mut fmt::Formatter<'_>, part: &str) -> fmt::Result {
    f.write_str("\"")?;
    for (index, piece) in part.split('"').enumerate() {
        if index > 0 {
            f.write_str("\"\"")?;
        }
        f.write_str(piece)?;
    }
    f.write_str("\"")
}

/// The name of a configured data source, such as a SQLite file registered as `shop`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SourceId(String);

impl SourceId {
    /// Creates a source identifier from its name, kept verbatim.
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    /// The source name exactly as given.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_quoted(f, &self.0)
    }
}

/// A schema (or attached database, or catalog namespace) inside a source.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SchemaId {
    source: SourceId,
    name: String,
}

impl SchemaId {
    /// Creates a schema identifier inside `source`, keeping `name` verbatim.
    pub fn new(source: SourceId, name: impl Into<String>) -> Self {
        Self {
            source,
            name: name.into(),
        }
    }

    /// The source this schema belongs to.
    pub fn source(&self) -> &SourceId {
        &self.source
    }

    /// The schema name exactly as declared.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The identifier of a table in this schema.
    pub fn table(&self, name: impl Into<String>) -> TableId {
        TableId::new(self.clone(), name)
    }
}

impl fmt::Display for SchemaId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.", self.source)?;
        write_quoted(f, &self.name)
    }
}

/// A table inside a schema of a source.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TableId {
    schema: SchemaId,
    name: String,
}

impl TableId {
    /// Creates a table identifier inside `schema`, keeping `name` verbatim.
    pub fn new(schema: SchemaId, name: impl Into<String>) -> Self {
        Self {
            schema,
            name: name.into(),
        }
    }

    /// The schema this table belongs to.
    pub fn schema(&self) -> &SchemaId {
        &self.schema
    }

    /// The table name exactly as declared.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The identifier of a column in this table.
    pub fn column(&self, name: impl Into<String>) -> ColumnId {
        ColumnId::new(self.clone(), name)
    }
}

impl fmt::Display for TableId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.", self.schema)?;
        write_quoted(f, &self.name)
    }
}

/// A column of a table.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ColumnId {
    table: TableId,
    name: String,
}

impl ColumnId {
    /// Creates a column identifier inside `table`, keeping `name` verbatim.
    pub fn new(table: TableId, name: impl Into<String>) -> Self {
        Self {
            table,
            name: name.into(),
        }
    }

    /// The table this column belongs to.
    pub fn table(&self) -> &TableId {
        &self.table
    }

    /// The column name exactly as declared.
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl fmt::Display for ColumnId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.", self.table)?;
        write_quoted(f, &self.name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn main_schema() -> SchemaId {
        SchemaId::new(SourceId::new("shop"), "main")
    }

    #[test]
    fn identifiers_keep_their_original_case_and_spacing() {
        let table = main_schema().table("OrderItems");
        let column = table.column("Customer ID");

        assert_eq!(table.name(), "OrderItems");
        assert_eq!(column.name(), "Customer ID");
        assert_eq!(column.table(), &table);
        assert_eq!(table.schema().source().as_str(), "shop");
    }

    #[test]
    fn identifiers_are_not_trimmed() {
        let padded = main_schema().table(" Orders ");
        assert_eq!(padded.name(), " Orders ");
        assert_ne!(padded, main_schema().table("Orders"));
    }

    #[test]
    fn identifiers_differing_only_in_case_are_distinct() {
        let mixed = main_schema().table("OrderItems");
        let lower = main_schema().table("orderitems");
        let upper = main_schema().table("ORDERITEMS");

        assert_ne!(mixed, lower);
        assert_ne!(mixed, upper);
        assert_ne!(mixed.cmp(&lower), std::cmp::Ordering::Equal);

        let set: HashSet<TableId> = [mixed, lower, upper].into_iter().collect();
        assert_eq!(set.len(), 3);

        assert_ne!(
            main_schema().table("t").column("Customer ID"),
            main_schema().table("t").column("customer id")
        );
    }

    #[test]
    fn display_quotes_every_part_unambiguously() {
        let column = main_schema().table("OrderItems").column("Customer ID");
        assert_eq!(
            column.to_string(),
            r#""shop"."main"."OrderItems"."Customer ID""#
        );

        // A dot inside a name stays inside its quotes, and quotes are doubled.
        let dotted = main_schema().table("a.b").column(r#"say "hi""#);
        assert_eq!(dotted.to_string(), r#""shop"."main"."a.b"."say ""hi""""#);
        assert_ne!(
            dotted.to_string(),
            SchemaId::new(SourceId::new("shop"), "main.a")
                .table("b")
                .column(r#"say "hi""#)
                .to_string()
        );
    }
}
