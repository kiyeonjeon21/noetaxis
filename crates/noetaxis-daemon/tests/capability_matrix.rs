//! Checks the Phase 4 and Phase 5 rows of the capability matrix,
//! `docs/capability-matrix.md`, against the tests of the workspace, so the
//! matrix cannot drift from them, as `threat_model.rs` does for the threat
//! model.
//!
//! A Phase 4 row is a table row, a line that starts with `|`, whose text
//! holds [`PHASE_4`], and a Phase 5 row one whose text holds [`PHASE_5`].
//! Each must cite at least one test, a backticked lowercase Rust path whose
//! last segment has at least [`doc_support::MIN_TEST_NAME_UNDERSCORES`]
//! underscores ([`doc_support::cited_test`]), and at least one test file, a
//! backticked path that starts with [`CRATE_PREFIX`] and ends with `.rs`,
//! relative to `crates/`.
//! A row names a test that carries the `ignore` attribute on purpose, such as
//! the macOS Keychain test, in double quotes, which the check does not take as
//! a citation.
//!
//! The tests fail when a row of their phase cites no test or no test file,
//! when a test it cites is not a test function under `crates/` or carries
//! the `ignore` attribute, when a file it cites does not exist under
//! `crates/`, and when the matrix has fewer than [`MIN_PHASE_4_ROWS`] Phase 4
//! rows or [`MIN_PHASE_5_ROWS`] Phase 5 rows, so a filter that matches
//! nothing cannot pass.

mod doc_support;

use std::collections::BTreeMap;

use doc_support::{TestFunction, backticked, cited_tests, workspace_tests};

/// The matrix, relative to the repository root.
const MATRIX: &str = "docs/capability-matrix.md";

/// The words that make a table row a Phase 4 row.
const PHASE_4: &str = "ROADMAP Phase 4";

/// How many Phase 4 rows the matrix has at least: fewer than the Phase 4
/// capabilities the matrix lists, one row each.
const MIN_PHASE_4_ROWS: usize = 25;

/// The words that make a table row a Phase 5 row.
const PHASE_5: &str = "ROADMAP Phase 5";

/// How many Phase 5 rows the matrix has at least: fewer than the Phase 5
/// capabilities the matrix lists, one row each.
const MIN_PHASE_5_ROWS: usize = 20;

/// How a backticked test file starts: the directory of a crate under
/// `crates/`.
const CRATE_PREFIX: &str = "noetaxis-";

/// The rows of `document` whose text holds `phase`, [`PHASE_4`] or
/// [`PHASE_5`].
fn phase_rows<'a>(document: &'a str, phase: &str) -> Vec<&'a str> {
    document
        .lines()
        .filter(|line| line.starts_with('|') && line.contains(phase))
        .collect()
}

/// The test files `row` cites, relative to `crates/`.
fn cited_files(row: &str) -> Vec<&str> {
    backticked(row)
        .into_iter()
        .filter(|span| {
            span.starts_with(CRATE_PREFIX)
                && span.ends_with(".rs")
                && !span.contains(char::is_whitespace)
        })
        .collect()
}

/// What is wrong with the rows of `phase` of `document`, given the test
/// functions of the workspace and whether a path under `crates/` exists.
fn problems(
    document: &str,
    phase: &str,
    tests: &BTreeMap<String, TestFunction>,
    file_exists: impl Fn(&str) -> bool,
) -> Vec<String> {
    let mut found = Vec::new();
    for row in phase_rows(document, phase) {
        let capability = row
            .trim_start_matches('|')
            .split(" | ")
            .next()
            .unwrap_or(row)
            .trim();
        let cited = cited_tests(row);
        if cited.is_empty() {
            found.push(format!("{capability}: cites no test in backticks"));
        }
        for name in cited {
            match tests.get(name) {
                None => found.push(format!(
                    "{capability}: `{name}` is not a test function under crates/"
                )),
                Some(TestFunction::Ignored) => {
                    found.push(format!("{capability}: `{name}` is ignored"));
                }
                Some(TestFunction::Runs) => {}
            }
        }
        let files = cited_files(row);
        if files.is_empty() {
            found.push(format!("{capability}: cites no test file under crates/"));
        }
        for file in files {
            if !file_exists(file) {
                found.push(format!(
                    "{capability}: `{file}` is not a file under crates/"
                ));
            }
        }
    }
    found
}

