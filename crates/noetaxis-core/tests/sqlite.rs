//! The read-only SQLite connector against the committed fixture.
//!
//! These tests never open `fixtures/sample.db` read-write; every database they
//! build or write lives under `CARGO_TARGET_TMPDIR`.

#![cfg(feature = "sqlite")]

use std::fs;
use std::path::{Path, PathBuf};

use noetaxis_core::sqlite::SqliteConnector;
use noetaxis_core::{
    Capability, ColumnMetadata, Connection, Connector, Constraint, Error, QueryOptions, SchemaId,
    SchemaMetadata, Secret, SourceConfig, SourceId, SourceKind, SourceMetadata, Support,
    TableMetadata,
};

const SOURCE: &str = "sample";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample.db")
}

/// A fresh path under the target tmp dir, with any leftover from a previous run removed.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("noetaxis-core-sqlite");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    if path.exists() {
        fs::remove_file(&path).unwrap();
    }
    path
}

fn connector(path: &Path) -> SqliteConnector {
    let config = SourceConfig::new(SOURCE, SourceKind::Sqlite, path.to_str().unwrap()).unwrap();
    SqliteConnector::from_config(config).unwrap()
}

fn discover(path: &Path) -> SourceMetadata {
    connector(path).connect().unwrap().discover().unwrap()
}

