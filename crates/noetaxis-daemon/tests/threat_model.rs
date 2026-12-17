//! Checks the threat model, `docs/security/threat-model.md`, against the
//! tests of the workspace, so the document cannot drift from them.
//!
//! The document cites a test by its function name in backticks, such as
//! `` `a_device_revoked_by_the_protocol_operation_loses_its_stream_and_its_requests` ``,
//! optionally after its module path (`` `module::tests::name` ``).
//! Every backticked span that is a lowercase Rust path whose last segment
//! has at least [`MIN_TEST_NAME_UNDERSCORES`] underscores is taken as a
//! cited test ([`cited_test`]); shorter names, such as the error codes and
//! fields the document also quotes, are not.
//!
//! The tests fail when a cited name is not a test function under `crates/`
//! (a `fn` with `#[test]` or `#[tokio::test]` among the attributes right
//! above it), when it is one that is `#[ignore]`d, and when one of the eight
//! threats of [`THREATS`] has no section, or a section that neither cites a
//! test nor says "not mitigated in Phase 4".

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// The threats the document covers, each the title of one `## ` section.
const THREATS: [&str; 8] = [
    "Unauthorized device access",
    "Stolen device",
    "Credential theft",
    "Replay",
    "Remote command execution",
    "Artifact leakage",
    "Resource exhaustion",
    "SQL policy bypass",
];

/// The words a section uses for what Phase 4 leaves open.
const NOT_MITIGATED: &str = "not mitigated in Phase 4";

/// How many underscores the name of a cited test has at least.
const MIN_TEST_NAME_UNDERSCORES: usize = 3;

/// The root of the repository.
fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn threat_model() -> String {
    let path = repository().join("docs/security/threat-model.md");
    fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
}

/// The text of every backticked span of `text`, in order.
fn backticked(text: &str) -> Vec<&str> {
    text.split('`').skip(1).step_by(2).collect()
}

/// The test name `span` cites, if it is one; see the module documentation.
fn cited_test(span: &str) -> Option<&str> {
    let segment_valid = |segment: &str| {
        segment.starts_with(|c: char| c.is_ascii_lowercase())
            && segment
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    };
    if !span.split("::").all(segment_valid) {
        return None;
    }
    let name = span.rsplit("::").next()?;
    (name.matches('_').count() >= MIN_TEST_NAME_UNDERSCORES).then_some(name)
}

/// Every test name `text` cites.
fn cited_tests(text: &str) -> BTreeSet<&str> {
    backticked(text)
        .into_iter()
        .filter_map(cited_test)
        .collect()
}

/// The `## ` sections of `text`, by title, each with its body up to the
/// next `## ` heading.
fn sections(text: &str) -> BTreeMap<&str, String> {
    let mut found = BTreeMap::new();
    let mut current: Option<(&str, Vec<&str>)> = None;
    for line in text.lines() {
        if let Some(title) = line.strip_prefix("## ") {
            if let Some((title, body)) = current.take() {
                found.insert(title, body.join("\n"));
            }
            current = Some((title.trim(), Vec::new()));
        } else if let Some((_, body)) = current.as_mut() {
            body.push(line);
        }
    }
    if let Some((title, body)) = current {
        found.insert(title, body.join("\n"));
    }
    found
}

/// What a test function is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TestFunction {
    /// It runs in the default run.
    Runs,
    /// It is `#[ignore]`d.
    Ignored,
}

/// The name of the function `line` declares, if it declares one.
fn declared_function(line: &str) -> Option<&str> {
    let mut rest = line.trim_start();
    for qualifier in ["pub ", "pub(crate) ", "pub(super) ", "async "] {
        rest = rest.strip_prefix(qualifier).unwrap_or(rest);
    }
    let rest = rest.strip_prefix("fn ")?;
    let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))?;
    Some(&rest[..end])
}

/// The test functions `source` defines, by name: each `fn` with a test
/// attribute among the attribute and comment lines right above it.
fn test_functions(source: &str) -> BTreeMap<String, TestFunction> {
    let lines: Vec<&str> = source.lines().collect();
    let mut found = BTreeMap::new();
    for (index, line) in lines.iter().enumerate() {
        let Some(name) = declared_function(line) else {
            continue;
        };
        let attributes: Vec<&str> = lines[..index]
            .iter()
            .rev()
            .map(|line| line.trim())
            .take_while(|line| line.starts_with("#[") || line.starts_with("//"))
            .filter(|line| line.starts_with("#["))
            .collect();
        let is_test = attributes.iter().any(|attribute| {
            attribute.starts_with("#[test]") || attribute.starts_with("#[tokio::test")
        });
        if is_test {
            let ignored = attributes
                .iter()
                .any(|attribute| attribute.starts_with("#[ignore"));
            found.insert(
                name.to_owned(),
                if ignored {
                    TestFunction::Ignored
                } else {
                    TestFunction::Runs
                },
            );
        }
    }
    found
}

