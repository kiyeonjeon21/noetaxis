//! `noetaxis profile <PATH>...` and `noetaxis discover <PATH>...` run as real
//! processes on the SQLite fixture, on a DuckDB database file and on CSV,
//! Parquet and JSON files: one JSON document with the exactness of every
//! statistic, the observations, and the kind, provenance and observation time
//! of every relationship.
//!
//! The fixtures are only ever read: the tests compare their bytes and the
//! listing of their directory before and after.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

const USERS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/data/users.csv");
const PAYMENTS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/data/payments.csv"
);
const ORDERS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../noetaxis-core/tests/fixtures/orders.parquet"
);
const PRODUCTS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../noetaxis-core/tests/fixtures/products.json"
);
const WAREHOUSE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../noetaxis-core/tests/fixtures/warehouse.duckdb"
);
const SAMPLE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../noetaxis-core/tests/fixtures/sample.db"
);

/// Every field of a table in the `profile` document.
const TABLE_FIELDS: [&str; 6] = [
    "tableName",
    "rowCount",
    "columnCount",
    "columns",
    "rowCountExactness",
    "sampleSize",
];

/// The statistics the `exactness` of a column marks.
const COLUMN_STATISTICS: [&str; 6] = [
    "nullCount",
    "distinctCount",
    "min",
    "max",
    "avg",
    "topValues",
];

/// Every field of a relationship in the `discover` document.
const RELATIONSHIP_FIELDS: [&str; 9] = [
    "key",
    "from",
    "to",
    "confidence",
    "cardinality",
    "signals",
    "kind",
    "provenance",
    "observedAt",
];

/// Every field of an observation.
const OBSERVATION_FIELDS: [&str; 5] = ["schema", "table", "column", "kind", "reason"];

/// The four signals of a relationship.
const SIGNALS: [&str; 4] = [
    "valueOverlap",
    "nameSimilarity",
    "typeMatch",
    "cardinalityShape",
];

fn noetaxis(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .args(args)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// The sorted names of the entries in the directory of `path`.
fn siblings(path: &str) -> Vec<String> {
    let dir = Path::new(path).parent().unwrap();
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The milliseconds since the Unix epoch now.
fn now_millis() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

/// The one JSON document `command` prints for `sources`, after `flags`; the
/// command must exit 0 without writing to stderr, print the document and one
/// newline, and leave every source and its directory as they were.
fn run(command: &str, flags: &[&str], sources: &[&str]) -> Value {
    let before: Vec<(Vec<u8>, Vec<String>)> = sources
        .iter()
        .map(|source| (fs::read(source).unwrap(), siblings(source)))
        .collect();

    let mut args = vec![command];
    args.extend_from_slice(flags);
    args.extend_from_slice(sources);
    let output = noetaxis(&args);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{args:?}: {stderr}");
    assert!(stderr.is_empty(), "{args:?}: {stderr}");
    let stdout = text(&output.stdout);
    assert!(stdout.ends_with("}\n"), "{args:?}: {stdout}");
    assert_eq!(stdout.matches('\n').count(), 1, "{args:?}: {stdout}");

    for (source, (bytes, listing)) in sources.iter().zip(before) {
        assert_eq!(fs::read(source).unwrap(), bytes, "{source} changed");
        assert_eq!(siblings(source), listing, "{source}");
    }
    serde_json::from_str(&stdout).unwrap()
}

/// Asserts that the object `value` has exactly the keys `expected`.
fn assert_keys(value: &Value, expected: &[&str]) {
    let keys: BTreeSet<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let expected: BTreeSet<&str> = expected.iter().copied().collect();
    assert_eq!(keys, expected, "{value}");
}

/// The observations of `document`, each checked to have every field.
fn observations(document: &Value) -> &[Value] {
    let observations = document["observations"].as_array().unwrap();
    for observation in observations {
        assert_keys(observation, &OBSERVATION_FIELDS);
    }
    observations
}

/// The tables of the profile document `document`, each checked to have every
/// field and an exactness for every statistic of every column.
fn tables(document: &Value) -> &[Value] {
    assert_keys(document, &["tables", "observations"]);
    let tables = document["tables"].as_array().unwrap();
    for table in tables {
        assert_keys(table, &TABLE_FIELDS);
        for column in table["columns"].as_array().unwrap() {
            assert_keys(&column["exactness"], &COLUMN_STATISTICS);
        }
    }
    tables
}

/// The table names of `tables`, in order.
fn names(tables: &[Value]) -> Vec<&str> {
    tables
        .iter()
        .map(|table| table["tableName"].as_str().unwrap())
        .collect()
}

/// The table `name` of `tables`.
fn table<'a>(tables: &'a [Value], name: &str) -> &'a Value {
    tables
        .iter()
        .find(|table| table["tableName"] == name)
        .unwrap_or_else(|| panic!("no table {name}"))
}