fn column(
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

fn names(columns: &[&str]) -> Vec<String> {
    columns.iter().map(|&column| column.to_string()).collect()
}

fn primary_key(columns: &[&str]) -> Constraint {
    Constraint::PrimaryKey {
        name: None,
        columns: names(columns),
    }
}

fn unique(columns: &[&str]) -> Constraint {
    Constraint::Unique {
        name: None,
        columns: names(columns),
    }
}

fn foreign_key(
    schema: &SchemaId,
    columns: &[&str],
    table: &str,
    referenced: &[&str],
) -> Constraint {
    Constraint::ForeignKey {
        name: None,
        columns: names(columns),
        referenced_table: schema.table(table),
        referenced_columns: names(referenced),
    }
}

/// `fixtures/sample.sql`, written out by hand.
fn expected() -> SourceMetadata {
    const NOT_NULL: bool = false;
    const NULL: bool = true;
    let schema = SchemaId::new(SourceId::new(SOURCE), "main");
    let table = |name: &str, columns, constraints| TableMetadata {
        id: schema.table(name),
        columns,
        constraints,
    };

    let tables = vec![
        table(
            "Customers",
            vec![
                // A rowid alias declares no NOT NULL, and SQLite reports none.
                column(0, "Customer ID", Some("INTEGER"), NULL),
                column(1, "email", Some("VARCHAR(40)"), NOT_NULL),
                column(2, "Display Name", Some("TEXT"), NULL),
                column(3, "is_active", Some("BOOLEAN"), NOT_NULL),
                column(4, "created_at", Some("TIMESTAMP"), NULL),
                column(5, "notes", None, NULL),
            ],
            vec![primary_key(&["Customer ID"]), unique(&["email"])],
        ),
        table(
            "OrderItems",
            vec![
                column(0, "order_id", Some("INTEGER"), NOT_NULL),
                column(1, "line_no", Some("INTEGER"), NOT_NULL),
                column(2, "sku", Some("TEXT"), NOT_NULL),
                column(3, "quantity", Some("INTEGER"), NOT_NULL),
                column(4, "unit_price", Some("DECIMAL(10,2)"), NULL),
            ],
            vec![
                primary_key(&["order_id", "line_no"]),
                foreign_key(&schema, &["sku"], "Products", &["sku"]),
                foreign_key(&schema, &["order_id"], "Orders", &["id"]),
            ],
        ),
        table(
            "Orders",
            vec![
                column(0, "id", Some("INTEGER"), NOT_NULL),
                column(1, "Customer ID", Some("INTEGER"), NOT_NULL),
                column(2, "region", Some("TEXT"), NOT_NULL),
                column(3, "order_number", Some("INTEGER"), NOT_NULL),
                column(4, "placed_at", Some("TIMESTAMP"), NOT_NULL),
                column(5, "total", Some("DECIMAL(10,2)"), NULL),
            ],
            vec![
                primary_key(&["id"]),
                unique(&["region", "order_number"]),
                foreign_key(&schema, &["Customer ID"], "Customers", &["Customer ID"]),
            ],
        ),
        table(
            "Products",
            vec![
                column(0, "sku", Some("TEXT"), NOT_NULL),
                column(1, "name", Some("TEXT"), NOT_NULL),
                column(2, "price", Some("DECIMAL(10,2)"), NOT_NULL),
                column(3, "thumbnail", Some("BLOB"), NULL),
            ],
            vec![primary_key(&["sku"])],
        ),
        table(
            "Shipments",
            vec![
                column(0, "id", Some("INTEGER"), NULL),
                column(1, "order_id", Some("INTEGER"), NOT_NULL),
                column(2, "line_no", Some("INTEGER"), NOT_NULL),
                column(3, "shipped_at", Some("TIMESTAMP"), NULL),
            ],
            vec![
                primary_key(&["id"]),
                foreign_key(
                    &schema,
                    &["order_id", "line_no"],
                    "OrderItems",
                    &["order_id", "line_no"],
                ),
            ],
        ),
    ];

    SourceMetadata {
        source: SourceId::new(SOURCE),
        schemas: vec![SchemaMetadata { id: schema, tables }],
    }
}

#[test]
fn discovers_the_full_fixture_schema() {
    assert_eq!(discover(&fixture()), expected());
}

#[test]
fn identifiers_keep_their_exact_case() {
    let metadata = discover(&fixture());
    let schema = SchemaId::new(SourceId::new(SOURCE), "main");

    let tables: Vec<&str> = metadata.tables().map(|table| table.id.name()).collect();
    assert!(tables.contains(&"OrderItems"));
    assert!(!tables.contains(&"orderitems"));
    assert!(!tables.contains(&"ORDERITEMS"));
    assert!(metadata.table(&schema.table("orderitems")).is_none());

    let customers = metadata.table(&schema.table("Customers")).unwrap();
    assert_eq!(customers.columns[0].name, "Customer ID");
    assert!(customers.column("customer_id").is_none());
    assert!(customers.column("customer id").is_none());

    let orders = metadata.table(&schema.table("Orders")).unwrap();
    let references_customer = orders.constraints.iter().any(|constraint| {
        matches!(
            constraint,
            Constraint::ForeignKey { columns, referenced_table, referenced_columns, .. }
                if columns == &["Customer ID"]
                    && referenced_table.name() == "Customers"
                    && referenced_columns == &["Customer ID"]
        )
    });
    assert!(references_customer);
}

#[test]
fn sqlite_capabilities_report_what_the_connector_does() {
    let connector = connector(&fixture());
    let mut connection = connector.connect().unwrap();

    for report in [connector.capabilities(), connection.capabilities()] {
        for supported in [
            Capability::MetadataDiscovery,
            Capability::QueryExecution,
            Capability::ResultStreaming,
            Capability::Cancellation,
        ] {
            assert_eq!(report.get(supported), Support::Supported, "{supported}");
        }
        assert_eq!(report.get(Capability::Writes), Support::Unsupported);
        assert_eq!(
            report.get(Capability::MultipleCatalogs),
            Support::Unsupported
        );
        assert_eq!(report.iter().count(), Capability::ALL.len());
    }

    let cancel = connection.cancel_handle();
    assert!(cancel.is_ok(), "{:?}", cancel.err());

    let mut stream = connection
        .execute("SELECT 1 AS one", &QueryOptions::default())
        .unwrap();
    assert_eq!(stream.schema().field(0).name(), "one");
    assert_eq!(stream.next().unwrap().unwrap().num_rows(), 1);
    assert!(stream.next().is_none());
}

#[test]
fn discovery_leaves_fixture_bytes_unchanged() {
    let path = fixture();
    let before = fs::read(&path).unwrap();

    let connection = connector(&path).connect().unwrap();
    connection.discover().unwrap();
    connection.discover().unwrap();
    drop(connection);

    assert_eq!(fs::read(&path).unwrap(), before);
    for suffix in ["-journal", "-wal", "-shm"] {
        let mut sidecar = path.clone().into_os_string();
        sidecar.push(suffix);
        assert!(
            !Path::new(&sidecar).exists(),
            "discovery created {}",
            Path::new(&sidecar).display()
        );
    }
}

#[test]
fn fixture_matches_its_sql_definition() {
    let rebuilt = scratch("rebuilt-sample.db");
    let db = rusqlite::Connection::open(&rebuilt).unwrap();
    db.execute_batch(include_str!("fixtures/sample.sql"))
        .unwrap();
    db.close().unwrap();

    assert_eq!(discover(&rebuilt), discover(&fixture()));

    let tables: Vec<String> = discover(&fixture())
        .tables()
        .map(|table| table.id.name().to_string())
        .collect();
    let rebuilt_rows = table_rows(&rebuilt, &tables);
    assert!(
        rebuilt_rows.iter().all(|(_, rows)| !rows.is_empty()),
        "every fixture table holds rows"
    );
    assert_eq!(rebuilt_rows, table_rows(&fixture(), &tables));
}

/// Every row of each table, opened read-only and in a deterministic order.
fn table_rows(path: &Path, tables: &[String]) -> Vec<(String, Vec<Vec<rusqlite::types::Value>>)> {
    let db =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    tables
        .iter()
        .map(|table| {
            let mut statement = db.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
            let width = statement.column_count();
            let mut rows: Vec<Vec<rusqlite::types::Value>> = statement
                .query_map([], |row| (0..width).map(|index| row.get(index)).collect())
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            rows.sort_by(|left, right| format!("{left:?}").cmp(&format!("{right:?}")));
            (table.clone(), rows)
        })
        .collect()
}

#[test]
fn foreign_keys_resolve_to_declared_names() {
    let path = scratch("case-insensitive-references.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE Parent (Id INTEGER PRIMARY KEY);
         CREATE TABLE child (
             explicit INTEGER REFERENCES parent (ID),
             implicit INTEGER REFERENCES PARENT
         );",
    )
    .unwrap();
    db.close().unwrap();

    let metadata = discover(&path);
    let schema = SchemaId::new(SourceId::new(SOURCE), "main");
    let child = metadata.table(&schema.table("child")).unwrap();
    assert_eq!(
        child.constraints,
        [
            foreign_key(&schema, &["explicit"], "Parent", &["Id"]),
            foreign_key(&schema, &["implicit"], "Parent", &["Id"]),
        ]
    );
}

#[test]
fn generated_columns_are_discovered_at_their_declared_position() {
    let path = scratch("generated-columns.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE t (
             a INTEGER NOT NULL,
             b INTEGER GENERATED ALWAYS AS (a * 2) STORED,
             c TEXT,
             d TEXT AS (c || 'x') VIRTUAL NOT NULL,
             e REAL
         );",
    )
    .unwrap();
    db.close().unwrap();

    let metadata = discover(&path);
    let schema = SchemaId::new(SourceId::new(SOURCE), "main");
    let table = metadata.table(&schema.table("t")).unwrap();
    assert_eq!(
        table.columns,
        [
            column(0, "a", Some("INTEGER"), false),
            column(1, "b", Some("INTEGER"), true),
            column(2, "c", Some("TEXT"), true),
            column(3, "d", Some("TEXT"), false),
            column(4, "e", Some("REAL"), true),
        ]
    );
}

