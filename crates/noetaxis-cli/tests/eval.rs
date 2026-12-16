//! `noetaxis eval engine` run as a real process from the repository root, with
//! relative paths: the committed suites on the committed datasets, case files
//! derived from them with one case that does not pass, malformed inputs and an
//! empty or missing dataset directory.
//!
//! The datasets and case files are only ever read; every file these tests
//! write, and every path that does not exist, lives under
//! `CARGO_TARGET_TMPDIR`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

/// The repository root, the working directory of every run.
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// The committed cases of the evaluation dataset.
const CASES: &str = "evals/cases/engine.json";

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

/// The report of `eval engine` with `extra`, which must exit with `code` and
/// write nothing to stderr.
fn report(extra: &[&str], code: i32) -> String {
    let mut args = vec!["eval", "engine"];
    args.extend_from_slice(extra);
    let output = noetaxis(&args);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(code), "{args:?}: {stderr}");
    assert!(stderr.is_empty(), "{args:?}: {stderr}");
    text(&output.stdout)
}

/// The stderr of `eval engine` with `extra`, which must fail with status 1,
/// printing nothing on stdout and exactly one `error:` line.
fn failure(extra: &[&str]) -> String {
    let mut args = vec!["eval", "engine"];
    args.extend_from_slice(extra);
    let output = noetaxis(&args);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
    assert!(
        output.stdout.is_empty(),
        "{args:?}: {}",
        text(&output.stdout)
    );
    assert!(stderr.starts_with("error: "), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    stderr
}

/// The case lines of `report` as (id, outcome, first line of detail), and its
/// last line, the summary.
fn parse(report: &str) -> (Vec<(String, String, String)>, String) {
    assert!(report.ends_with('\n'), "{report}");
    let cases = report
        .lines()
        .take_while(|line| !line.is_empty())
        .map(|line| {
            let fields: Vec<&str> = line.split('\t').collect();
            match fields.as_slice() {
                [id, outcome, detail] => (id.to_string(), outcome.to_string(), detail.to_string()),
                _ => panic!("not a case line: {line:?}\n{report}"),
            }
        })
        .collect();
    let summary = report.lines().last().unwrap().to_string();
    (cases, summary)
}

/// The cases of the committed case file `file`.
fn committed(file: &str) -> Vec<Value> {
    let text = fs::read_to_string(Path::new(ROOT).join(file)).unwrap();
    serde_json::from_str::<Value>(&text)
        .unwrap()
        .as_array()
        .unwrap()
        .clone()
}

/// The case of `cases` with `id`.
fn case_mut<'a>(cases: &'a mut [Value], id: &str) -> &'a mut Value {
    cases
        .iter_mut()
        .find(|case| case["id"] == id)
        .unwrap_or_else(|| panic!("no case {id}"))
}

/// A scratch file `name` of `contents` under `CARGO_TARGET_TMPDIR`.
fn scratch(name: &str, contents: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("noetaxis-cli-eval");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    fs::write(&path, contents).unwrap();
    path
}

/// A scratch case file `name` holding `cases`.
fn case_file(name: &str, cases: &[Value]) -> PathBuf {
    scratch(name, &serde_json::to_string_pretty(cases).unwrap())
}

/// The report of the committed dataset graded against `cases`, written to the
/// scratch case file `name`, which must exit with `code`.
fn report_of(name: &str, cases: &[Value], code: i32) -> String {
    let file = case_file(name, cases);
    report(&["--cases-file", file.to_str().unwrap()], code)
}

/// Asserts that every case of `cases` but `id` passed and that `id` has
/// `outcome`, returning its detail.
fn only_outcome(cases: &[(String, String, String)], id: &str, outcome: &str) -> String {
    let mut found = None;
    for (case, actual, detail) in cases {
        if case == id {
            assert_eq!(actual, outcome, "{case}: {detail}");
            found = Some(detail.clone());
        } else {
            assert_eq!(actual, "pass", "{case}: {detail}");
            assert_eq!(detail, "", "{case}");
        }
    }
    found.unwrap_or_else(|| panic!("no result for {id}"))
}

