//! `noetaxis profile <PATH>...` run as a real process from the repository root,
//! with relative paths, against the committed CSV fixtures and the hard
//! evaluation dataset.
//!
//! The datasets are only ever read; the large CSV file of the timeout test and
//! every path that does not exist live under `CARGO_TARGET_TMPDIR`.

use std::fs;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

/// The repository root, the working directory of every run.
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// The three fixture files, in the order the tests pass them.
const FIXTURES: [&str; 3] = [
    "fixtures/data/users.csv",
    "fixtures/data/payments.csv",
    "fixtures/data/events.csv",
];

/// Every field of a column profile, in the documented order.
const COLUMN_FIELDS: [&str; 10] = [
    "name",
    "type",
    "kind",
    "nullCount",
    "nullPercent",
    "distinctCount",
    "min",
    "max",
    "avg",
    "topValues",
];

fn noetaxis(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .current_dir(ROOT)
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

/// The document of `output`, which must be one JSON document and one newline,
/// with no absolute path in it.
fn document(output: &str) -> Value {
    assert!(output.ends_with("}\n"), "{output}");
    assert_eq!(output.matches('\n').count(), 1, "{output}");
    let root = fs::canonicalize(ROOT).unwrap();
    assert!(
        !output.contains(root.to_str().unwrap()),
        "output holds an absolute path:\n{output}"
    );
    assert!(
        !output.contains("\"/"),
        "output holds an absolute path:\n{output}"
    );
    serde_json::from_str(output).unwrap()
}

/// The CSV files of the hard evaluation dataset, relative to the root, sorted.
fn hard_dataset() -> Vec<String> {
    let mut files: Vec<String> = fs::read_dir(Path::new(ROOT).join("evals/dataset-hard"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".csv"))
        .map(|name| format!("evals/dataset-hard/{name}"))
        .collect();
    files.sort();
    files
}

/// Asserts that `command` failed cleanly with status `status`: nothing on
/// stdout, exactly one `error:` line on stderr and no panic.
fn assert_clean_failure(output: &Output, status: i32) -> String {
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(status), "{stderr}");
    assert!(output.stdout.is_empty(), "{}", text(&output.stdout));
    assert!(stderr.starts_with("error: "), "{stderr}");
    assert!(!stderr.contains("panicked at"), "{stderr}");
    stderr
}

