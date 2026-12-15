//! `noetaxis schema <PATH>` run as a real process on a CSV, a Parquet and a JSON
//! file and on a DuckDB database file, all routed to embedded DuckDB.
//!
//! The fixtures are only ever read: each test compares their bytes and the
//! listing of their directory before and after.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

const USERS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/data/users.csv");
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

const USERS_SCHEMA: &str = r#"table "main"."users"
  1 "id" BIGINT NULL
  2 "name" VARCHAR NULL
  3 "plan" VARCHAR NULL
"#;

const ORDERS_SCHEMA: &str = r#"table "main"."orders"
  1 "order_id" BIGINT NULL
  2 "customer" VARCHAR NULL
  3 "amount" DOUBLE NULL
  4 "ordered_on" DATE NULL
  5 "shipped" BOOLEAN NULL
"#;

const PRODUCTS_SCHEMA: &str = r#"table "main"."products"
  1 "id" BIGINT NULL
  2 "name" VARCHAR NULL
  3 "price" DOUBLE NULL
  4 "category" VARCHAR NULL
  5 "stock" BIGINT NULL
"#;

/// The table and the view of the DuckDB database fixture, as its README records
/// them.
const WAREHOUSE_SCHEMA: &str = r#"table "main"."orders"
  1 "order_id" BIGINT NOT NULL
  2 "customer" VARCHAR NOT NULL
  3 "amount" DOUBLE NULL
  4 "ordered_on" DATE NOT NULL
  5 "shipped" BOOLEAN NOT NULL

table "main"."shipped_orders"
  1 "order_id" BIGINT NULL
  2 "customer" VARCHAR NULL
  3 "amount" DOUBLE NULL
"#;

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

/// Runs `schema` on `path` twice and checks it prints `expected` both times,
/// with an empty stderr, and leaves the file and its directory as they were.
fn assert_schema(path: &str, expected: &str) {
    let before = fs::read(path).unwrap();
    let listing = siblings(path);

    let first = noetaxis(&["schema", path]);
    assert!(first.status.success(), "stderr: {}", text(&first.stderr));
    assert!(first.stderr.is_empty(), "stderr: {}", text(&first.stderr));
    assert_eq!(text(&first.stdout), expected, "{path}");

    let second = noetaxis(&["schema", path]);
    assert!(second.status.success(), "stderr: {}", text(&second.stderr));
    assert_eq!(first.stdout, second.stdout, "{path}");

    assert_eq!(fs::read(path).unwrap(), before, "{path} changed");
    assert_eq!(siblings(path), listing, "{path}");
}

#[test]
fn schema_of_a_csv_file() {
    assert_schema(USERS, USERS_SCHEMA);
}

#[test]
fn schema_of_a_parquet_file() {
    assert_schema(ORDERS, ORDERS_SCHEMA);
}

#[test]
fn schema_of_a_json_file() {
    assert_schema(PRODUCTS, PRODUCTS_SCHEMA);
}

#[test]
fn schema_of_a_duckdb_database_lists_its_table_and_view() {
    assert_schema(WAREHOUSE, WAREHOUSE_SCHEMA);
}