#[test]
fn the_engine_suite_passes_every_case_on_the_evaluation_dataset() {
    let output = report(&[], 0);
    let (cases, summary) = parse(&output);
    assert_eq!(cases.len(), 18, "{output}");
    let ids: Vec<String> = committed(CASES)
        .iter()
        .map(|case| case["id"].as_str().unwrap().to_string())
        .collect();
    for ((id, outcome, detail), expected) in cases.iter().zip(&ids) {
        assert_eq!(id, expected, "{output}");
        assert_eq!(outcome, "pass", "{id}: {detail}");
        assert_eq!(detail, "", "{id}");
    }
    assert_eq!(summary, "engine: 18/18 passed (100.0%)");
    assert!(
        output.ends_with("\n\nengine: 18/18 passed (100.0%)\n"),
        "{output}"
    );

    let explicit = report(
        &[
            "--dataset",
            "evals/dataset",
            "--cases-file",
            CASES,
            "--row-budget",
            "1000000",
        ],
        0,
    );
    assert_eq!(explicit, output);
}

#[test]
fn an_invalid_row_budget_is_a_usage_error() {
    for value in ["0", "many"] {
        let output = noetaxis(&["eval", "engine", "--row-budget", value]);
        let stderr = text(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{value}: {stderr}");
        assert!(output.stdout.is_empty(), "{value}");
        assert!(stderr.contains("--row-budget"), "{value}: {stderr}");
    }
}

#[test]
fn the_hard_engine_suite_passes_every_case_with_its_glossary() {
    let output = report(
        &[
            "--dataset",
            "evals/dataset-hard",
            "--cases-file",
            "evals/cases/engine-hard.json",
            "--glossary",
            "evals/glossary-hard.json",
        ],
        0,
    );
    let (cases, summary) = parse(&output);
    assert_eq!(cases.len(), 25, "{output}");
    for (id, outcome, detail) in &cases {
        assert_eq!(outcome, "pass", "{id}: {detail}");
    }
    assert_eq!(summary, "engine: 25/25 passed (100.0%)");
}

#[test]
fn a_failing_case_exits_1_and_the_other_cases_are_still_graded() {
    let mut cases = committed(CASES);
    case_mut(&mut cases, "rel-order-items-orders")["minConfidence"] = json!(101);
    let output = report_of("min-confidence.json", &cases, 1);
    let (results, summary) = parse(&output);
    assert_eq!(results.len(), 18, "{output}");
    let detail = only_outcome(&results, "rel-order-items-orders", "fail");
    assert!(detail.starts_with("confidence "), "{detail}");
    assert!(detail.ends_with("% below floor 101%"), "{detail}");
    assert_eq!(summary, "engine: 17/18 passed (94.4%), 1 failed");
}

#[test]
fn an_absent_edge_that_is_inferred_fails() {
    let mut cases = committed(CASES);
    case_mut(&mut cases, "rel-order-items-orders")["absent"] = json!(true);
    let output = report_of("absent.json", &cases, 1);
    let (results, summary) = parse(&output);
    let detail = only_outcome(&results, "rel-order-items-orders", "fail");
    assert!(detail.starts_with("edge was inferred at "), "{detail}");
    assert!(detail.ends_with("% but must be absent"), "{detail}");
    assert_eq!(summary, "engine: 17/18 passed (94.4%), 1 failed");
}

#[test]
fn an_entity_with_a_missing_measure_fails() {
    let mut cases = committed(CASES);
    case_mut(&mut cases, "entity-customer")["measures"] =
        json!(["customers_count", "lifetime_value"]);
    let output = report_of("missing-measure.json", &cases, 1);
    let (results, summary) = parse(&output);
    let detail = only_outcome(&results, "entity-customer", "fail");
    assert_eq!(
        detail,
        "missing measure lifetime_value (have: customers_count)"
    );
    assert_eq!(summary, "engine: 17/18 passed (94.4%), 1 failed");
}

#[test]
fn an_expect_refusal_metric_that_compiles_fails_and_its_sql_follows_in_full() {
    let mut cases = committed(CASES);
    case_mut(&mut cases, "metric-count-compiles")["expectRefusal"] = json!(true);
    let output = report_of("compiles.json", &cases, 1);
    let (results, summary) = parse(&output);
    let detail = only_outcome(&results, "metric-count-compiles", "fail");
    assert_eq!(detail, "compiled but should have been refused:");
    assert!(
        output.contains(concat!(
            "\n\nmetric-count-compiles:\n",
            "  compiled but should have been refused:\n",
            "      SELECT "
        )),
        "{output}"
    );
    assert_eq!(summary, "engine: 17/18 passed (94.4%), 1 failed");
}

#[test]
fn a_term_with_a_wrong_resolves_to_fails() {
    let mut cases = committed(CASES);
    case_mut(&mut cases, "term-plan")["resolvesTo"] = json!("orders.plan");
    let output = report_of("wrong-term.json", &cases, 1);
    let (results, summary) = parse(&output);
    let detail = only_outcome(&results, "term-plan", "fail");
    assert!(detail.starts_with("resolved to "), "{detail}");
    assert!(detail.ends_with(", expected orders.plan"), "{detail}");
    assert_eq!(summary, "engine: 17/18 passed (94.4%), 1 failed");
}

#[test]
fn an_unknown_kind_fails() {
    let mut cases = committed(CASES);
    cases.push(json!({"id": "unknown-kind", "kind": "dimension", "term": "plan"}));
    let output = report_of("unknown-kind.json", &cases, 1);
    let (results, summary) = parse(&output);
    assert_eq!(results.len(), 19, "{output}");
    let detail = only_outcome(&results, "unknown-kind", "fail");
    assert_eq!(detail, "unknown case kind \"dimension\"");
    assert_eq!(summary, "engine: 18/19 passed (94.7%), 1 failed");
}

#[test]
fn a_case_that_cannot_be_graded_is_an_error_and_exits_1() {
    let mut cases = committed(CASES);
    cases.insert(0, json!({"id": "no-edge", "kind": "relationship"}));
    let output = report_of("no-edge.json", &cases, 1);
    let (results, summary) = parse(&output);
    assert_eq!(results.len(), 19, "{output}");
    let detail = only_outcome(&results, "no-edge", "error");
    assert_eq!(detail, "relationship case has no \"edge\"");
    assert_eq!(summary, "engine: 18/19 passed (94.7%), 1 errored");
}

#[test]
fn a_malformed_or_missing_case_file_is_one_error_naming_the_file() {
    let malformed = scratch("malformed-cases.json", "[{\"id\": \"x\", \"kind\": ");
    let path = malformed.to_str().unwrap();
    let stderr = failure(&["--cases-file", path]);
    assert!(
        stderr.starts_with(&format!("error: {path}: $: invalid JSON")),
        "{stderr}"
    );

    let not_cases = scratch("not-cases.json", r#"[{"id": "x"}]"#);
    let path = not_cases.to_str().unwrap();
    let stderr = failure(&["--cases-file", path]);
    assert!(
        stderr.starts_with(&format!("error: {path}: $[0]: missing field `kind`")),
        "{stderr}"
    );

    let missing = Path::new(env!("CARGO_TARGET_TMPDIR")).join("noetaxis-cli-eval/none.json");
    let path = missing.to_str().unwrap();
    let stderr = failure(&["--cases-file", path]);
    assert!(
        stderr.starts_with(&format!("error: {path}: cannot read the file")),
        "{stderr}"
    );
    assert!(!missing.exists());
}

#[test]
fn a_malformed_glossary_is_one_error_naming_the_file() {
    let malformed = scratch("malformed-glossary.json", "{not json");
    let path = malformed.to_str().unwrap();
    let stderr = failure(&["--glossary", path]);
    assert!(
        stderr.starts_with(&format!("error: {path}: $: invalid JSON")),
        "{stderr}"
    );
}

#[test]
fn an_empty_or_missing_dataset_directory_is_an_error() {
    let empty = Path::new(env!("CARGO_TARGET_TMPDIR")).join("noetaxis-cli-eval/empty-dataset");
    fs::create_dir_all(&empty).unwrap();
    fs::write(empty.join("notes.txt"), "not a data file").unwrap();
    fs::create_dir_all(empty.join("nested.csv")).unwrap();
    let path = empty.to_str().unwrap();
    let stderr = failure(&["--dataset", path]);
    assert_eq!(
        stderr,
        format!("error: {path}: no .csv, .parquet or .json file\n")
    );

    let missing = Path::new(env!("CARGO_TARGET_TMPDIR")).join("noetaxis-cli-eval/no-dataset");
    let path = missing.to_str().unwrap();
    let stderr = failure(&["--dataset", path]);
    assert!(
        stderr.starts_with(&format!("error: {path}: cannot read the directory")),
        "{stderr}"
    );
    assert!(!missing.exists());
}
