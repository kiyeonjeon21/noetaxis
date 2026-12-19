//! Checks the threat model, `docs/security/threat-model.md`, against the
//! tests of the workspace, so the document cannot drift from them.
//!
//! The document cites a test by its function name in backticks, such as
//! `` `a_device_revoked_by_the_protocol_operation_loses_its_stream_and_its_requests` ``,
//! optionally after its module path (`` `module::tests::name` ``).
//! Every backticked span that is a lowercase Rust path whose last segment
//! has at least [`doc_support::MIN_TEST_NAME_UNDERSCORES`] underscores is
//! taken as a cited test ([`cited_test`]); shorter names, such as the error
//! codes and fields the document also quotes, are not.
//! The scanners are those of `doc_support`, shared with the check of the
//! capability matrix.
//!
//! The tests fail when a cited name is not a test function under `crates/`
//! (a `fn` with `#[test]` or `#[tokio::test]` among the attributes right
//! above it), when it is one that is `#[ignore]`d, and when a threat has no
//! section or a section that neither cites a test nor states what is left
//! open: one of the eight threats of remote access, [`THREATS`], with the
//! words of Phase 4 or of Phase 5 ([`NOT_MITIGATED_IN_PHASE_4`],
//! [`NOT_MITIGATED_IN_PHASE_5`]), or one of the three Agent block threats,
//! [`AGENT_BLOCK_THREATS`], or of [`PHASE_5_THREATS`], with the words of
//! Phase 5.
//! Each of the three threats [`PHASE_5_THREATS`] names, remote command
//! execution, prompt injection and data exfiltration through agent tools,
//! must both cite a test and say "not mitigated in Phase 5" for what Phase 5
//! leaves open.

mod doc_support;

use std::collections::BTreeMap;

use doc_support::{TestFunction, cited_test, cited_tests, test_functions, workspace_tests};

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

/// The threats the Claude Code adapter milestone of Phase 5 adds, each the
/// title of one `## ` section (ADR 0041).
const AGENT_BLOCK_THREATS: [&str; 3] = [
    "Agent execution",
    "Prompt injection through tool results",
    "Device messages as execution reach",
];

/// The threats whose sections state the end of Phase 5, each the title of
/// one `## ` section that must cite a test and say
/// [`NOT_MITIGATED_IN_PHASE_5`]; remote command execution is also one of
/// [`THREATS`].
const PHASE_5_THREATS: [&str; 3] = [
    "Remote command execution",
    "Prompt injection",
    "Data exfiltration through agent tools",
];

/// The words a section uses for what Phase 4 leaves open.
const NOT_MITIGATED_IN_PHASE_4: &str = "not mitigated in Phase 4";

/// The words a section uses for what Phase 5 leaves open.
const NOT_MITIGATED_IN_PHASE_5: &str = "not mitigated in Phase 5";

fn threat_model() -> String {
    doc_support::read("docs/security/threat-model.md")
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

/// Whether `body` says one of `words`, as written: the words are lowercase,
/// as the document writes them within a sentence.
fn says_one_of(body: &str, words: &[&str]) -> bool {
    words.iter().any(|said| body.contains(said))
}

#[test]
fn the_threat_model_covers_each_threat_with_a_test_or_says_it_is_not_mitigated() {
    let document = threat_model();
    let found = sections(&document);
    let mut problems = Vec::new();
    let required = THREATS
        .into_iter()
        .map(|threat| {
            (
                threat,
                &[NOT_MITIGATED_IN_PHASE_4, NOT_MITIGATED_IN_PHASE_5][..],
            )
        })
        .chain(
            AGENT_BLOCK_THREATS
                .into_iter()
                .chain(PHASE_5_THREATS)
                .map(|threat| (threat, &[NOT_MITIGATED_IN_PHASE_5][..])),
        );
    for (threat, words) in required {
        match found.get(threat) {
            None => problems.push(format!("no `## {threat}` section")),
            Some(body) => {
                if cited_tests(body).is_empty() && !says_one_of(body, words) {
                    problems.push(format!(
                        "`## {threat}` neither cites a test nor says one of {words:?}"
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
fn each_phase_5_threat_cites_a_test_and_says_what_phase_5_leaves_open() {
    let document = threat_model();
    let found = sections(&document);
    let mut problems = Vec::new();
    for threat in PHASE_5_THREATS {
        let Some(body) = found.get(threat) else {
            problems.push(format!("no `## {threat}` section"));
            continue;
        };
        if cited_tests(body).is_empty() {
            problems.push(format!("`## {threat}` cites no test"));
        }
        if !says_one_of(body, &[NOT_MITIGATED_IN_PHASE_5]) {
            problems.push(format!(
                "`## {threat}` does not say \"{NOT_MITIGATED_IN_PHASE_5}\""
            ));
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

    let document = "# Title\n\nIntro.\n\n## First\n\nCites `one_two_three_four`.\n\n\
                    ### A subsection\n\nStill the first.\n\n## Second\n\n\
                    This is not mitigated in Phase 4.\n\n## Third\n\n\
                    Residual risks not mitigated in Phase 5:\n\n## Fourth\n\n\
                    Not mitigated in Phase 5, as a heading.\n";
    let found = sections(document);
    assert_eq!(
        found.keys().copied().collect::<Vec<_>>(),
        ["First", "Fourth", "Second", "Third"]
    );
    assert_eq!(
        cited_tests(&found["First"]).into_iter().collect::<Vec<_>>(),
        ["one_two_three_four"]
    );
    assert!(found["First"].contains("Still the first."));
    let either = [NOT_MITIGATED_IN_PHASE_4, NOT_MITIGATED_IN_PHASE_5];
    assert!(says_one_of(&found["Second"], &either));
    assert!(!says_one_of(&found["Second"], &[NOT_MITIGATED_IN_PHASE_5]));
    assert!(says_one_of(&found["Third"], &[NOT_MITIGATED_IN_PHASE_5]));
    assert!(!says_one_of(&found["Third"], &[NOT_MITIGATED_IN_PHASE_4]));
    // The words count as written, in lowercase within a sentence.
    assert!(!says_one_of(&found["Fourth"], &either));
    assert!(!says_one_of(&found["First"], &either));
}