/// The name and kind of every column of `table`, in order.
fn kinds(table: &Value) -> Vec<(&str, &str)> {
    table["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|column| {
            (
                column["name"].as_str().unwrap(),
                column["kind"].as_str().unwrap(),
            )
        })
        .collect()
}

/// Asserts that every statistic of every column of `table` is `exactness`.
fn assert_columns(table: &Value, exactness: &str) {
    for column in table["columns"].as_array().unwrap() {
        for statistic in COLUMN_STATISTICS {
            assert_eq!(column["exactness"][statistic], exactness, "{column}");
        }
    }
}

/// Asserts that `table` was read whole: its row count and every statistic
/// exact, and no sample size.
fn assert_exact(table: &Value) {
    assert_eq!(table["rowCountExactness"], "exact", "{table}");
    assert_eq!(table["sampleSize"], Value::Null, "{table}");
    assert_columns(table, "exact");
}

/// The relationships of the `discover` document for `sources`, each checked
/// to have every field, a key naming its endpoints and the one `observedAt` of
/// the run, taken while it ran.
fn discover(sources: &[&str]) -> Value {
    let before = now_millis();
    let document = run("discover", &[], sources);
    let after = now_millis();
    assert_keys(&document, &["relationships", "observations"]);
    let relationships = document["relationships"].as_array().unwrap();
    for relationship in relationships {
        assert_keys(relationship, &RELATIONSHIP_FIELDS);
        assert_keys(&relationship["signals"], &SIGNALS);
        assert_keys(&relationship["provenance"], &["source", "constraint"]);
        let observed_at = relationship["observedAt"].as_u64().unwrap();
        assert!(
            (before..=after).contains(&observed_at),
            "{before} {observed_at} {after}"
        );
        assert_eq!(relationship["observedAt"], relationships[0]["observedAt"]);
        let endpoint = |side: &str| {
            format!(
                "{}.{}",
                relationship[side]["table"].as_str().unwrap(),
                relationship[side]["column"].as_str().unwrap()
            )
        };
        assert_eq!(
            relationship["key"],
            format!("{}->{}", endpoint("from"), endpoint("to"))
        );
    }
    document
}

/// The keys of the relationships of `document`, in order.
fn keys(document: &Value) -> Vec<&str> {
    document["relationships"]
        .as_array()
        .unwrap()
        .iter()
        .map(|relationship| relationship["key"].as_str().unwrap())
        .collect()
}

/// The relationship with `key` of `document`.
fn relationship<'a>(document: &'a Value, key: &str) -> &'a Value {
    document["relationships"]
        .as_array()
        .unwrap()
        .iter()
        .find(|relationship| relationship["key"] == key)
        .unwrap_or_else(|| panic!("no relationship {key}: {document}"))
}

/// Asserts that every relationship of `document` is inferred, as for sources
/// that declare no foreign key.
fn assert_all_inferred(document: &Value) {
    for relationship in document["relationships"].as_array().unwrap() {
        assert_eq!(relationship["kind"], "inferred", "{relationship}");
        assert_eq!(
            relationship["provenance"],
            json!({"source": "inference", "constraint": null}),
            "{relationship}"
        );
    }
}

#[test]
fn profile_reads_every_table_of_sample_db_with_native_kinds() {
    let document = run("profile", &[], &[SAMPLE]);
    let tables = tables(&document);
    assert_eq!(
        names(tables),
        ["Customers", "OrderItems", "Orders", "Products", "Shipments"]
    );
    for table in tables {
        assert_exact(table);
    }
    assert!(observations(&document).is_empty(), "{document}");

    assert_eq!(table(tables, "Customers")["rowCount"], 4);
    assert_eq!(
        kinds(table(tables, "Customers")),
        [
            ("Customer ID", "numeric"),
            ("email", "text"),
            ("Display Name", "text"),
            ("is_active", "numeric"),
            ("created_at", "text"),
            ("notes", "text"),
        ]
    );
    // The BLOB column is read as hexadecimal text.
    let products = table(tables, "Products");
    assert_eq!(
        kinds(products),
        [
            ("sku", "text"),
            ("name", "text"),
            ("price", "numeric"),
            ("thumbnail", "other"),
        ]
    );
    let thumbnail = &products["columns"][3];
    assert_eq!(
        thumbnail["topValues"],
        json!([
            {"value": "00FF10", "count": 1},
            {"value": "89504E470D0A1A0A", "count": 1},
        ])
    );
    assert_eq!(products["columns"][2]["max"], 39.95);
}

