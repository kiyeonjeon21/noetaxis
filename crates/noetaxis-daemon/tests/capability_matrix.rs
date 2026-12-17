//! Checks the Phase 4 rows of the capability matrix,
//! `docs/capability-matrix.md`, against the tests of the workspace, so the
//! matrix cannot drift from them, as `threat_model.rs` does for the threat
//! model.
//!
//! A Phase 4 row is a table row, a line that starts with `|`, whose text
//! holds [`PHASE_4`].
//! Each must cite at least one test, a backticked lowercase Rust path whose
//! last segment has at least [`doc_support::MIN_TEST_NAME_UNDERSCORES`]
//! underscores ([`doc_support::cited_test`]), and at least one test file, a
//! backticked path that starts with [`CRATE_PREFIX`] and ends with `.rs`,
//! relative to `crates/`.
//! A row names a test that carries the `ignore` attribute on purpose, such as
//! the macOS Keychain test, in double quotes, which the check does not take as
//! a citation.
//!
//! The test fails when a Phase 4 row cites no test or no test file, when a
//! test it cites is not a test function under `crates/` or carries the
//! `ignore` attribute, when a file it cites does not exist under `crates/`,
//! and when the matrix has fewer than [`MIN_PHASE_4_ROWS`] Phase 4 rows, so a
//! filter that matches nothing cannot pass.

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

/// How a backticked test file starts: the directory of a crate under
/// `crates/`.
const CRATE_PREFIX: &str = "noetaxis-";

/// The Phase 4 rows of `document`.
fn phase_4_rows(document: &str) -> Vec<&str> {
    document
        .lines()
        .filter(|line| line.starts_with('|') && line.contains(PHASE_4))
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

/// What is wrong with the Phase 4 rows of `document`, given the test
/// functions of the workspace and whether a path under `crates/` exists.
fn problems(
    document: &str,
    tests: &BTreeMap<String, TestFunction>,
    file_exists: impl Fn(&str) -> bool,
) -> Vec<String> {
    let mut found = Vec::new();
    for row in phase_4_rows(document) {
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

#[test]
fn every_test_cited_by_a_phase_4_row_of_the_capability_matrix_exists() {
    let document = doc_support::read(MATRIX);
    let rows = phase_4_rows(&document).len();
    assert!(
        rows >= MIN_PHASE_4_ROWS,
        "{MATRIX} has only {rows} rows holding \"{PHASE_4}\", fewer than {MIN_PHASE_4_ROWS}"
    );
    let tests = workspace_tests();
    assert!(
        tests.contains_key("every_test_cited_by_a_phase_4_row_of_the_capability_matrix_exists"),
        "the scan of crates/ does not find this very test"
    );
    let crates = doc_support::repository().join("crates");
    let found = problems(&document, &tests, |file| crates.join(file).is_file());
    assert!(found.is_empty(), "{MATRIX}:\n{}", found.join("\n"));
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
    assert_eq!(phase_4_rows(document).len(), 6);
    assert_eq!(
        problems(document, &tests, file_exists),
        [
            "Missing: `a_name_nobody_declares` is not a test function under crates/",
            "Ignored: `an_ignored_test_of_the_check` is ignored",
            "Quoted: cites no test in backticks",
            "No file: cites no test file under crates/",
            "Gone file: `noetaxis-daemon/tests/gone.rs` is not a file under crates/",
        ]
    );
}
