//! `noetaxis query <PATH>... <SQL>` run as a real process on CSV, Parquet and
//! JSON files, alone and together, on a DuckDB database file and on the SQLite
//! fixture.
//!
//! The fixtures are only ever read: the tests compare their bytes and the
//! listing of their directory before and after.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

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

/// The six orders of `orders.parquet` and of the `orders` table of
/// `warehouse.duckdb`, with the DATE and BOOLEAN columns and the NULL amount of
/// order 1004.
const ALL_ORDERS: &str = concat!(
    "order_id\tcustomer\tamount\tordered_on\tshipped\n",
    "1001\t'Alice'\t42.5\t2026-01-03\ttrue\n",
    "1002\t'Bob'\t18.0\t2026-01-04\tfalse\n",
    "1003\t'Carol'\t99.99\t2026-01-04\ttrue\n",
    "1004\t'Dan'\tNULL\t2026-01-05\tfalse\n",
    "1005\t'Erin'\t7.25\t2026-01-06\ttrue\n",
    "1006\t'Alice'\t55.0\t2026-01-07\ttrue\n",
);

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

/// The stdout of `query` on `sources` with `sql`, which must succeed without
/// writing to stderr and leave every source as it was.
fn success(sources: &[&str], sql: &str) -> String {
    let before: Vec<(Vec<u8>, Vec<String>)> = sources
        .iter()
        .map(|source| (fs::read(source).unwrap(), siblings(source)))
        .collect();

    let mut args = vec!["query"];
    args.extend_from_slice(sources);
    args.push(sql);
    let output = noetaxis(&args);
    assert!(output.status.success(), "stderr: {}", text(&output.stderr));
    assert!(output.stderr.is_empty(), "stderr: {}", text(&output.stderr));

    for (source, (bytes, listing)) in sources.iter().zip(before) {
        assert_eq!(fs::read(source).unwrap(), bytes, "{source} changed");
        assert_eq!(siblings(source), listing, "{source}");
    }
    text(&output.stdout)
}

#[test]
fn query_joins_two_csv_files_under_their_derived_names() {
    let stdout = success(
        &[USERS, PAYMENTS],
        "SELECT u.name, count(*) AS payments FROM users u JOIN payments p \
         ON p.user_id = u.id GROUP BY u.name ORDER BY u.name",
    );
    assert_eq!(
        stdout,
        "name\tpayments\n'Alice'\t3\n'Carol'\t3\n'Erin'\t2\n"
    );
}

#[test]
fn query_reads_a_csv_file() {
    let stdout = success(&[USERS], "SELECT * FROM users");
    let expected = concat!(
        "id\tname\tplan\n",
        "1\t'Alice'\t'paid'\n",
        "2\t'Bob'\t'free'\n",
        "3\t'Carol'\t'paid'\n",
        "4\t'Dan'\t'free'\n",
        "5\t'Erin'\t'paid'\n",
    );
    assert_eq!(stdout, expected);
}

#[test]
fn query_reads_every_row_of_a_parquet_file_with_dates_booleans_and_null() {
    assert_eq!(success(&[ORDERS], "SELECT * FROM orders"), ALL_ORDERS);
}

#[test]
fn query_reads_a_json_file() {
    let stdout = success(&[PRODUCTS], "SELECT * FROM products");
    let expected = concat!(
        "id\tname\tprice\tcategory\tstock\n",
        "1\t'Keyboard'\t49.9\t'hardware'\t12\n",
        "2\t'Mouse'\t19.5\t'hardware'\t40\n",
        "3\t'Monitor'\t189.0\t'hardware'\t3\n",
        "4\t'Notebook'\t4.25\tNULL\t120\n",
        "5\t'Pen'\t1.5\t'stationery'\t500\n",
        "6\t'Desk Lamp'\t32.0\t'furniture'\t0\n",
    );
    assert_eq!(stdout, expected);
}

#[test]
fn query_reads_a_table_and_a_view_of_a_duckdb_database() {
    assert_eq!(
        success(&[WAREHOUSE], "SELECT * FROM orders ORDER BY order_id"),
        ALL_ORDERS
    );

    let expected = concat!(
        "order_id\tcustomer\tamount\n",
        "1001\t'Alice'\t42.5\n",
        "1003\t'Carol'\t99.99\n",
        "1005\t'Erin'\t7.25\n",
        "1006\t'Alice'\t55.0\n",
    );
    assert_eq!(
        success(
            &[WAREHOUSE],
            "SELECT * FROM shipped_orders ORDER BY order_id"
        ),
        expected
    );
}

#[test]
fn query_still_answers_on_the_sqlite_fixture() {
    let stdout = success(
        &[SAMPLE],
        "SELECT \"Customer ID\", email FROM Customers ORDER BY \"Customer ID\"",
    );
    let expected = concat!(
        "Customer ID\temail\n",
        "1\t'ada@example.com'\n",
        "2\t'grace@example.com'\n",
        "3\t'alan@example.com'\n",
        "4\t'edsger@example.com'\n",
    );
    assert_eq!(stdout, expected);
}

/// Runs a write on `sources` and checks it is refused as read-only with a
/// one-line error, and that no source or its directory changed.
fn assert_write_refused(sources: &[&str], sql: &str) {
    let before: Vec<(Vec<u8>, Vec<String>)> = sources
        .iter()
        .map(|source| (fs::read(source).unwrap(), siblings(source)))
        .collect();

    let mut args = vec!["query"];
    args.extend_from_slice(sources);
    args.push(sql);
    let output = noetaxis(&args);
    let stderr = text(&output.stderr);

    assert_eq!(output.status.code(), Some(1), "{sql}: stderr: {stderr}");
    assert!(output.stdout.is_empty(), "{sql}: {}", text(&output.stdout));
    assert!(stderr.starts_with("error: "), "{sql}: stderr: {stderr}");
    assert_eq!(stderr.lines().count(), 1, "{sql}: stderr: {stderr}");
    assert!(stderr.contains("read-only"), "{sql}: stderr: {stderr}");

    for (source, (bytes, listing)) in sources.iter().zip(before) {
        assert_eq!(fs::read(source).unwrap(), bytes, "{sql} changed {source}");
        assert_eq!(siblings(source), listing, "{sql} next to {source}");
    }
}

#[test]
fn writes_to_data_files_are_refused() {
    assert_write_refused(&[USERS], "DELETE FROM users");
    assert_write_refused(&[USERS, PAYMENTS], "DELETE FROM users");
    assert_write_refused(&[USERS, PAYMENTS], "CREATE TABLE probe (a INTEGER)");
}

#[test]
fn writes_to_a_duckdb_database_are_refused() {
    for sql in [
        "INSERT INTO orders VALUES (1007, 'Frank', 1.0, DATE '2026-01-08', false)",
        "UPDATE orders SET amount = 0",
        "DELETE FROM orders",
        "CREATE TABLE probe (a INTEGER)",
        "DROP VIEW shipped_orders",
    ] {
        assert_write_refused(&[WAREHOUSE], sql);
    }
}
