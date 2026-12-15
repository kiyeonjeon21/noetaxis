//! The resource limit flags of `noetaxis query`, run as a real process: the row
//! limit and its exit status 3, the statement timeout and its exit status 4, the
//! DuckDB memory and thread limits as the session reports them, the batch bound
//! that leaves the rows printed unchanged, a SQLite column typed by its first
//! batch that fails with a smaller batch, and the invalid values refused before
//! any source is opened.
//!
//! The fixtures are only ever read; every path these tests name that does not
//! exist lives under `CARGO_TARGET_TMPDIR` and is never created.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

const EVENTS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/data/events.csv"
);
const USERS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/data/users.csv");
const SAMPLE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../noetaxis-core/tests/fixtures/sample.db"
);
const WAREHOUSE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../noetaxis-core/tests/fixtures/warehouse.duckdb"
);

/// The ten events of `events.csv`, in order.
const ALL_EVENTS: &str = "SELECT * FROM events ORDER BY id";

/// The four customers of the SQLite fixture, in order, without the `notes`
/// column, whose values mix types.
const CUSTOMERS: &str = "SELECT \"Customer ID\", email FROM Customers ORDER BY \"Customer ID\"";

/// The six orders of the DuckDB fixture, in order.
const ORDERS: &str = "SELECT * FROM orders ORDER BY order_id";

/// A DuckDB query over the events that runs far longer than any timeout here.
const DUCKDB_NEVER_ENDS: &str =
    "SELECT count(*) AS n FROM events, range(100000000000) t(i) WHERE i % 7 = 3";

/// A DuckDB query over the database file that runs far longer than any timeout
/// here.
const DUCKDB_DATABASE_NEVER_ENDS: &str =
    "SELECT count(*) AS n FROM orders, range(100000000000) t(i) WHERE i % 7 = 3";

/// A SQLite query that never ends.
const SQLITE_NEVER_ENDS: &str =
    "WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM r) SELECT count(*) FROM r";

/// How long a query stopped by a 200 ms timeout may take, process start
/// included.
const PROMPT: Duration = Duration::from_secs(10);