/// Checks the rows of `phase`, at least `min_rows` of them, and that the
/// scan of `crates/` finds the test `this_test` that runs the check.
fn check_rows(phase: &str, min_rows: usize, this_test: &str) {
    let document = doc_support::read(MATRIX);
    let rows = phase_rows(&document, phase).len();
    assert!(
        rows >= min_rows,
        "{MATRIX} has only {rows} rows holding \"{phase}\", fewer than {min_rows}"
    );
    let tests = workspace_tests();
    assert!(
        tests.contains_key(this_test),
        "the scan of crates/ does not find the test {this_test}"
    );
    let crates = doc_support::repository().join("crates");
    let found = problems(&document, phase, &tests, |file| crates.join(file).is_file());
    assert!(found.is_empty(), "{MATRIX}:\n{}", found.join("\n"));
}

#[test]
fn every_test_cited_by_a_phase_4_row_of_the_capability_matrix_exists() {
    check_rows(
        PHASE_4,
        MIN_PHASE_4_ROWS,
        "every_test_cited_by_a_phase_4_row_of_the_capability_matrix_exists",
    );
}

#[test]
fn every_test_cited_by_a_phase_5_row_of_the_capability_matrix_exists() {
    check_rows(
        PHASE_5,
        MIN_PHASE_5_ROWS,
        "every_test_cited_by_a_phase_5_row_of_the_capability_matrix_exists",
    );
}

#[test]
fn the_row_check_finds_every_kind_of_problem_and_only_in_phase_4_rows() {
    let tests = BTreeMap::from([
        ("one_two_three_four".to_owned(), TestFunction::Runs),
        (
            "an_ignored_test_of_the_check".to_owned(),
            TestFunction::Ignored,
        ),
    ]);
    let file_exists = |file: &str| file == "noetaxis-daemon/tests/present.rs";
    let document = concat!(
        "# Matrix\n",
        "\n",
        "Prose naming ROADMAP Phase 4 and `a_name_nobody_declares` is no row.\n",
        "\n",
        "| Capability | TypeScript | Rust | Notes |\n",
        "|---|---|---|---|\n",
        "| Good | Not applicable | Implemented and tested | ROADMAP Phase 4. `noetaxis-daemon/tests/present.rs` `one_two_three_four`. |\n",
        "| Missing | Not applicable | Implemented and tested | ROADMAP Phase 4. `noetaxis-daemon/tests/present.rs` `a_name_nobody_declares`. |\n",
        "| Ignored | Not applicable | Implemented and tested | ROADMAP Phase 4. `noetaxis-daemon/tests/present.rs` `an_ignored_test_of_the_check`. |\n",
        "| Quoted | Not applicable | Implemented and tested | ROADMAP Phase 4. `noetaxis-daemon/tests/present.rs` \"one_two_three_four\". |\n",
        "| No file | Not applicable | Implemented and tested | ROADMAP Phase 4. `tests/present.rs` `one_two_three_four`. |\n",
        "| Gone file | Not applicable | Implemented and tested | ROADMAP Phase 4. `noetaxis-daemon/tests/gone.rs` `one_two_three_four`. |\n",
        "| Other phase | Planned | Planned | ROADMAP Phase 3. `a_name_nobody_declares`. |\n",
    );
    assert_eq!(phase_rows(document, PHASE_4).len(), 6);
    assert_eq!(phase_rows(document, PHASE_5).len(), 0);
    assert_eq!(
        problems(document, PHASE_4, &tests, file_exists),
        [
            "Missing: `a_name_nobody_declares` is not a test function under crates/",
            "Ignored: `an_ignored_test_of_the_check` is ignored",
            "Quoted: cites no test in backticks",
            "No file: cites no test file under crates/",
            "Gone file: `noetaxis-daemon/tests/gone.rs` is not a file under crates/",
        ]
    );
}
