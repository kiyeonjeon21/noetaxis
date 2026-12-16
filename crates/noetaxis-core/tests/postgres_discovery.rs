//! Metadata discovery of the PostgreSQL connector against the fixture server.
//!
//! The expected metadata is built from `fixtures/postgres.sql`.
//! `postgres_support` describes the server and when these tests skip or fail.

#![cfg(feature = "postgres")]

mod postgres_support;

use noetaxis_core::postgres::PostgresConnector;
use noetaxis_core::{
    ColumnMetadata, Connection, Connector, Constraint, SchemaId, SchemaMetadata, SourceId,
    SourceMetadata, TableMetadata,
};

use postgres_support::{Url, server};

const SOURCE: &str = "fixture";

fn discover(url: &Url) -> SourceMetadata {
    PostgresConnector::from_url(SOURCE, &url.build())
        .unwrap()
        .connect()
        .unwrap()
        .discover()
        .unwrap()
}

fn schema_id(name: &str) -> SchemaId {
    SchemaId::new(SourceId::new(SOURCE), name)
}

fn column(ordinal: usize, name: &str, declared_type: &str, nullable: bool) -> ColumnMetadata {
    ColumnMetadata {
        name: name.into(),
        declared_type: Some(declared_type.into()),
        nullable,
        ordinal,
    }
}

fn names(columns: &[&str]) -> Vec<String> {
    columns.iter().map(|&column| column.to_string()).collect()
}

fn primary_key(name: &str, columns: &[&str]) -> Constraint {
    Constraint::PrimaryKey {
        name: Some(name.into()),
        columns: names(columns),
    }
}

fn unique(name: &str, columns: &[&str]) -> Constraint {
    Constraint::Unique {
        name: Some(name.into()),
        columns: names(columns),
    }
}

fn foreign_key(
    name: &str,
    columns: &[&str],
    (schema, table): (&str, &str),
    referenced_columns: &[&str],
) -> Constraint {
    Constraint::ForeignKey {
        name: Some(name.into()),
        columns: names(columns),
        referenced_table: schema_id(schema).table(table),
        referenced_columns: names(referenced_columns),
    }
}

fn table(
    schema: &str,
    name: &str,
    columns: Vec<ColumnMetadata>,
    constraints: Vec<Constraint>,
) -> TableMetadata {
    TableMetadata {
        id: schema_id(schema).table(name),
        columns,
        constraints,
    }
}

