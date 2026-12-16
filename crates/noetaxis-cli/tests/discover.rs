//! `noetaxis discover <PATH>...` run as a real process from the repository root,
//! with relative paths, against the committed CSV fixtures and the hard
//! evaluation dataset, whose expected edges come from the relationship cases of
//! `evals/cases/engine-hard.json`, read at test time.
//!
//! The datasets are only ever read; every path that does not exist lives under
//! `CARGO_TARGET_TMPDIR`.
//!
//! `observedAt`, the time of the run, is the one value that differs between two
//! runs, so outputs are compared after removing it.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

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
/// documented order: confidence descending, then key ascending, without their
/// `observedAt`.
/// CSV files declare no foreign key, so both are inferred.
const FIXTURE_RELATIONSHIPS: &str = concat!(
    r#"{"relationships":["#,
    r#"{"key":"events.user_id->users.id","#,
    r#""from":{"table":"events","column":"user_id"},"to":{"table":"users","column":"id"},"#,
    r#""confidence":100,"cardinality":"many-to-one","#,
    r#""signals":{"valueOverlap":1.0,"nameSimilarity":1.0,"typeMatch":1.0,"cardinalityShape":1.0},"#,
    r#""kind":"inferred","provenance":{"source":"inference","constraint":null}},"#,
    r#"{"key":"payments.user_id->users.id","#,
    r#""from":{"table":"payments","column":"user_id"},"to":{"table":"users","column":"id"},"#,
    r#""confidence":100,"cardinality":"many-to-one","#,
    r#""signals":{"valueOverlap":1.0,"nameSimilarity":1.0,"typeMatch":1.0,"cardinalityShape":1.0},"#,
    r#""kind":"inferred","provenance":{"source":"inference","constraint":null}}"#,
    r#"],"observations":[]}"#,
    "\n"
);

/// Every field of a relationship, in the documented order.
const RELATIONSHIP_FIELDS: [&str; 9] = [
    "key",
    "from",
    "to",
    "confidence",
    "cardinality",
    "signals",
    "kind",
    "provenance",
    "observedAt",
];

/// The `observedAt` field as it follows the provenance of a relationship.
const OBSERVED_AT: &str = ",\"observedAt\":";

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

/// The milliseconds since the Unix epoch now.
fn now_millis() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

/// The stdout of a `discover` run that must succeed, with the `observedAt` of
/// every relationship removed, after asserting that every relationship has
/// one, that they are all the same, and that it was taken during the run.
fn discover(args: &[&str]) -> String {
    let before = now_millis();
    let output = success(args);
    let after = now_millis();

    let mut stamps = Vec::new();
    let mut stripped = String::with_capacity(output.len());
    let mut rest = output.as_str();
    while let Some(start) = rest.find(OBSERVED_AT) {
        stripped.push_str(&rest[..start]);
        let value = &rest[start + OBSERVED_AT.len()..];
        let digits = value
            .find(|character: char| !character.is_ascii_digit())
            .unwrap_or(value.len());
        stamps.push(value[..digits].parse::<u64>().unwrap());
        rest = &value[digits..];
    }
    stripped.push_str(rest);

    let document: Value = serde_json::from_str(&output).unwrap();
    let relationships = document["relationships"].as_array().unwrap();
    assert_eq!(stamps.len(), relationships.len(), "{output}");
    for (relationship, stamp) in relationships.iter().zip(&stamps) {
        assert_eq!(
            relationship["observedAt"].as_u64(),
            Some(*stamp),
            "{output}"
        );
    }
    if let Some(first) = stamps.first() {
        assert!(stamps.iter().all(|stamp| stamp == first), "{output}");
        assert!((before..=after).contains(first), "{before} {first} {after}");
    }
    stripped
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

/// Asserts that the object `value` has exactly the keys `expected`; their
/// order is asserted on the printed bytes, since a parsed object sorts them.
fn assert_keys(value: &Value, expected: &[&str]) {
    let mut keys: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    let mut expected = expected.to_vec();
    expected.sort_unstable();
    assert_eq!(keys, expected, "{value}");
}

/// Asserts that every relationship is well formed: it has every field in the
/// documented order, its key names its endpoints, its confidence is an integer
/// from 50 to 100, its cardinality is one of the two, it has exactly the four
/// signals, each a number from 0 to 1, and, since data files declare no
/// foreign key, it is inferred, from inference, without a constraint.
fn assert_well_formed(relationships: &[Value]) {
    for relationship in relationships {
        assert_keys(relationship, &RELATIONSHIP_FIELDS);
        assert_eq!(relationship["kind"], "inferred", "{relationship}");
        assert_eq!(
            relationship["provenance"],
            serde_json::json!({"source": "inference", "constraint": null}),
            "{relationship}"
        );
        assert!(relationship["observedAt"].is_u64(), "{relationship}");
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
    let output = discover(&args);
    assert_eq!(output, FIXTURE_RELATIONSHIPS);
    assert_eq!(discover(&args), output, "a second run printed other bytes");

    // The order of the paths does not change the result.
    let reversed: Vec<&str> = ["discover"]
        .into_iter()
        .chain(FIXTURES.iter().rev().copied())
        .collect();
    assert_eq!(discover(&reversed), output);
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
    let document: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(document["observations"], Value::Array(Vec::new()));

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
    assert_eq!(
        discover(&args),
        discover(&args),
        "a second run printed other bytes"
    );
}

#[test]
fn a_lowered_row_budget_still_discovers_on_the_samples() {
    // The fixtures have 5, 8 and 10 rows, so with a budget of 6 payments and
    // events are read through their samples; discovery still succeeds, every
    // relationship stays well formed, and the samples are repeatable.
    let mut args = vec!["discover", "--row-budget", "6"];
    args.extend(FIXTURES);
    let output = discover(&args);
    let document: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(document["observations"], Value::Array(Vec::new()));
    assert_well_formed(&relationships(&success(&args)));
    assert_eq!(discover(&args), output, "a second run printed other bytes");
}

#[test]
fn discover_over_a_postgres_url_and_a_local_file_is_refused_as_cross_source() {
    // The URL names a host that is never connected to: the request is refused
    // before any source is opened.
    let output = noetaxis(&[
        "discover",
        "postgres://reader@db.invalid:5432/shop",
        FIXTURES[0],
    ]);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(output.stdout.is_empty(), "{}", text(&output.stdout));
    assert!(stderr.starts_with("error: "), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(stderr.contains("cross-source"), "{stderr}");
    assert!(stderr.contains("Phase 8"), "{stderr}");
    assert!(!stderr.contains("panicked at"), "{stderr}");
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
fn discover_help_lists_the_statement_timeout_and_the_row_budget() {
    let help = success(&["discover", "--help"]);
    assert!(help.contains("--statement-timeout-ms <MS>"), "{help}");
    assert!(help.contains("4  A statement ran past"), "{help}");
    assert!(help.contains("--row-budget <ROWS>"), "{help}");
    assert!(help.contains("[default: 1000000]"), "{help}");
}

#[test]
fn an_invalid_row_budget_is_a_usage_error() {
    for value in ["0", "many", "1.5"] {
        let output = noetaxis(&["discover", "--row-budget", value, FIXTURES[0]]);
        let stderr = text(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{value}: {stderr}");
        assert!(output.stdout.is_empty(), "{value}");
        assert!(stderr.contains("--row-budget"), "{value}: {stderr}");
    }
}
