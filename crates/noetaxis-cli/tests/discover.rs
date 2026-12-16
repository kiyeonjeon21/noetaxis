//! `noetaxis discover <PATH>...` run as a real process from the repository root,
//! with relative paths, against the committed CSV fixtures and the hard
//! evaluation dataset, whose expected edges come from the relationship cases of
//! `evals/cases/engine-hard.json`, read at test time.
//!
//! The datasets are only ever read; every path that does not exist lives under
//! `CARGO_TARGET_TMPDIR`.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

/// The repository root, the working directory of every run.
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// The three fixture files, in the order the tests pass them.
const FIXTURES: [&str; 3] = [
    "fixtures/data/events.csv",
    "fixtures/data/payments.csv",
    "fixtures/data/users.csv",
];

/// The two relationships of the fixtures, the oracle's expectation in the test
/// "inspect fixtures yields exactly the two true relationships", in the
/// documented order: confidence descending, then key ascending.
const FIXTURE_RELATIONSHIPS: &str = concat!(
    r#"{"relationships":["#,
    r#"{"key":"events.user_id->users.id","#,
    r#""from":{"table":"events","column":"user_id"},"to":{"table":"users","column":"id"},"#,
    r#""confidence":100,"cardinality":"many-to-one","#,
    r#""signals":{"valueOverlap":1.0,"nameSimilarity":1.0,"typeMatch":1.0,"cardinalityShape":1.0}},"#,
    r#"{"key":"payments.user_id->users.id","#,
    r#""from":{"table":"payments","column":"user_id"},"to":{"table":"users","column":"id"},"#,
    r#""confidence":100,"cardinality":"many-to-one","#,
    r#""signals":{"valueOverlap":1.0,"nameSimilarity":1.0,"typeMatch":1.0,"cardinalityShape":1.0}}"#,
    "]}\n"
);

/// The four signals, in the documented order.
const SIGNALS: [&str; 4] = [
    "valueOverlap",
    "nameSimilarity",
    "typeMatch",
    "cardinalityShape",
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

/// The relationships of `output`, which must be one JSON document and one
/// newline, with no absolute path in it.
fn relationships(output: &str) -> Vec<Value> {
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
    let document: Value = serde_json::from_str(output).unwrap();
    document["relationships"].as_array().unwrap().clone()
}

/// The relationship of `relationships` with `key`, if any.
fn find<'a>(relationships: &'a [Value], key: &str) -> Option<&'a Value> {
    relationships
        .iter()
        .find(|relationship| relationship["key"] == key)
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

/// Asserts that every relationship is well formed: its key names its endpoints,
/// its confidence is an integer from 50 to 100, its cardinality is one of the
/// two, and it has exactly the four signals, each a number from 0 to 1.
fn assert_well_formed(relationships: &[Value]) {
    for relationship in relationships {
        let endpoint = |side: &str| {
            format!(
                "{}.{}",
                relationship[side]["table"].as_str().unwrap(),
                relationship[side]["column"].as_str().unwrap()
            )
        };
        assert_eq!(
            relationship["key"].as_str().unwrap(),
            format!("{}->{}", endpoint("from"), endpoint("to"))
        );
        let confidence = relationship["confidence"].as_u64().unwrap();
        assert!((50..=100).contains(&confidence), "{relationship}");
        let cardinality = relationship["cardinality"].as_str().unwrap();
        assert!(
            ["many-to-one", "one-to-one"].contains(&cardinality),
            "{relationship}"
        );
        let signals = relationship["signals"].as_object().unwrap();
        assert_eq!(signals.len(), SIGNALS.len(), "{relationship}");
        for signal in SIGNALS {
            let value = signals[signal].as_f64().unwrap();
            assert!((0.0..=1.0).contains(&value), "{signal}: {relationship}");
        }
    }
}

#[test]
fn discover_finds_exactly_the_two_fixture_relationships() {
    let mut args = vec!["discover"];
    args.extend(FIXTURES);
    let output = success(&args);
    let relationships = relationships(&output);
    assert_well_formed(&relationships);
    assert_eq!(output, FIXTURE_RELATIONSHIPS);
    assert_eq!(success(&args), output, "a second run printed other bytes");

    // The order of the paths does not change the result.
    let reversed: Vec<&str> = ["discover"]
        .into_iter()
        .chain(FIXTURES.iter().rev().copied())
        .collect();
    assert_eq!(success(&reversed), output);
}

#[test]
fn discover_meets_every_relationship_case_of_the_hard_evaluation() {
    let cases: Value = serde_json::from_str(
        &fs::read_to_string(Path::new(ROOT).join("evals/cases/engine-hard.json")).unwrap(),
    )
    .unwrap();
    let cases: Vec<&Value> = cases
        .as_array()
        .unwrap()
        .iter()
        .filter(|case| case["kind"] == "relationship")
        .collect();

    let files = hard_dataset();
    let mut args = vec!["discover"];
    args.extend(files.iter().map(String::as_str));
    let output = success(&args);
    let relationships = relationships(&output);
    assert_well_formed(&relationships);

    let mut expected = 0;
    let mut absent = 0;
    for case in &cases {
        let id = case["id"].as_str().unwrap();
        let edge = case["edge"].as_str().unwrap();
        if case["absent"] == true {
            absent += 1;
            assert!(
                find(&relationships, edge).is_none(),
                "{id}: {edge} must be absent:\n{output}"
            );
        } else {
            expected += 1;
            let min = case["minConfidence"].as_u64().unwrap();
            let found = find(&relationships, edge)
                .unwrap_or_else(|| panic!("{id}: {edge} missing:\n{output}"));
            let confidence = found["confidence"].as_u64().unwrap();
            assert!(
                confidence >= min,
                "{id}: {edge} has confidence {confidence}, below {min}"
            );
        }
    }
    assert!(expected > 0, "no expected edge among the cases");
    assert!(absent > 0, "no absent edge among the cases");
    assert_eq!(success(&args), output, "a second run printed other bytes");
}

#[test]
fn discover_of_a_missing_file_fails_with_one_error_line_and_status_1() {
    let missing = Path::new(env!("CARGO_TARGET_TMPDIR")).join("noetaxis-cli-discover/missing.csv");
    let output = noetaxis(&["discover", FIXTURES[0], missing.to_str().unwrap()]);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(output.stdout.is_empty(), "{}", text(&output.stdout));
    assert!(stderr.starts_with("error: "), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(stderr.contains("missing.csv"), "{stderr}");
    assert!(!missing.exists());
}

#[test]
fn discover_without_a_path_is_a_usage_error() {
    let output = noetaxis(&["discover"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(text(&output.stderr).contains("<PATH>"));
}

#[test]
fn discover_help_lists_the_statement_timeout() {
    let help = success(&["discover", "--help"]);
    assert!(help.contains("--statement-timeout-ms <MS>"), "{help}");
    assert!(help.contains("4  A statement ran past"), "{help}");
}
