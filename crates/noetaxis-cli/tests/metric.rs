//! `noetaxis metric <PATH>... --metric <NAME> [--dimension <NAME>]...` run as a
//! real process from the repository root, with relative paths, against the
//! committed evaluation datasets: every metric case of
//! `evals/cases/engine.json` on `evals/dataset`, and of
//! `evals/cases/engine-hard.json` on `evals/dataset-hard` with
//! `evals/glossary-hard.json`, read at test time.
//! A compiling case prints one SELECT that `noetaxis query` runs on the same
//! files; a case that expects a refusal prints nothing on stdout, one error line
//! on stderr and exits with status 1.
//!
//! The datasets and cases are only ever read; every file these tests write lives
//! under `CARGO_TARGET_TMPDIR`.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

/// The repository root, the working directory of every run.
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// The committed glossary of the hard evaluation dataset.
const HARD_GLOSSARY: &str = "evals/glossary-hard.json";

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

/// The data files of `dir`, relative to the root, sorted by file name.
fn dataset(dir: &str) -> Vec<String> {
    let mut files: Vec<String> = fs::read_dir(Path::new(ROOT).join(dir))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".csv"))
        .map(|name| format!("{dir}/{name}"))
        .collect();
    files.sort();
    files
}

/// The metric cases of `file`.
fn metric_cases(file: &str) -> Vec<Value> {
    let text = fs::read_to_string(Path::new(ROOT).join(file)).unwrap();
    let cases: Vec<Value> = serde_json::from_str(&text).unwrap();
    let cases: Vec<Value> = cases
        .into_iter()
        .filter(|case| case["kind"] == "metric")
        .collect();
    assert!(!cases.is_empty(), "{file} has no metric case");
    cases
}

/// The arguments of `metric` on `files` for the request of `case`, with `extra`
/// flags.
fn metric_args<'a>(files: &'a [String], case: &'a Value, extra: &[&'a str]) -> Vec<&'a str> {
    let request = &case["metric"];
    // The command takes a metric and dimensions; a case with filters could not
    // be expressed.
    assert!(request.get("filters").is_none(), "{case}");
    let mut args = vec!["metric"];
    args.extend(files.iter().map(String::as_str));
    args.extend(["--metric", request["metric"].as_str().unwrap()]);
    for dimension in request["dimensions"].as_array().into_iter().flatten() {
        args.extend(["--dimension", dimension.as_str().unwrap()]);
    }
    args.extend_from_slice(extra);
    args
}

/// Asserts every metric case of `cases_file` on `dataset_dir` with `extra`
/// flags: a compiling case prints one SELECT that `noetaxis query` runs, and a
/// case that expects a refusal is refused.
fn assert_metric_cases(cases_file: &str, dataset_dir: &str, extra: &[&str]) {
    let files = dataset(dataset_dir);
    let mut compiled = 0;
    let mut refused = 0;
    for case in metric_cases(cases_file) {
        let id = &case["id"];
        let output = noetaxis(&metric_args(&files, &case, extra));
        let stdout = text(&output.stdout);
        let stderr = text(&output.stderr);
        if case["expectRefusal"] == true {
            assert_eq!(output.status.code(), Some(1), "{id}: {stdout}{stderr}");
            assert!(stdout.is_empty(), "{id}: {stdout}");
            assert!(stderr.starts_with("error: "), "{id}: {stderr}");
            assert_eq!(stderr.lines().count(), 1, "{id}: {stderr}");
            refused += 1;
            continue;
        }

        assert_eq!(output.status.code(), Some(0), "{id}: {stderr}");
        assert!(stderr.is_empty(), "{id}: {stderr}");
        assert!(stdout.starts_with("SELECT "), "{id}: {stdout}");
        assert!(stdout.ends_with('\n'), "{id}: {stdout}");
        assert_eq!(stdout.matches('\n').count(), 1, "{id}: {stdout}");
        let sql = stdout.trim_end_matches('\n');

        let mut query = vec!["query"];
        query.extend(files.iter().map(String::as_str));
        query.push(sql);
        let ran = noetaxis(&query);
        assert_eq!(
            ran.status.code(),
            Some(0),
            "{id}: {sql}: {}",
            text(&ran.stderr)
        );
        let rows = text(&ran.stdout);
        let metric = case["metric"]["metric"].as_str().unwrap();
        let header = rows.lines().next().unwrap();
        assert!(
            header.split('\t').any(|column| column == metric),
            "{id}: {header}"
        );
        compiled += 1;
    }
    assert!(compiled > 0, "{cases_file} has no compiling metric case");
    assert!(refused > 0, "{cases_file} has no refused metric case");
}