#[test]
fn discover_reports_the_declared_foreign_keys_of_sample_db() {
    let document = discover(&[SAMPLE]);
    assert_eq!(
        keys(&document),
        [
            "OrderItems.order_id->Orders.id",
            "OrderItems.sku->Products.sku",
            "Orders.Customer ID->Customers.Customer ID",
            "Shipments.order_id->Orders.id",
        ]
    );
    // SQLite names no foreign key, so the constraint is `null`.
    for key in [
        "OrderItems.order_id->Orders.id",
        "OrderItems.sku->Products.sku",
        "Orders.Customer ID->Customers.Customer ID",
    ] {
        let declared = relationship(&document, key);
        assert_eq!(declared["kind"], "declared", "{declared}");
        assert_eq!(
            declared["provenance"],
            json!({"source": "constraint", "constraint": null}),
            "{declared}"
        );
        assert_eq!(declared["confidence"], 100, "{declared}");
        assert_eq!(declared["cardinality"], "many-to-one", "{declared}");
    }
    let inferred = relationship(&document, "Shipments.order_id->Orders.id");
    assert_eq!(inferred["kind"], "inferred", "{inferred}");
    assert_eq!(
        inferred["provenance"],
        json!({"source": "inference", "constraint": null}),
        "{inferred}"
    );

    // The composite foreign key of `Shipments` is an observation.
    let [observation] = observations(&document) else {
        panic!("{document}");
    };
    assert_eq!(observation["schema"], "main");
    assert_eq!(observation["table"], "Shipments");
    assert_eq!(observation["column"], Value::Null);
    assert_eq!(observation["kind"], "composite-foreign-key");
    let reason = observation["reason"].as_str().unwrap();
    assert!(
        reason.contains("(order_id, line_no)") && reason.contains("OrderItems"),
        "{reason}"
    );
}

#[test]
fn a_lowered_row_budget_profiles_sample_db_on_samples() {
    let document = run("profile", &["--row-budget", "3"], &[SAMPLE]);
    let tables = tables(&document);
    // Customers, OrderItems and Orders have more than three rows: their row
    // count is the bound the count stopped at, and their statistics describe a
    // sample of three rows.
    for name in ["Customers", "OrderItems", "Orders"] {
        let table = table(tables, name);
        assert_eq!(table["rowCountExactness"], "estimated", "{table}");
        assert_eq!(table["rowCount"], 4, "{table}");
        assert_eq!(table["sampleSize"], 3, "{table}");
        assert_columns(table, "sampled");
    }
    for name in ["Products", "Shipments"] {
        assert_exact(table(tables, name));
    }
    assert!(observations(&document).is_empty(), "{document}");
}

#[test]
fn profile_and_discover_read_a_duckdb_database_file() {
    let document = run("profile", &[], &[WAREHOUSE]);
    let tables = tables(&document);
    assert_eq!(names(tables), ["orders", "shipped_orders"]);
    for table in tables {
        assert_exact(table);
    }
    assert!(observations(&document).is_empty(), "{document}");
    let orders = table(tables, "orders");
    assert_eq!(orders["rowCount"], 6);
    assert_eq!(
        kinds(orders),
        [
            ("order_id", "numeric"),
            ("customer", "text"),
            ("amount", "numeric"),
            ("ordered_on", "date"),
            ("shipped", "boolean"),
        ]
    );
    assert_eq!(table(tables, "shipped_orders")["rowCount"], 4);

    // DuckDB files declare no foreign key here: every relationship is inferred.
    let document = discover(&[WAREHOUSE]);
    assert!(observations(&document).is_empty(), "{document}");
    assert_all_inferred(&document);
    let shipped = relationship(&document, "shipped_orders.order_id->orders.order_id");
    assert_eq!(shipped["cardinality"], "one-to-one", "{shipped}");
}

#[test]
fn profile_and_discover_read_csv_parquet_and_json_files() {
    let document = run("profile", &[], &[USERS, ORDERS, PRODUCTS]);
    let tables = tables(&document);
    // The tables follow the order of their files.
    assert_eq!(names(tables), ["users", "orders", "products"]);
    for table in tables {
        assert_exact(table);
    }
    assert!(observations(&document).is_empty(), "{document}");
    assert_eq!(
        kinds(table(tables, "users")),
        [("id", "numeric"), ("name", "text"), ("plan", "text")]
    );
    assert_eq!(
        kinds(table(tables, "orders")),
        [
            ("order_id", "numeric"),
            ("customer", "text"),
            ("amount", "numeric"),
            ("ordered_on", "date"),
            ("shipped", "boolean"),
        ]
    );
    let products = table(tables, "products");
    assert_eq!(products["rowCount"], 6);
    assert_eq!(
        kinds(products),
        [
            ("id", "numeric"),
            ("name", "text"),
            ("price", "numeric"),
            ("category", "text"),
            ("stock", "numeric"),
        ]
    );

    // Data files declare no foreign key: every relationship is inferred.
    let document = discover(&[USERS, PAYMENTS, ORDERS, PRODUCTS]);
    assert!(observations(&document).is_empty(), "{document}");
    assert_all_inferred(&document);
    let payments = relationship(&document, "payments.user_id->users.id");
    assert_eq!(payments["confidence"], 100, "{payments}");
    assert_eq!(payments["cardinality"], "many-to-one", "{payments}");
}