#[test]
fn profile_prints_every_field_of_every_column_of_the_fixtures() {
    let mut args = vec!["profile"];
    args.extend(FIXTURES);
    let output = success(&args);
    let document = document(&output);

    let tables = document["tables"].as_array().unwrap();
    let names: Vec<&str> = tables
        .iter()
        .map(|table| table["tableName"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["users", "payments", "events"]);
    let rows: Vec<u64> = tables
        .iter()
        .map(|table| table["rowCount"].as_u64().unwrap())
        .collect();
    assert_eq!(rows, [5, 8, 10]);

    for table in tables {
        let columns = table["columns"].as_array().unwrap();
        assert_eq!(table["columnCount"].as_u64(), Some(3), "{table}");
        assert_eq!(columns.len(), 3, "{table}");
        for column in columns {
            let fields = column.as_object().unwrap();
            for field in COLUMN_FIELDS {
                assert!(fields.contains_key(field), "{field} missing: {column}");
            }
            assert_eq!(fields.len(), COLUMN_FIELDS.len(), "{column}");
            assert!(column["nullCount"].is_u64(), "{column}");
            assert!(column["distinctCount"].is_u64(), "{column}");
            assert!(column["nullPercent"].is_f64(), "{column}");
            assert!(column["topValues"].is_array(), "{column}");
        }
    }

    // Exact columns, with their fields in the documented order.
    for column in [
        r#"{"name":"id","type":"BIGINT","kind":"numeric","nullCount":0,"nullPercent":0.0,"distinctCount":5,"min":1,"max":5,"avg":3.0,"topValues":[]}"#,
        r#"{"name":"plan","type":"VARCHAR","kind":"text","nullCount":0,"nullPercent":0.0,"distinctCount":2,"min":null,"max":null,"avg":null,"topValues":[{"value":"paid","count":3},{"value":"free","count":2}]}"#,
        r#"{"name":"amount","type":"DOUBLE","kind":"numeric","nullCount":0,"nullPercent":0.0,"distinctCount":8,"min":7.25,"max":99.99,"avg":35.7175,"topValues":[]}"#,
        r#"{"name":"event_type","type":"VARCHAR","kind":"text","nullCount":0,"nullPercent":0.0,"distinctCount":4,"min":null,"max":null,"avg":null,"topValues":[{"value":"login","count":4},{"value":"view","count":3},{"value":"purchase","count":2},{"value":"logout","count":1}]}"#,
    ] {
        assert!(output.contains(column), "{column} missing:\n{output}");
    }
    assert!(
        output.starts_with(
            r#"{"tables":[{"tableName":"users","rowCount":5,"columnCount":3,"columns":[{"#
        ),
        "{output}"
    );

    assert_eq!(success(&args), output, "a second run printed other bytes");
}

#[test]
fn profile_keeps_the_argument_order_of_the_files() {
    let output = success(&["profile", FIXTURES[2], FIXTURES[0]]);
    let document = document(&output);
    let names: Vec<&str> = document["tables"]
        .as_array()
        .unwrap()
        .iter()
        .map(|table| table["tableName"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["events", "users"]);
}

#[test]
fn profile_reads_every_file_of_the_hard_dataset() {
    let files = hard_dataset();
    assert_eq!(files.len(), 11, "{files:?}");
    let mut args = vec!["profile"];
    args.extend(files.iter().map(String::as_str));
    let output = success(&args);
    let document = document(&output);

    let tables = document["tables"].as_array().unwrap();
    assert_eq!(tables.len(), 11);
    for (table, file) in tables.iter().zip(&files) {
        let stem = Path::new(file).file_stem().unwrap().to_str().unwrap();
        assert_eq!(table["tableName"].as_str(), Some(stem));
        let columns = table["columns"].as_array().unwrap();
        assert_eq!(table["columnCount"].as_u64(), Some(columns.len() as u64));
        assert!(!columns.is_empty(), "{table}");
        for column in columns {
            for field in COLUMN_FIELDS {
                assert!(column.get(field).is_some(), "{field} missing: {column}");
            }
        }
    }
    let inv = tables
        .iter()
        .find(|table| table["tableName"] == "inv")
        .unwrap();
    assert_eq!(inv["rowCount"].as_u64(), Some(20));
}

#[test]
fn profile_of_a_missing_file_fails_with_one_error_line_and_status_1() {
    let missing = Path::new(env!("CARGO_TARGET_TMPDIR")).join("noetaxis-cli-profile/missing.csv");
    let output = noetaxis(&["profile", FIXTURES[0], missing.to_str().unwrap()]);
    let stderr = assert_clean_failure(&output, 1);
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(stderr.contains("missing.csv"), "{stderr}");
    assert!(!missing.exists());
}

#[test]
fn profile_without_a_path_is_a_usage_error() {
    let output = noetaxis(&["profile"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(text(&output.stderr).contains("<PATH>"));
}

#[test]
fn duckdb_limit_flags_are_refused_for_a_sqlite_source() {
    let sample = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../noetaxis-core/tests/fixtures/sample.db"
    );
    for command in ["profile", "discover"] {
        let output = noetaxis(&[command, "--duckdb-threads", "2", sample]);
        let stderr = assert_clean_failure(&output, 1);
        assert!(stderr.contains("--duckdb-threads"), "{stderr}");
        assert!(stderr.contains("SQLite"), "{stderr}");
    }
}

/// A CSV file of several million rows under `CARGO_TARGET_TMPDIR`, written once
/// and kept, so that no statement over it can finish within 1 ms.
fn large_csv() -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("noetaxis-cli-profile");
    let path = dir.join("big.csv");
    if path.exists() {
        return path;
    }
    fs::create_dir_all(&dir).unwrap();
    let partial = dir.join(format!("big.{}.partial", std::process::id()));
    let mut out = BufWriter::new(fs::File::create(&partial).unwrap());
    writeln!(out, "id,user_id,label").unwrap();
    for id in 0..3_000_000u32 {
        writeln!(out, "{id},{},l{}", id % 997, id % 13).unwrap();
    }
    out.into_inner().unwrap().sync_all().unwrap();
    fs::rename(&partial, &path).unwrap();
    path
}

#[test]
fn statement_timeout_stops_profile_and_discover_with_status_4() {
    let big = large_csv();
    for command in ["profile", "discover"] {
        let output = noetaxis(&[
            command,
            "--statement-timeout-ms",
            "1",
            big.to_str().unwrap(),
        ]);
        let stderr = assert_clean_failure(&output, 4);
        assert_eq!(
            stderr, "error: statement timeout of 1 ms exceeded\n",
            "{command}"
        );
    }
}