/// Every `.rs` file under `dir`.
fn rust_files(dir: &Path, files: &mut Vec<PathBuf>) {
    let entries =
        fs::read_dir(dir).unwrap_or_else(|error| panic!("cannot read {}: {error}", dir.display()));
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
}

/// Every test function under `crates/`, by name.
fn workspace_tests() -> BTreeMap<String, TestFunction> {
    let mut files = Vec::new();
    rust_files(&repository().join("crates"), &mut files);
    let mut found = BTreeMap::new();
    for path in files {
        let source = fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
        found.extend(test_functions(&source));
    }
    found
}

#[test]
fn every_test_the_threat_model_cites_is_a_test_function_of_the_workspace() {
    let document = threat_model();
    let cited = cited_tests(&document);
    assert!(
        cited.len() >= THREATS.len(),
        "the threat model cites only {} tests: {cited:?}",
        cited.len()
    );
    let tests = workspace_tests();
    assert!(
        tests.contains_key("every_test_the_threat_model_cites_is_a_test_function_of_the_workspace"),
        "the scan of crates/ does not find this very test"
    );
    let problems: Vec<String> = cited
        .iter()
        .filter_map(|name| match tests.get(*name) {
            None => Some(format!("`{name}` is not a test function under crates/")),
            Some(TestFunction::Ignored) => Some(format!("`{name}` is ignored")),
            Some(TestFunction::Runs) => None,
        })
        .collect();
    assert!(
        problems.is_empty(),
        "docs/security/threat-model.md:\n{}",
        problems.join("\n")
    );
}

#[test]
fn the_threat_model_covers_each_threat_with_a_test_or_says_it_is_not_mitigated() {
    let document = threat_model();
    let found = sections(&document);
    let mut problems = Vec::new();
    for threat in THREATS {
        match found.get(threat) {
            None => problems.push(format!("no `## {threat}` section")),
            Some(body) => {
                if cited_tests(body).is_empty() && !body.contains(NOT_MITIGATED) {
                    problems.push(format!(
                        "`## {threat}` neither cites a test nor says \"{NOT_MITIGATED}\""
                    ));
                }
            }
        }
    }
    assert!(
        problems.is_empty(),
        "docs/security/threat-model.md:\n{}",
        problems.join("\n")
    );
}

#[test]
fn the_scanners_tell_cited_tests_and_test_functions_apart() {
    let text = "A `device_revoked` close, `noetaxisd device revoke`, `EXTERNAL_COMMIT_CHECK`, \
                `tests/remote.rs`, `enrollment_token_expired`, `a_revoked_device_is_refused`, \
                `local_auth::tests::only_the_same_token_verifies` and `Not::a_real_test_name`.";
    assert_eq!(
        cited_tests(text).into_iter().collect::<Vec<_>>(),
        [
            "a_revoked_device_is_refused",
            "only_the_same_token_verifies"
        ]
    );
    assert_eq!(cited_test("a_b_c"), None);
    assert_eq!(cited_test("a_b_c_d"), Some("a_b_c_d"));
    assert_eq!(cited_test("one_two_three_four()"), None);
    assert_eq!(
        cited_test("crate::x::one_two_three_four"),
        Some("one_two_three_four")
    );

    // One string per line, so the scan of this very file finds none of
    // these functions.
    let source = concat!(
        "#[test]\n",
        "fn a_plain_test_of_the_scanner() {}\n",
        "\n",
        "/// A helper.\n",
        "fn a_helper_that_is_no_test() {}\n",
        "\n",
        "#[tokio::test(flavor = \"multi_thread\")]\n",
        "// A comment between the attribute and the function.\n",
        "async fn an_async_test_of_the_scanner() {}\n",
        "\n",
        "#[test]\n",
        "#[ignore = \"needs a keyring\"]\n",
        "fn an_ignored_test_of_the_scanner() {}\n",
        "\n",
        "    #[test]\n",
        "    pub fn an_indented_test_in_a_module() {}\n",
    );
    let found = test_functions(source);
    assert_eq!(
        found.into_iter().collect::<Vec<_>>(),
        [
            ("a_plain_test_of_the_scanner".to_owned(), TestFunction::Runs),
            (
                "an_async_test_of_the_scanner".to_owned(),
                TestFunction::Runs
            ),
            (
                "an_ignored_test_of_the_scanner".to_owned(),
                TestFunction::Ignored
            ),
            (
                "an_indented_test_in_a_module".to_owned(),
                TestFunction::Runs
            ),
        ]
    );

    let document = "# Title\n\nIntro.\n\n## First\n\nCites `one_two_three_four`.\n\n## Second\n\nThis is not mitigated in Phase 4.\n";
    let found = sections(document);
    assert_eq!(
        found.keys().copied().collect::<Vec<_>>(),
        ["First", "Second"]
    );
    assert_eq!(
        cited_tests(&found["First"]).into_iter().collect::<Vec<_>>(),
        ["one_two_three_four"]
    );
    assert!(found["Second"].contains(NOT_MITIGATED));
}
