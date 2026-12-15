//! How `noetaxis` routes its sources, run as a real process: `query --route`
//! prints the decision without running the query, unsupported mixes are
//! refused before anything is opened, and database files are recognized by
//! their content whatever their name.
//!
//! The fixtures are only ever read; every path these tests create lives under
//! `CARGO_TARGET_TMPDIR`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

const USERS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/data/users.csv");
const PAYMENTS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/data/payments.csv"
);
const SAMPLE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../noetaxis-core/tests/fixtures/sample.db"
);
const WAREHOUSE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../noetaxis-core/tests/fixtures/warehouse.duckdb"
);

const POSTGRES: &str = "postgres://user:s3cret@127.0.0.1:1/db";

/// PostgreSQL URLs that carry the password `s3cret` in their userinfo or in
/// their query string.
const POSTGRES_WITH_PASSWORD: [&str; 4] = [
    POSTGRES,
    "postgres://127.0.0.1:1/db?password=s3cret",
    "postgresql://127.0.0.1:1/db?user=u&password=s3cret",
    "postgres://127.0.0.1:1/db?user=a@b&password=s3cret",
];

/// How long a command that must not run a query may take.
const BOUND: Duration = Duration::from_secs(10);

/// SQL that would fail if it ran, and SQL that would run for hours.
const NEVER_RUN: [&str; 3] = [
    "SELECT * FROM no_such_table",
    "DELETE FROM users",
    "SELECT count(*) FROM range(1000000000000) AS a, range(1000000000000) AS b",
];

fn noetaxis(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .args(args)
        .output()
        .unwrap()
}