/// AC-9 and AC-10 by the binary: every metric case of the engine suite.
#[test]
fn every_metric_case_of_the_engine_suite_compiles_or_is_refused() {
    assert_metric_cases("evals/cases/engine.json", "evals/dataset", &[]);
}

/// AC-9 and AC-10 by the binary: every metric case of the hard engine suite,
/// with its glossary.
#[test]
fn every_metric_case_of_the_hard_engine_suite_compiles_or_is_refused() {
    assert_metric_cases(
        "evals/cases/engine-hard.json",
        "evals/dataset-hard",
        &["--glossary", HARD_GLOSSARY],
    );
}

#[test]
fn a_compiled_metric_counts_what_the_query_counts() {
    let files = dataset("evals/dataset");
    let mut args = vec!["metric", "--metric", "customers_count"];
    args.extend(files.iter().map(String::as_str));
    let output = noetaxis(&args);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let sql = text(&output.stdout);
    assert_eq!(
        sql,
        "SELECT COUNT(*) AS \"customers_count\" FROM \"customers\"\n"
    );

    let mut query = vec!["query"];
    query.extend(files.iter().map(String::as_str));
    query.push(sql.trim_end());
    let ran = noetaxis(&query);
    assert_eq!(text(&ran.stdout), "customers_count\n12\n");
}

#[test]
fn a_refusal_prints_the_compiler_reason() {
    let files = dataset("evals/dataset");
    let mut args = vec!["metric", "--metric", "total_revenue"];
    args.extend(files.iter().map(String::as_str));
    let output = noetaxis(&args);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = text(&output.stderr);
    assert!(
        stderr.starts_with("error: Unknown metric \"total_revenue\". Available: "),
        "{stderr}"
    );
    assert!(stderr.contains("customers_count"), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
}

#[test]
fn a_malformed_curation_file_fails_the_metric_naming_the_file() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("noetaxis-cli-metric");
    fs::create_dir_all(&dir).unwrap();
    let glossary = dir.join("malformed-glossary.json");
    fs::write(&glossary, "[").unwrap();
    let verdicts = dir.join("malformed-verdicts.json");
    fs::write(&verdicts, r#"{"verdicts": {}, "extra": 1}"#).unwrap();

    let files = dataset("evals/dataset");
    for (flag, file) in [("--glossary", &glossary), ("--verdicts", &verdicts)] {
        let mut args = vec!["metric", "--metric", "customers_count", flag];
        args.push(file.to_str().unwrap());
        args.extend(files.iter().map(String::as_str));
        let output = noetaxis(&args);
        let stderr = text(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{flag}: {stderr}");
        assert!(output.stdout.is_empty(), "{flag}");
        assert!(
            stderr.starts_with(&format!("error: {}: ", file.display())),
            "{flag}: {stderr}"
        );
        assert_eq!(stderr.lines().count(), 1, "{flag}: {stderr}");
    }
}

#[test]
fn metric_without_a_metric_is_a_usage_error() {
    let output = noetaxis(&["metric", "evals/dataset/customers.csv"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(text(&output.stderr).contains("--metric <NAME>"));
}
