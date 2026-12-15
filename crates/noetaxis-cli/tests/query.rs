//! `noetaxis query <PATH> <SQL>` run as a real process against the committed fixture.
//!
//! The fixture is only ever read; every path these tests create lives under
//! `CARGO_TARGET_TMPDIR`.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../noetaxis-core/tests/fixtures/sample.db"
);

/// The workspace manifest: an existing, non-empty file that is not a SQLite database.
const NOT_SQLITE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.toml");

/// One statement of each write kind, against real fixture tables.
const WRITES: [&str; 4] = [
    "INSERT INTO Customers (email) VALUES ('probe@example.com')",
    "UPDATE Customers SET email = 'probe@example.com' WHERE \"Customer ID\" = 1",
    "DELETE FROM Customers",
    "CREATE TABLE probe (a INTEGER)",
];

fn noetaxis(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .args(args)
        .output()
        .unwrap()
}

fn query(sql: &str) -> Output {
    noetaxis(&["query", FIXTURE, sql])
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn sidecars(path: &str) -> Vec<PathBuf> {
    ["-journal", "-wal", "-shm"]
        .iter()
        .map(|suffix| PathBuf::from(format!("{path}{suffix}")))
        .filter(|sidecar| sidecar.exists())
        .collect()
}

/// The stdout of a query that must succeed without writing to stderr.
fn success(sql: &str) -> String {
    let output = query(sql);
    assert!(output.status.success(), "stderr: {}", text(&output.stderr));
    assert!(output.stderr.is_empty(), "stderr: {}", text(&output.stderr));
    text(&output.stdout)
}

/// Checks that `output` is a clean, structured failure rather than a panic, and
/// returns its single stderr line.
fn assert_clean_failure(output: &Output) -> String {
    let stderr = text(&output.stderr);

    assert!(!output.status.success(), "exit status: {}", output.status);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty(), "stdout: {}", text(&output.stdout));
    assert!(stderr.starts_with("error: "), "stderr: {stderr}");
    assert_eq!(stderr.lines().count(), 1, "stderr: {stderr}");
    assert!(!stderr.contains("panicked at"), "stderr: {stderr}");
    assert!(!stderr.contains("RUST_BACKTRACE"), "stderr: {stderr}");
    stderr
}

#[test]
fn query_prints_the_fixture_rows_with_original_column_names() {
    let stdout = success(
        "SELECT \"Customer ID\", email, \"Display Name\" FROM Customers ORDER BY \"Customer ID\"",
    );

    let expected = concat!(
        "Customer ID\temail\tDisplay Name\n",
        "1\t'ada@example.com'\t'Ada Lovelace'\n",
        "2\t'grace@example.com'\tNULL\n",
        "3\t'alan@example.com'\t''\n",
        "4\t'edsger@example.com'\t'Edsger Dijkstra'\n",
    );
    assert_eq!(stdout, expected);
}

#[test]
fn query_prints_null_empty_text_and_zero_differently() {
    // Customer 2 has a NULL display name, customer 3 an empty one and is_active 0.
    let stdout = success(
        "SELECT \"Display Name\", is_active FROM Customers \
         WHERE \"Customer ID\" IN (2, 3) ORDER BY \"Customer ID\"",
    );
    assert_eq!(stdout, "Display Name\tis_active\nNULL\t1\n''\t0\n");
    let cells: Vec<&str> = stdout
        .lines()
        .skip(1)
        .flat_map(|line| line.split('\t'))
        .collect();
    let (null, empty, zero) = (cells[0], cells[2], cells[3]);
    assert!(null != empty && empty != zero && null != zero, "{cells:?}");

    let stdout = success("SELECT NULL AS \"N\", '' AS \"E\", 0 AS \"Z\"");
    assert_eq!(stdout, "N\tE\tZ\nNULL\t''\t0\n");
}

#[test]
fn query_prints_reals_and_blobs() {
    let stdout = success("SELECT sku, price, thumbnail FROM Products ORDER BY sku");

    let expected = concat!(
        "sku\tprice\tthumbnail\n",
        "'SKU-1'\t4.5\tx'89504e470d0a1a0a'\n",
        "'SKU-2'\t1.25\tNULL\n",
        "'SKU-3'\t39.95\tx'00ff10'\n",
    );
    assert_eq!(stdout, expected);
    assert_eq!(success("SELECT 1.0 AS r"), "r\n1.0\n");
    assert_eq!(
        success("SELECT 1e300 AS big, 1e-7 AS small, 9e999 AS inf, -9e999 AS ninf"),
        "big\tsmall\tinf\tninf\n1e300\t1e-7\t9.0e+999\t-9.0e+999\n"
    );
}

#[test]
fn query_prints_a_decimal_column_as_reals_even_where_sqlite_stored_an_integer() {
    // Order 2's total is 12.0, which the DECIMAL column stores as INTEGER 12.
    assert_eq!(
        success("SELECT id, total FROM Orders ORDER BY id"),
        "id\ttotal\n1\t48.95\n2\t12.0\n3\tNULL\n4\t43.7\n"
    );
}

#[test]
fn query_stops_quietly_when_the_reader_closes_stdout() {
    // Far more output than a pipe buffers, and finite, so the test cannot hang.
    let sql = "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n \
               WHERE x < 1000000) SELECT x FROM n";
    let mut child = Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .args(["query", FIXTURE, sql])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut header = String::new();
    stdout.read_line(&mut header).unwrap();
    assert_eq!(header, "x\n");
    // Closing the read end, as `| head -1` does, makes the next write fail.
    drop(stdout);

    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "exit status: {}", output.status);
    assert!(output.stderr.is_empty(), "stderr: {}", text(&output.stderr));
}

