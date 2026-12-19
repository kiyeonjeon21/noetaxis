//! Checks the Phase 4 performance baseline record,
//! `docs/performance/phase-4-baseline.md`, against the script that takes it,
//! `scripts/perf-baseline.sh`, so neither can drop a measurement the other
//! still names.
//!
//! The test asserts no measured value: the record is a baseline, not a target.

use std::fs;
use std::path::{Path, PathBuf};

/// The Phase 4 record, relative to the repository root.
const RECORD: &str = "docs/performance/phase-4-baseline.md";

/// The script, relative to the repository root.
const SCRIPT: &str = "scripts/perf-baseline.sh";

/// The label of every Phase 4 value the script prints, in order, each the start
/// of one of its output lines: the four measurements (the fourth as the protocol
/// latency, the CLI latency and their difference) and the clock overhead every
/// timed interval holds.
const PHASE_4_LABELS: [&str; 7] = [
    "startup time to ready",
    "idle resident memory",
    "release binary size of noetaxisd",
    "query latency through the protocol",
    "query latency through the CLI",
    "protocol minus CLI latency",
    "clock overhead",
];

/// The label of every Phase 5 value the script prints after the Phase 4 ones,
/// in order: the query latency through the MCP tool on the source and SQL of
/// the Phase 4 query lines, the terminal echo latency, the snapshot size and
/// time of a full-screen terminal, the idle memory with one terminal and one
/// Agent block, and the release binary size of the client.
const PHASE_5_LABELS: [&str; 6] = [
    "query latency through the MCP tool",
    "terminal echo latency",
    "terminal snapshot size",
    "terminal snapshot time",
    "idle resident memory with one terminal and one Agent block",
    "release binary size of noetaxis",
];

/// The start of a line of the script that prints a labeled value. The script
/// prints them at its top level, so the indented `printf` lines of its
/// functions, such as the one of its log, do not match.
const PRINTED_VALUE: &str = "printf '";

/// The length of a full commit hash in hexadecimal digits.
const COMMIT_HASH_LENGTH: usize = 40;

/// The root of the repository.
fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(relative: &str) -> String {
    let path = repository().join(relative);
    fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
}

/// Whether `text` holds a run of exactly [`COMMIT_HASH_LENGTH`] lowercase
/// hexadecimal digits.
fn holds_commit_hash(text: &str) -> bool {
    text.split(|c: char| !(c.is_ascii_digit() || ('a'..='f').contains(&c)))
        .any(|run| run.len() == COMMIT_HASH_LENGTH)
}

/// The labels of the values `script` prints, in order: the text before the
/// first `: ` of each line that starts with [`PRINTED_VALUE`].
fn printed_labels(script: &str) -> Vec<&str> {
    script
        .lines()
        .filter_map(|line| line.strip_prefix(PRINTED_VALUE))
        .filter_map(|format| format.split_once(": "))
        .map(|(label, _)| label)
        .collect()
}

/// What is wrong with the labels `script` prints: anything but the Phase 4
/// labels followed by the Phase 5 labels, in order.
fn label_problems(script: &str) -> Vec<String> {
    let printed = printed_labels(script);
    let expected: Vec<&str> = PHASE_4_LABELS
        .iter()
        .chain(PHASE_5_LABELS.iter())
        .copied()
        .collect();
    if printed == expected {
        Vec::new()
    } else {
        vec![format!(
            "{SCRIPT} prints the labels {printed:?}, not {expected:?}"
        )]
    }
}

/// What is wrong with the record `path`: no full commit hash, no mention of the
/// script, or a label of `labels` missing as the start of a printed line,
/// `<label>: `.
fn record_problems(path: &str, labels: &[&str]) -> Vec<String> {
    let record = read(path);
    let mut problems = Vec::new();
    if !holds_commit_hash(&record) {
        problems.push(format!(
            "{path} holds no {COMMIT_HASH_LENGTH}-digit commit hash"
        ));
    }
    if !record.contains(SCRIPT) {
        problems.push(format!("{path} does not name {SCRIPT}"));
    }
    for label in labels {
        if !record.contains(&format!("{label}: ")) {
            problems.push(format!("{path} does not name `{label}: `"));
        }
    }
    problems
}

#[test]
fn the_performance_baseline_record_names_its_commit_its_script_and_every_measurement_the_script_prints()
 {
    let mut problems = label_problems(&read(SCRIPT));
    problems.extend(record_problems(RECORD, &PHASE_4_LABELS));
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn a_commit_hash_is_found_only_at_its_full_length() {
    assert!(holds_commit_hash(
        "Commit `3944ff5dc10260a6d0afa00c9a446bb401d8cc5a`."
    ));
    assert!(!holds_commit_hash("Commit `3944ff5`."));
    assert!(!holds_commit_hash(
        "A 41-digit run 3944ff5dc10260a6d0afa00c9a446bb401d8cc5a0 is no hash."
    ));
    assert!(!holds_commit_hash(
        "Uppercase 3944FF5DC10260A6D0AFA00C9A446BB401D8CC5A is not git's spelling."
    ));
}