fn noetaxis(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .args(args)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// The stdout of a command that must succeed without writing to stderr.
fn success(args: &[&str]) -> String {
    let output = noetaxis(args);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{args:?}: {stderr}");
    assert!(stderr.is_empty(), "{args:?}: {stderr}");
    text(&output.stdout)
}

/// The first `lines` lines of `output`, each with its newline.
fn first_lines(output: &str, lines: usize) -> String {
    output
        .split_inclusive('\n')
        .take(lines)
        .collect::<Vec<_>>()
        .concat()
}

/// Runs `sql` on `source` with `--max-rows max_rows` and the `extra` flags and
/// checks that it is cut off: stdout is the header and the first `max_rows` rows
/// of the unlimited output, stderr names the row limit, its value and
/// `--max-rows`, and the exit status is 3.
fn assert_cut_off(source: &str, sql: &str, max_rows: usize, extra: &[&str]) {
    let unlimited = success(&["query", source, sql]);
    assert!(
        unlimited.lines().count() > max_rows + 1,
        "{sql} has too few rows:\n{unlimited}"
    );

    let limit = max_rows.to_string();
    let mut args = vec!["query", "--max-rows", limit.as_str()];
    args.extend_from_slice(extra);
    args.extend([source, sql]);
    let output = noetaxis(&args);
    let stdout = text(&output.stdout);
    let stderr = text(&output.stderr);

    assert_eq!(output.status.code(), Some(3), "{args:?}: {stderr}");
    assert_eq!(stdout, first_lines(&unlimited, max_rows + 1), "{args:?}");
    assert_eq!(stdout.lines().count(), max_rows + 1, "{args:?}");
    let mut lines = stderr.lines();
    assert_eq!(
        lines.next(),
        Some(format!("error: row limit of {max_rows} reached: the result was cut off").as_str()),
        "{args:?}: {stderr}"
    );
    let hint = lines.next().unwrap_or_default();
    assert!(hint.contains("--max-rows"), "{args:?}: {stderr}");
    assert_eq!(lines.next(), None, "{args:?}: {stderr}");
    assert!(!stderr.contains("panicked at"), "{args:?}: {stderr}");
}

/// Runs `sql` on `source` with a 200 ms statement timeout and checks that it
/// stops promptly with the timeout notice, exit status 4, and no row on stdout.
fn assert_timed_out(source: &str, sql: &str, header: &str) {
    let args = ["query", "--statement-timeout-ms", "200", source, sql];
    let started = Instant::now();
    let output = noetaxis(&args);
    let elapsed = started.elapsed();
    let stdout = text(&output.stdout);
    let stderr = text(&output.stderr);

    assert_eq!(output.status.code(), Some(4), "{args:?}: {stderr}");
    assert_eq!(
        stderr, "error: statement timeout of 200 ms exceeded\n",
        "{args:?}"
    );
    // The header is written once the query has started, so it may stand alone;
    // no row ever does.
    assert!(
        stdout.is_empty() || stdout == header,
        "{args:?}: stdout holds rows:\n{stdout}"
    );
    assert!(
        elapsed >= Duration::from_millis(200),
        "{args:?} stopped after {elapsed:?}"
    );
    assert!(elapsed < PROMPT, "{args:?} stopped only after {elapsed:?}");
}

/// A path under `CARGO_TARGET_TMPDIR` that does not exist.
fn missing(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("limits-missing")
        .join(name);
    assert!(!path.exists(), "{} exists", path.display());
    path
}

#[test]
fn max_rows_cuts_a_csv_file_off_with_a_notice_and_status_3() {
    assert_cut_off(EVENTS, ALL_EVENTS, 3, &[]);
    assert_cut_off(EVENTS, ALL_EVENTS, 1, &[]);
    // The limit falls inside the second of several small batches.
    assert_cut_off(EVENTS, ALL_EVENTS, 3, &["--max-batch-rows", "2"]);
    assert_cut_off(EVENTS, ALL_EVENTS, 9, &["--max-batch-rows", "4"]);
}

#[test]
fn max_rows_cuts_the_sqlite_fixture_off_with_a_notice_and_status_3() {
    assert_cut_off(SAMPLE, CUSTOMERS, 2, &[]);
    assert_cut_off(SAMPLE, CUSTOMERS, 3, &["--max-batch-rows", "2"]);
}

#[test]
fn max_rows_never_converts_a_sqlite_row_past_the_limit() {
    // Row 3 of `notes` is an INTEGER after a TEXT, which fails the whole query.
    let all = "SELECT * FROM Customers";
    let output = noetaxis(&["query", SAMPLE, all]);
    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stdout).is_empty());
    assert!(
        text(&output.stderr).contains("found INTEGER at result row 3"),
        "{}",
        text(&output.stderr)
    );

    // Rows 1 and 2 convert, and row 3 lies past the limit.
    let expected = "Customer ID\temail\tDisplay Name\tis_active\tcreated_at\tnotes\n\
         1\t'ada@example.com'\t'Ada Lovelace'\t1\t'2024-01-05 09:00:00'\tNULL\n\
         2\t'grace@example.com'\tNULL\t1\t'2024-02-11 14:30:00'\t'prefers email'\n";
    for extra in [
        &[][..],
        &["--max-batch-rows", "2"],
        &["--max-batch-rows", "3"],
    ] {
        let mut args = vec!["query", "--max-rows", "2"];
        args.extend_from_slice(extra);
        args.extend([SAMPLE, all]);
        let output = noetaxis(&args);
        let stderr = text(&output.stderr);
        assert_eq!(output.status.code(), Some(3), "{args:?}: {stderr}");
        assert_eq!(text(&output.stdout), expected, "{args:?}");
        let mut lines = stderr.lines();
        assert_eq!(
            lines.next(),
            Some("error: row limit of 2 reached: the result was cut off"),
            "{args:?}: {stderr}"
        );
        assert!(
            lines.next().unwrap_or_default().contains("--max-rows"),
            "{args:?}: {stderr}"
        );
        assert_eq!(lines.next(), None, "{args:?}: {stderr}");
    }
}

#[test]
fn max_rows_cuts_a_duckdb_database_off_with_a_notice_and_status_3() {
    assert_cut_off(WAREHOUSE, ORDERS, 4, &[]);
    assert_cut_off(WAREHOUSE, ORDERS, 2, &["--max-batch-rows", "1"]);
}