/// The metadata `fixtures/postgres.sql` declares, in the documented order:
/// schemas, tables and constraint names compared byte by byte, so `OrderItems`
/// sorts before `audit_log`.
fn expected() -> SourceMetadata {
    SourceMetadata {
        source: SourceId::new(SOURCE),
        schemas: vec![
            SchemaMetadata {
                id: schema_id("analytics"),
                tables: vec![
                    table(
                        "analytics",
                        "events",
                        vec![
                            column(0, "id", "integer", false),
                            column(1, "customer_id", "integer", true),
                            column(2, "kind", "text", false),
                            column(3, "payload", "text", true),
                        ],
                        vec![
                            primary_key("events_pkey", &["id"]),
                            foreign_key(
                                "events_customer_id_fkey",
                                &["customer_id"],
                                ("shop", "customers"),
                                &["id"],
                            ),
                        ],
                    ),
                    table(
                        "analytics",
                        "type_samples",
                        [
                            ("id", "integer"),
                            ("flag", "boolean"),
                            ("small", "smallint"),
                            ("medium", "integer"),
                            ("large", "bigint"),
                            ("ratio", "real"),
                            ("measure", "double precision"),
                            ("price", "numeric(10,2)"),
                            ("amount", "numeric"),
                            ("wide", "numeric(50,10)"),
                            ("label", "text"),
                            ("code", "character varying(8)"),
                            ("fixed", "character(4)"),
                            ("payload", "bytea"),
                            ("day", "date"),
                            ("clock", "time without time zone"),
                            ("moment", "timestamp without time zone"),
                            ("instant", "timestamp with time zone"),
                            ("span", "interval"),
                            ("token", "uuid"),
                            ("doc", "json"),
                            ("docb", "jsonb"),
                            ("status", "shop.order_status"),
                            ("counts", "integer[]"),
                            ("tags", "text[]"),
                        ]
                        .into_iter()
                        .enumerate()
                        .map(|(ordinal, (name, declared_type))| {
                            column(ordinal, name, declared_type, name != "id")
                        })
                        .collect(),
                        vec![primary_key("type_samples_pkey", &["id"])],
                    ),
                ],
            },
            SchemaMetadata {
                id: schema_id("ledger"),
                tables: vec![
                    table(
                        "ledger",
                        "accounts",
                        vec![
                            column(0, "id", "integer", false),
                            column(1, "holder", "text", false),
                        ],
                        vec![primary_key("accounts_pkey", &["id"])],
                    ),
                    table(
                        "ledger",
                        "payroll",
                        vec![
                            column(0, "id", "integer", false),
                            column(1, "salary", "bigint", false),
                        ],
                        vec![primary_key("payroll_pkey", &["id"])],
                    ),
                    table(
                        "ledger",
                        "statements",
                        vec![
                            column(0, "id", "integer", false),
                            column(1, "account_id", "integer", false),
                            column(2, "period", "date", false),
                        ],
                        vec![primary_key("statements_pkey", &["id"])],
                    ),
                    table(
                        "ledger",
                        "transfers",
                        vec![
                            column(0, "id", "integer", false),
                            column(1, "payer", "integer", false),
                            column(2, "cents", "bigint", false),
                        ],
                        vec![
                            primary_key("transfers_pkey", &["id"]),
                            foreign_key(
                                "transfers_payer_fkey",
                                &["payer"],
                                ("ledger", "accounts"),
                                &["id"],
                            ),
                        ],
                    ),
                ],
            },
            SchemaMetadata {
                id: schema_id("public"),
                tables: Vec::new(),
            },
            SchemaMetadata {
                id: schema_id("shop"),
                tables: vec![
                    table(
                        "shop",
                        "OrderItems",
                        vec![
                            column(0, "order_id", "bigint", false),
                            column(1, "product_id", "integer", false),
                            column(2, "quantity", "smallint", false),
                            column(3, "unitPrice", "numeric(10,2)", false),
                        ],
                        vec![
                            primary_key("OrderItems_pkey", &["order_id", "product_id"]),
                            foreign_key(
                                "OrderItems_order_id_fkey",
                                &["order_id"],
                                ("shop", "orders"),
                                &["id"],
                            ),
                            foreign_key(
                                "OrderItems_product_id_fkey",
                                &["product_id"],
                                ("shop", "products"),
                                &["id"],
                            ),
                        ],
                    ),
                    table(
                        "shop",
                        "audit_log",
                        vec![column(0, "message", "text", false)],
                        Vec::new(),
                    ),
                    table(
                        "shop",
                        "customer_orders",
                        vec![
                            column(0, "customer_id", "integer", true),
                            column(1, "customer_name", "text", true),
                            column(2, "order_id", "bigint", true),
                            column(3, "status", "text", true),
                        ],
                        Vec::new(),
                    ),
                    table(
                        "shop",
                        "customers",
                        vec![
                            column(0, "id", "integer", false),
                            column(1, "email", "character varying(40)", false),
                            column(2, "name", "text", false),
                            column(3, "city", "text", true),
                        ],
                        vec![
                            primary_key("customers_pkey", &["id"]),
                            unique("customers_email_key", &["email"]),
                        ],
                    ),
                    table(
                        "shop",
                        "orders",
                        vec![
                            column(0, "id", "bigint", false),
                            column(1, "customer_id", "integer", false),
                            column(2, "status", "text", false),
                            column(3, "note", "text", true),
                        ],
                        vec![
                            primary_key("orders_pkey", &["id"]),
                            foreign_key(
                                "orders_customer_id_fkey",
                                &["customer_id"],
                                ("shop", "customers"),
                                &["id"],
                            ),
                        ],
                    ),
                    table(
                        "shop",
                        "products",
                        vec![
                            column(0, "id", "integer", false),
                            column(1, "sku", "text", false),
                            column(2, "title", "text", false),
                            column(3, "price", "numeric(10,2)", false),
                            column(4, "active", "boolean", false),
                            column(5, "description", "text", true),
                        ],
                        vec![
                            primary_key("products_pkey", &["id"]),
                            unique("products_sku_key", &["sku"]),
                        ],
                    ),
                ],
            },
        ],
    }
}

