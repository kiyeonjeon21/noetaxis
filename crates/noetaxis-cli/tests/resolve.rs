//! `noetaxis resolve <PATH>... --term <TERM>` run as a real process from the
//! repository root, with relative paths, against the committed evaluation
//! datasets: every term case of `evals/cases/engine.json` on `evals/dataset`
//! without a glossary, and of `evals/cases/engine-hard.json` on
//! `evals/dataset-hard` with `evals/glossary-hard.json`, read at test time, and
//! a term that matches nothing.
//!
//! The datasets and cases are only ever read.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

/// The repository root, the working directory of every run.
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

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

/// The cases of `file` whose kind is `kind`.
fn cases(file: &str, kind: &str) -> Vec<Value> {
    let text = fs::read_to_string(Path::new(ROOT).join(file)).unwrap();
    let cases: Vec<Value> = serde_json::from_str(&text).unwrap();
    cases
        .into_iter()
        .filter(|case| case["kind"] == kind)
        .collect()
}

/// The compact JSON of the match `found` up to its score, with its keys in the
/// documented order: term, kind, target (entity, table, then column or metric
/// when set), resolvesTo and score.
///
/// The score itself is left out, because `serde_json` does not read every float
/// back to the same bits it was written from.
fn in_documented_order(found: &Value) -> String {
    let json = |value: &Value| serde_json::to_string(value).unwrap();
    let target = &found["target"];
    let mut keys: Vec<&String> = target.as_object().unwrap().keys().collect();
    keys.retain(|key| *key != "entity" && *key != "table");
    assert!(
        keys.iter().all(|key| *key == "column" || *key == "metric"),
        "{found}"
    );
    let mut target_text = format!(
        "{{\"entity\":{},\"table\":{}",
        json(&target["entity"]),
        json(&target["table"])
    );
    for key in ["column", "metric"] {
        if let Some(value) = target.get(key) {
            target_text.push_str(&format!(",\"{key}\":{}", json(value)));
        }
    }
    format!(
        "{{\"term\":{},\"kind\":{},\"target\":{target_text}}},\"resolvesTo\":{},\"score\":",
        json(&found["term"]),
        json(&found["kind"]),
        json(&found["resolvesTo"]),
    )
}

/// The matches of `resolve` on `files` for `term` with `extra` flags; the
/// output must be one JSON document and one newline with keys in the
/// documented order.
fn resolve(files: &[String], term: &str, extra: &[&str]) -> Vec<Value> {
    let mut args = vec!["resolve"];
    args.extend(files.iter().map(String::as_str));
    args.extend(["--term", term]);
    args.extend_from_slice(extra);
    let output = success(&args);
    assert!(output.ends_with("}\n"), "{output}");
    assert_eq!(output.matches('\n').count(), 1, "{output}");
    let document: Value = serde_json::from_str(&output).unwrap();
    let matches = document["matches"].as_array().unwrap().clone();
    assert!(matches.len() <= 5, "{output}");
    for found in &matches {
        assert!(output.contains(&in_documented_order(found)), "{output}");
        assert!(found["score"].as_f64().unwrap() > 0.0, "{found}");
    }
    matches
}

/// Asserts that every term case of `cases_file` resolves on `dataset_dir`, with
/// `extra` flags, to its `resolvesTo` among the printed matches.
fn assert_term_cases(cases_file: &str, dataset_dir: &str, extra: &[&str]) {
    let files = dataset(dataset_dir);
    let cases = cases(cases_file, "term");
    assert!(!cases.is_empty(), "{cases_file} has no term case");
    for case in cases {
        let term = case["term"].as_str().unwrap();
        let expected = case["resolvesTo"].as_str().unwrap();
        let matches = resolve(&files, term, extra);
        let targets: Vec<&str> = matches
            .iter()
            .map(|found| found["resolvesTo"].as_str().unwrap())
            .collect();
        assert!(
            targets.contains(&expected),
            "{}: {term:?} resolves to {targets:?}, not {expected:?}",
            case["id"]
        );
    }
}

/// AC-8: every term case of the engine suite resolves on its dataset.
#[test]
fn every_term_case_of_the_engine_suite_resolves() {
    assert_term_cases("evals/cases/engine.json", "evals/dataset", &[]);
}

/// AC-8: every term case of the hard engine suite resolves with its glossary.
#[test]
fn every_term_case_of_the_hard_engine_suite_resolves_with_the_glossary() {
    assert_term_cases(
        "evals/cases/engine-hard.json",
        "evals/dataset-hard",
        &["--glossary", "evals/glossary-hard.json"],
    );
}

/// A glossary-backed business word reaches its opaque measure only with the
/// glossary.
#[test]
fn a_business_word_reaches_an_opaque_measure_only_with_the_glossary() {
    let files = dataset("evals/dataset-hard");
    let targets = |extra: &[&str]| -> Vec<String> {
        resolve(&files, "revenue", extra)
            .iter()
            .map(|found| found["resolvesTo"].as_str().unwrap().to_string())
            .collect()
    };
    assert!(!targets(&[]).contains(&"inv_sum_net_amt".to_string()));
    assert!(
        targets(&["--glossary", "evals/glossary-hard.json"])
            .contains(&"inv_sum_net_amt".to_string())
    );
}

#[test]
fn the_matches_name_their_target_and_print_the_same_bytes_on_every_run() {
    let files = dataset("evals/dataset");
    let matches = resolve(&files, "plan", &[]);
    let plan = matches
        .iter()
        .find(|found| found["resolvesTo"] == "customers.plan")
        .unwrap();
    assert_eq!(plan["kind"], "dimension");
    assert_eq!(
        plan["target"],
        serde_json::json!({"entity": "Customer", "table": "customers", "column": "plan"})
    );

    let mut args = vec!["resolve", "--term", "order items"];
    args.extend(files.iter().map(String::as_str));
    assert_eq!(success(&args), success(&args));
}

#[test]
fn a_term_that_shares_no_word_prints_an_empty_list_and_exits_0() {
    let mut args = vec!["resolve", "--term", "zebra"];
    let files = dataset("evals/dataset");
    args.extend(files.iter().map(String::as_str));
    assert_eq!(success(&args), "{\"matches\":[]}\n");
}

#[test]
fn resolve_without_a_term_is_a_usage_error() {
    let output = noetaxis(&["resolve", "evals/dataset/customers.csv"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(text(&output.stderr).contains("--term <TERM>"));
}