#[test]
fn a_result_within_the_row_limit_prints_every_row_and_exits_0() {
    for (source, sql, rows) in [
        (EVENTS, ALL_EVENTS, 10),
        (SAMPLE, CUSTOMERS, 4),
        (WAREHOUSE, ORDERS, 6),
    ] {
        let unlimited = success(&["query", source, sql]);
        assert_eq!(unlimited.lines().count(), rows + 1, "{sql}");
        for max_rows in [rows, rows + 1, 1000] {
            let limit = max_rows.to_string();
            assert_eq!(
                success(&["query", "--max-rows", &limit, source, sql]),
                unlimited,
                "{sql} with --max-rows {max_rows}"
            );
            assert_eq!(
                success(&[
                    "query",
                    "--max-rows",
                    &limit,
                    "--max-batch-rows",
                    "2",
                    source,
                    sql
                ]),
                unlimited,
                "{sql} with --max-rows {max_rows} --max-batch-rows 2"
            );
        }
    }

    // No rows at all.
    assert_eq!(
        success(&[
            "query",
            "--max-rows",
            "1",
            EVENTS,
            "SELECT id FROM events WHERE id > 100"
        ]),
        "id\n"
    );
}

#[test]
fn statement_timeout_stops_a_long_duckdb_query_over_a_csv_file_with_status_4() {
    assert_timed_out(EVENTS, DUCKDB_NEVER_ENDS, "n\n");
}

#[test]
fn statement_timeout_stops_a_long_query_on_a_duckdb_database_with_status_4() {
    assert_timed_out(WAREHOUSE, DUCKDB_DATABASE_NEVER_ENDS, "n\n");
}

#[test]
fn statement_timeout_stops_the_recursive_cte_on_the_sqlite_fixture_with_status_4() {
    assert_timed_out(SAMPLE, SQLITE_NEVER_ENDS, "count(*)\n");
}

#[test]
fn a_query_within_its_statement_timeout_prints_every_row() {
    for (source, sql) in [
        (EVENTS, ALL_EVENTS),
        (SAMPLE, CUSTOMERS),
        (WAREHOUSE, ORDERS),
    ] {
        assert_eq!(
            success(&["query", "--statement-timeout-ms", "60000", source, sql]),
            success(&["query", source, sql]),
            "{sql}"
        );
    }
}

#[test]
fn duckdb_limit_flags_are_the_settings_the_session_reports() {
    const SETTINGS: &str =
        "SELECT current_setting('threads') AS t, current_setting('memory_limit') AS m";
    for source in [USERS, WAREHOUSE] {
        assert_eq!(
            success(&[
                "query",
                "--duckdb-threads",
                "2",
                "--duckdb-memory-limit",
                "512MiB",
                source,
                SETTINGS
            ]),
            "t\tm\n2\t'512.0 MiB'\n",
            "{source}"
        );
        // Without the flags the documented defaults apply: 4 threads and 4 GiB.
        assert_eq!(
            success(&["query", source, SETTINGS]),
            "t\tm\n4\t'4.0 GiB'\n",
            "{source}"
        );
        // One flag alone keeps the other default; units are read in any case.
        assert_eq!(
            success(&["query", "--duckdb-threads", "1", source, SETTINGS]),
            "t\tm\n1\t'4.0 GiB'\n",
            "{source}"
        );
        assert_eq!(
            success(&["query", "--duckdb-memory-limit", "2gib", source, SETTINGS]),
            "t\tm\n4\t'2.0 GiB'\n",
            "{source}"
        );
    }
    // A decimal unit counts by 1000: 512 MB is 488.28 MiB.
    assert_eq!(
        success(&["query", "--duckdb-memory-limit", "512MB", USERS, SETTINGS]),
        "t\tm\n4\t'488.2 MiB'\n"
    );
}

#[test]
fn max_batch_rows_leaves_the_rows_printed_unchanged() {
    for (source, sql) in [
        (EVENTS, ALL_EVENTS),
        (SAMPLE, CUSTOMERS),
        (WAREHOUSE, ORDERS),
    ] {
        let expected = success(&["query", source, sql]);
        for batch in ["1", "2", "3"] {
            assert_eq!(
                success(&["query", "--max-batch-rows", batch, source, sql]),
                expected,
                "{sql} with --max-batch-rows {batch}"
            );
        }
    }
}