#[test]
fn internal_tables_and_views_are_not_reported() {
    let path = scratch("internal-tables.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE events (id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT);
         INSERT INTO events (kind) VALUES ('created');
         CREATE VIEW recent AS SELECT * FROM events;
         ANALYZE;",
    )
    .unwrap();
    let internal: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name LIKE 'sqlite%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(internal >= 2, "the database should hold internal tables");
    db.close().unwrap();

    let metadata = discover(&path);
    let tables: Vec<&str> = metadata.tables().map(|table| table.id.name()).collect();
    assert_eq!(tables, ["events"]);
}

#[test]
fn missing_path_is_a_connection_error_and_is_not_created() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("noetaxis-core-sqlite");
    fs::create_dir_all(&dir).unwrap();

    for path in [dir.join("missing.db"), dir.join("no-such-dir/missing.db")] {
        let location = path.to_str().unwrap();
        match connector(&path).connect() {
            Err(error @ Error::Connection { .. }) => {
                assert_eq!(
                    error.to_string(),
                    format!("cannot connect to {location}: no such file")
                );
            }
            other => panic!("expected a connection error for {location}, got {other:?}"),
        }
        assert!(!path.exists(), "{location} was created");
    }
    assert!(!dir.join("no-such-dir").exists());
}

#[test]
fn non_sqlite_file_is_a_connection_error() {
    let path = scratch("not-a-database.txt");
    fs::write(
        &path,
        "this is plain text, not a SQLite database\n".repeat(64),
    )
    .unwrap();
    let before = fs::read(&path).unwrap();
    let location = path.to_str().unwrap();

    match connector(&path).connect() {
        Err(error @ Error::Connection { .. }) => {
            let message = error.to_string();
            assert!(message.contains(location), "{message}");
            assert!(message.contains("not a database"), "{message}");
        }
        other => panic!("expected a connection error, got {other:?}"),
    }
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn configuration_must_be_a_sqlite_source_without_credential() {
    let config = SourceConfig::new(SOURCE, SourceKind::Sqlite, "sample.db")
        .unwrap()
        .with_credential(Secret::new("hunter2"));
    match SqliteConnector::from_config(config) {
        Err(error @ Error::Config { .. }) => assert!(!error.to_string().contains("hunter2")),
        other => panic!("expected a config error, got {other:?}"),
    }
}