/// Runs `noetaxis` and checks it finishes within [`BOUND`].
fn timed(args: &[&str]) -> Output {
    let start = Instant::now();
    let output = noetaxis(args);
    let elapsed = start.elapsed();
    assert!(elapsed < BOUND, "{args:?} took {elapsed:?}");
    output
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// A fresh, empty scratch directory under `CARGO_TARGET_TMPDIR`.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("noetaxis-cli-routing")
        .join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// `fixture` copied into `dir` as `name`, returned as a string path.
fn copy(fixture: &str, dir: &Path, name: &str) -> String {
    let path = dir.join(name);
    fs::copy(fixture, &path).unwrap();
    path.to_str().unwrap().to_string()
}

/// The stdout of `query --route` on `sources`, for every SQL of [`NEVER_RUN`]:
/// it must succeed quickly with an empty stderr, print the same decision each
/// time, and leave every source unchanged.
fn route(sources: &[&str]) -> String {
    let before: Vec<Vec<u8>> = sources.iter().map(|path| fs::read(path).unwrap()).collect();
    let mut decisions = Vec::new();
    for sql in NEVER_RUN {
        let mut args = vec!["query", "--route"];
        args.extend_from_slice(sources);
        args.push(sql);
        let output = timed(&args);
        assert!(output.status.success(), "{sql}: {}", text(&output.stderr));
        assert!(output.stderr.is_empty(), "{sql}: {}", text(&output.stderr));
        decisions.push(text(&output.stdout));
    }
    for (path, bytes) in sources.iter().zip(before) {
        assert_eq!(fs::read(path).unwrap(), bytes, "{path} changed");
    }
    assert!(decisions.iter().all(|decision| *decision == decisions[0]));
    decisions.swap_remove(0)
}

/// Checks that `output` is a clean failure: exit 1, empty stdout and one
/// `error:` line on stderr, which it returns.
fn assert_one_line_error(output: &Output) -> String {
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert!(output.stdout.is_empty(), "stdout: {}", text(&output.stdout));
    assert!(stderr.starts_with("error: "), "stderr: {stderr}");
    assert_eq!(stderr.lines().count(), 1, "stderr: {stderr}");
    assert!(!stderr.contains("panicked at"), "stderr: {stderr}");
    stderr
}

#[test]
fn route_on_the_sqlite_fixture_names_native_sqlite() {
    let decision = route(&[SAMPLE]);
    assert_eq!(
        decision,
        format!(
            "engine: native SQLite\nsource: {SAMPLE}\nreason: `{SAMPLE}` is a SQLite \
             database, which SQLite executes natively\n"
        )
    );
}

#[test]
fn route_on_two_csv_files_names_embedded_duckdb() {
    let decision = route(&[USERS, PAYMENTS]);
    assert!(
        decision.starts_with("engine: embedded DuckDB\n"),
        "{decision}"
    );
    assert!(
        decision.contains(&format!("sources: {USERS}, {PAYMENTS}\n")),
        "{decision}"
    );
    assert!(decision.contains("\nreason: "), "{decision}");
}

#[test]
fn route_on_a_duckdb_database_names_embedded_duckdb() {
    let decision = route(&[WAREHOUSE]);
    assert!(
        decision.starts_with("engine: embedded DuckDB\n"),
        "{decision}"
    );
    assert!(
        decision.contains(&format!("source: {WAREHOUSE}\n")),
        "{decision}"
    );
    assert!(
        decision.contains("reason: ") && decision.contains("DuckDB database file"),
        "{decision}"
    );
}

#[test]
fn query_help_shows_the_route_flag() {
    let output = noetaxis(&["query", "--help"]);
    assert!(output.status.success());
    let stdout = text(&output.stdout);
    assert!(stdout.contains("--route"), "help: {stdout}");
}

#[test]
fn route_on_a_postgres_url_names_native_postgres_without_connecting() {
    // Nothing listens on port 1, so the route is printed without a connection.
    for url in [POSTGRES, "postgresql://user:s3cret@127.0.0.1:1/db"] {
        let output = timed(&["query", "--route", url, "SELECT 1"]);
        let stdout = text(&output.stdout);
        assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
        assert!(output.stderr.is_empty(), "{}", text(&output.stderr));
        let scheme = url.split_once("://").unwrap().0;
        let lines: Vec<&str> = stdout.lines().collect();
        assert_eq!(lines.len(), 3, "{stdout}");
        assert_eq!(lines[0], "engine: native PostgreSQL");
        assert_eq!(lines[1], format!("source: {scheme}://127.0.0.1:1/db"));
        let reason = lines[2].strip_prefix("reason: ").unwrap();
        assert!(!reason.trim().is_empty(), "{stdout}");
        assert!(!stdout.contains("s3cret"), "{stdout}");
    }
}

#[test]
fn a_postgres_url_with_a_local_file_is_refused_without_leaking_the_password() {
    for url in POSTGRES_WITH_PASSWORD {
        for args in [
            vec!["query", url, USERS, "SELECT 1"],
            vec!["query", "--route", url, USERS, "SELECT 1"],
        ] {
            let stderr = assert_one_line_error(&timed(&args));
            assert!(stderr.contains("out of scope"), "stderr: {stderr}");
            assert!(stderr.contains("Phase 8"), "stderr: {stderr}");
            assert!(!stderr.contains("s3cret"), "stderr: {stderr}");
        }
    }
}

#[test]
fn a_lone_postgres_url_never_prints_its_password() {
    for url in POSTGRES_WITH_PASSWORD {
        for args in [
            vec!["query", url, "SELECT 1"],
            vec!["query", "--route", url, "SELECT 1"],
            vec!["schema", url],
        ] {
            let output = timed(&args);
            let stdout = text(&output.stdout);
            let stderr = text(&output.stderr);
            assert!(!stdout.contains("s3cret"), "{args:?} stdout: {stdout}");
            assert!(!stderr.contains("s3cret"), "{args:?} stderr: {stderr}");
        }
    }
}

#[test]
fn the_sqlite_fixture_with_a_csv_file_is_refused() {
    for args in [
        vec!["query", SAMPLE, USERS, "SELECT 1"],
        vec!["query", "--route", SAMPLE, USERS, "SELECT 1"],
    ] {
        let stderr = assert_one_line_error(&timed(&args));
        assert!(
            stderr.contains("SQLite database") && stderr.contains("cannot be queried together"),
            "stderr: {stderr}"
        );
        assert!(!stderr.contains("Phase 8"), "stderr: {stderr}");
    }
}

#[test]
fn a_sqlite_database_with_a_misleading_name_runs_on_sqlite() {
    let dir = scratch("misleading-sqlite");
    for name in ["sample.csv", "sample.duckdb"] {
        let path = copy(SAMPLE, &dir, name);
        let decision = route(&[&path]);
        assert!(
            decision.starts_with("engine: native SQLite\n"),
            "{decision}"
        );

        let output = noetaxis(&[
            "query",
            &path,
            "SELECT \"Customer ID\" FROM Customers ORDER BY 1 LIMIT 2",
        ]);
        assert!(output.status.success(), "{}", text(&output.stderr));
        assert_eq!(text(&output.stdout), "Customer ID\n1\n2\n");

        let output = noetaxis(&["schema", &path]);
        assert!(output.status.success(), "{}", text(&output.stderr));
        assert!(text(&output.stdout).starts_with("table \"main\".\"Customers\"\n"));
    }
}

#[test]
fn a_duckdb_database_with_a_misleading_name_runs_on_duckdb() {
    let dir = scratch("misleading-duckdb");
    for name in ["renamed.db", "renamed.sqlite", "renamed.csv"] {
        let path = copy(WAREHOUSE, &dir, name);
        let decision = route(&[&path]);
        assert!(
            decision.starts_with("engine: embedded DuckDB\n"),
            "{decision}"
        );

        let output = noetaxis(&["query", &path, "SELECT count(*) AS n FROM orders"]);
        assert!(output.status.success(), "{}", text(&output.stderr));
        assert_eq!(text(&output.stdout), "n\n6\n");

        let output = noetaxis(&["schema", &path]);
        assert!(output.status.success(), "{}", text(&output.stderr));
        let stdout = text(&output.stdout);
        assert!(
            stdout.starts_with("table \"main\".\"orders\"\n"),
            "{stdout}"
        );
        assert!(
            stdout.contains("table \"main\".\"shipped_orders\"\n"),
            "{stdout}"
        );
    }
}

#[test]
fn a_file_of_no_known_kind_and_a_missing_csv_fail_naming_the_path() {
    let dir = scratch("unknown");
    let notes = dir.join("notes.txt");
    fs::write(&notes, "id,name\n1,Alice\n").unwrap();
    let notes = notes.to_str().unwrap();
    let missing = dir.join("missing.csv");
    let missing = missing.to_str().unwrap();

    for path in [notes, missing] {
        for args in [
            vec!["schema", path],
            vec!["query", path, "SELECT 1"],
            vec!["query", "--route", path, "SELECT 1"],
        ] {
            let stderr = assert_one_line_error(&noetaxis(&args));
            assert!(stderr.contains(path), "stderr: {stderr}");
        }
    }
    assert!(!Path::new(missing).exists());
}