#[test]
fn a_smaller_batch_can_fail_a_sqlite_column_typed_by_its_first_batch() {
    // The first customer's notes are NULL and the second's are TEXT: a batch of
    // two rows types the column TEXT, a batch of one row types it Null.
    let sql = "SELECT \"Customer ID\", notes FROM Customers \
               WHERE \"Customer ID\" <= 2 ORDER BY \"Customer ID\"";
    let expected = "Customer ID\tnotes\n1\tNULL\n2\t'prefers email'\n";
    assert_eq!(success(&["query", SAMPLE, sql]), expected);
    assert_eq!(
        success(&["query", "--max-batch-rows", "2", SAMPLE, sql]),
        expected
    );

    let output = noetaxis(&["query", "--max-batch-rows", "1", SAMPLE, sql]);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert_eq!(text(&output.stdout), "Customer ID\tnotes\n1\tNULL\n");
    assert!(
        stderr.starts_with("error: cannot convert column `notes`: expected only NULL values"),
        "{stderr}"
    );
    assert!(stderr.contains("first batch"), "{stderr}");
}

#[test]
fn invalid_limit_values_are_usage_errors_before_any_source_is_opened() {
    let source = missing("events.csv");
    let source = source.to_str().unwrap();
    for (flag, value) in [
        ("--max-rows", "0"),
        ("--max-batch-rows", "0"),
        ("--duckdb-threads", "0"),
        ("--statement-timeout-ms", "abc"),
        ("--statement-timeout-ms", "0"),
        ("--duckdb-memory-limit", "lots"),
        ("--duckdb-memory-limit", "512"),
        ("--duckdb-memory-limit", "0MiB"),
        ("--max-rows", "-1"),
    ] {
        let flag_value = format!("{flag}={value}");
        let args = ["query", flag_value.as_str(), source, "SELECT 1"];
        let output = noetaxis(&args);
        let stderr = text(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert!(
            stderr.starts_with(&format!("error: invalid value '{value}' for '{flag} ")),
            "{args:?}: {stderr}"
        );
        // The missing source was never looked at, so it is not the error.
        assert!(!stderr.contains("limits-missing"), "{args:?}: {stderr}");
        assert!(!Path::new(source).exists());
    }
}

#[test]
fn duckdb_limit_flags_are_refused_for_a_query_that_runs_on_sqlite() {
    for args in [
        vec!["query", "--duckdb-threads", "2", SAMPLE, CUSTOMERS],
        vec![
            "query",
            "--duckdb-memory-limit",
            "512MiB",
            SAMPLE,
            CUSTOMERS,
        ],
    ] {
        let output = noetaxis(&args);
        let stderr = text(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert_eq!(stderr.lines().count(), 1, "{args:?}: {stderr}");
        assert!(stderr.starts_with("error: "), "{args:?}: {stderr}");
        assert!(stderr.contains(args[1]), "{args:?}: {stderr}");
        assert!(stderr.contains("embedded DuckDB"), "{args:?}: {stderr}");
        assert!(stderr.contains("SQLite"), "{args:?}: {stderr}");
    }
}

#[test]
fn route_accepts_and_ignores_every_limit_flag() {
    const FLAGS: [&str; 10] = [
        "--max-batch-rows",
        "2",
        "--max-rows",
        "1",
        "--statement-timeout-ms",
        "1",
        "--duckdb-memory-limit",
        "512MiB",
        "--duckdb-threads",
        "2",
    ];
    for sources in [vec![SAMPLE], vec![WAREHOUSE], vec![EVENTS, USERS]] {
        let mut plain = vec!["query", "--route"];
        plain.extend(&sources);
        plain.push("SELECT 1");
        let mut limited = vec!["query", "--route"];
        limited.extend(FLAGS);
        limited.extend(&sources);
        limited.push("SELECT 1");
        let expected = success(&plain);
        assert!(expected.starts_with("engine: "), "{expected}");
        assert_eq!(success(&limited), expected, "{sources:?}");
    }
}