#[test]
fn discovery_matches_the_fixture_exactly() {
    let Some(server) = server() else { return };
    assert_eq!(discover(&server.reader()), expected());
}

#[test]
fn discovery_lists_the_same_catalog_for_any_role() {
    let Some(server) = server() else { return };
    // The catalog lists every relation, not only those the role may read,
    // such as `ledger.payroll`, on which the reader has no SELECT.
    let reader = discover(&server.reader());
    assert!(
        reader
            .table(&schema_id("ledger").table("payroll"))
            .is_some()
    );
    assert_eq!(discover(&server.admin()), reader);
}

#[test]
fn a_quoted_mixed_case_table_and_column_keep_their_case() {
    let Some(server) = server() else { return };
    let metadata = discover(&server.reader());
    let shop = schema_id("shop");

    let items = metadata.table(&shop.table("OrderItems")).unwrap();
    assert_eq!(items.id.name(), "OrderItems");
    assert!(metadata.table(&shop.table("orderitems")).is_none());

    let price = items.column("unitPrice").unwrap();
    assert_eq!(price.name, "unitPrice");
    assert_eq!(price.ordinal, 3);
    assert_eq!(price.declared_type.as_deref(), Some("numeric(10,2)"));
    assert!(!price.nullable);
    assert!(items.column("unitprice").is_none());
}

#[test]
fn the_view_is_listed_with_its_columns() {
    let Some(server) = server() else { return };
    let metadata = discover(&server.reader());
    let view = metadata
        .table(&schema_id("shop").table("customer_orders"))
        .unwrap();
    assert_eq!(
        view.columns,
        vec![
            column(0, "customer_id", "integer", true),
            column(1, "customer_name", "text", true),
            column(2, "order_id", "bigint", true),
            column(3, "status", "text", true),
        ]
    );
    assert_eq!(view.constraints, Vec::new());
}

#[test]
fn foreign_keys_name_the_referenced_table_and_columns() {
    let Some(server) = server() else { return };
    let metadata = discover(&server.reader());

    let items = metadata
        .table(&schema_id("shop").table("OrderItems"))
        .unwrap();
    assert_eq!(
        items.primary_key(),
        Some(&primary_key("OrderItems_pkey", &["order_id", "product_id"]))
    );
    let Some(Constraint::ForeignKey {
        name,
        columns,
        referenced_table,
        referenced_columns,
    }) = items.constraints.get(1)
    else {
        panic!("expected a foreign key, got {:?}", items.constraints);
    };
    assert_eq!(name.as_deref(), Some("OrderItems_order_id_fkey"));
    assert_eq!(columns, &["order_id"]);
    assert_eq!(referenced_table, &schema_id("shop").table("orders"));
    assert_eq!(referenced_columns, &["id"]);

    // A foreign key into another schema names that schema.
    let events = metadata
        .table(&schema_id("analytics").table("events"))
        .unwrap();
    assert_eq!(
        events.constraints.get(1),
        Some(&foreign_key(
            "events_customer_id_fkey",
            &["customer_id"],
            ("shop", "customers"),
            &["id"],
        ))
    );
}

#[test]
fn system_schemas_are_absent_and_an_empty_schema_is_listed() {
    let Some(server) = server() else { return };
    let metadata = discover(&server.reader());
    let schemas: Vec<&str> = metadata
        .schemas
        .iter()
        .map(|schema| schema.id.name())
        .collect();
    assert_eq!(schemas, ["analytics", "ledger", "public", "shop"]);
    for system in ["pg_catalog", "information_schema", "pg_toast"] {
        assert!(!schemas.contains(&system), "{system} in {schemas:?}");
    }
    assert!(
        metadata
            .tables()
            .all(|table| table.id.schema().source().as_str() == SOURCE)
    );
}