#[test]
fn query_header_keeps_a_mixed_case_alias() {
    let stdout = success(
        "SELECT \"Customer ID\" AS \"Buyer Key\", count(*) AS \"Order Count\" \
         FROM Orders GROUP BY \"Customer ID\" ORDER BY \"Customer ID\"",
    );

    assert_eq!(
        stdout, "Buyer Key\tOrder Count\n1\t2\n2\t1\n4\t1\n",
        "aliases must keep their case and spaces"
    );
    assert!(!stdout.contains("buyer key"));
    assert!(!stdout.contains("BUYER KEY"));
}

#[test]
fn query_refuses_every_write_and_leaves_the_fixture_untouched() {
    let before = fs::read(FIXTURE).unwrap();

    for sql in WRITES {
        let output = query(sql);
        let stderr = assert_clean_failure(&output);
        assert!(
            stderr.to_lowercase().contains("read-only"),
            "{sql}: stderr does not say read-only: {stderr}"
        );
        assert_eq!(
            fs::read(FIXTURE).unwrap(),
            before,
            "{sql} changed the fixture"
        );
        assert_eq!(sidecars(FIXTURE), Vec::<PathBuf>::new(), "{sql}");
    }
}

#[test]
fn query_with_invalid_sql_fails_cleanly() {
    let stderr = assert_clean_failure(&query("SELEC 1"));
    assert!(stderr.contains("syntax error"), "stderr: {stderr}");
}

#[test]
fn query_of_a_missing_file_fails_cleanly_without_creating_it() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("noetaxis-cli-query/no-such-dir");
    assert!(!dir.exists(), "{} must not exist", dir.display());
    let missing = dir.join("missing.db");
    let missing = missing.to_str().unwrap();

    let stderr = assert_clean_failure(&noetaxis(&["query", missing, "SELECT 1"]));

    assert!(stderr.contains(missing), "stderr: {stderr}");
    assert!(!Path::new(missing).exists());
    assert!(!dir.exists());
}

#[test]
fn query_of_a_file_that_is_not_sqlite_fails_cleanly() {
    let before = fs::read(NOT_SQLITE).unwrap();
    assert!(!before.is_empty());

    let stderr = assert_clean_failure(&noetaxis(&["query", NOT_SQLITE, "SELECT 1"]));

    assert!(stderr.contains(NOT_SQLITE), "stderr: {stderr}");
    assert_eq!(fs::read(NOT_SQLITE).unwrap(), before);
    assert_eq!(sidecars(NOT_SQLITE), Vec::<PathBuf>::new());
}

#[test]
fn query_of_a_mixed_class_column_fails_cleanly() {
    // In "Customer ID" order, notes holds NULL, TEXT, INTEGER and REAL.
    let stderr = assert_clean_failure(&query(
        "SELECT notes FROM Customers ORDER BY \"Customer ID\"",
    ));

    assert!(stderr.contains("`notes`"), "stderr: {stderr}");
    assert!(stderr.contains("CAST(... AS TEXT)"), "stderr: {stderr}");
}

#[test]
fn query_keeps_one_line_per_row_and_one_field_per_column_for_control_characters() {
    let stdout = success(
        "SELECT 'a' || char(10) || 'b' AS t, 'x' || char(9) || 'y' AS \"tab\tname\" \
         UNION ALL SELECT 'c' || char(13, 10), 'plain'",
    );

    assert_eq!(
        stdout,
        concat!(
            "t\ttab\\tname\n",
            "'a'||char(10)||'b'\t'x'||char(9)||'y'\n",
            "'c'||char(13,10)\t'plain'\n",
        )
    );
    assert!(stdout.lines().all(|line| line.split('\t').count() == 2));

    // A printed cell is a SQL expression that evaluates to the original text.
    for (line, column, original) in [
        (1, 0, "'a' || char(10) || 'b'"),
        (1, 1, "'x' || char(9) || 'y'"),
        (2, 0, "'c' || char(13, 10)"),
    ] {
        let cell = stdout
            .lines()
            .nth(line)
            .unwrap()
            .split('\t')
            .nth(column)
            .unwrap();
        let round_trip = success(&format!("SELECT ({cell}) = ({original}) AS same"));
        assert_eq!(round_trip, "same\n1\n", "{cell}");
    }
}

#[test]
fn query_prints_every_row_of_a_result_larger_than_one_batch() {
    // More rows than the default bound of 8192, so the result spans several batches.
    let rows = 20_000;
    let stdout = success(&format!(
        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < {rows}) \
         SELECT x FROM n"
    ));

    let mut lines = stdout.lines();
    assert_eq!(lines.next(), Some("x"));
    let values: Vec<i64> = lines.map(|line| line.parse().unwrap()).collect();
    assert_eq!(values, (1..=rows).collect::<Vec<i64>>());
}

#[test]
fn help_lists_both_commands() {
    let output = noetaxis(&["--help"]);

    assert!(output.status.success());
    let stdout = text(&output.stdout);
    assert!(stdout.contains("schema"), "help: {stdout}");
    assert!(stdout.contains("query"), "help: {stdout}");

    let output = noetaxis(&["query", "--help"]);
    assert!(output.status.success());
    let stdout = text(&output.stdout);
    assert!(stdout.contains("<PATH>"), "help: {stdout}");
    assert!(stdout.contains("<SQL>"), "help: {stdout}");
    assert!(stdout.contains("read-only"), "help: {stdout}");
}
