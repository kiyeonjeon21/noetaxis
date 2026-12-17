//! What the checks of a document against the tests of the workspace share:
//! the repository root, the citations of tests a document makes and the test
//! functions under `crates/`.
//!
//! A document cites a test by its function name in backticks, such as
//! `` `a_device_revoked_by_the_protocol_operation_loses_its_stream_and_its_requests` ``,
//! optionally after its module path (`` `module::tests::name` ``).
//! Every backticked span that is a lowercase Rust path whose last segment
//! has at least [`MIN_TEST_NAME_UNDERSCORES`] underscores is taken as a
//! cited test ([`cited_test`]); shorter names, such as the error codes and
//! fields a document also quotes, are not.
//!
//! A test function is a `fn` with `#[test]` or `#[tokio::test]` among the
//! attribute and comment lines right above it ([`test_functions`]), and
//! [`workspace_tests`] finds every one under `crates/`, each marked as
//! running or marked with the `ignore` attribute.
//!
//! Every test binary that includes this module uses all of it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// How many underscores the name of a cited test has at least.
pub const MIN_TEST_NAME_UNDERSCORES: usize = 3;

/// The root of the repository.
pub fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The text of the file at `relative`, a path from the repository root.
pub fn read(relative: &str) -> String {
    let path = repository().join(relative);
    fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
}

/// The text of every backticked span of `text`, in order.
pub fn backticked(text: &str) -> Vec<&str> {
    text.split('`').skip(1).step_by(2).collect()
}

/// The test name `span` cites, if it is one; see the module documentation.
pub fn cited_test(span: &str) -> Option<&str> {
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
pub fn cited_tests(text: &str) -> BTreeSet<&str> {
    backticked(text)
        .into_iter()
        .filter_map(cited_test)
        .collect()
}

/// What a test function is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestFunction {
    /// It runs in the default run.
    Runs,
    /// It carries the `ignore` attribute.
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
pub fn test_functions(source: &str) -> BTreeMap<String, TestFunction> {
    let lines: Vec<&str> = source.lines().collect();
    let mut found = BTreeMap::new();
    for (index, line) in lines.iter().enumerate() {
        let Some(name) = declared_function(line) else {
            continue;
        };
        // The text of each attribute right above the `fn`, after its `#[`.
        let attributes: Vec<&str> = lines[..index]
            .iter()
            .rev()
            .map(|line| line.trim())
            .take_while(|line| line.starts_with("#[") || line.starts_with("//"))
            .filter_map(|line| line.strip_prefix("#["))
            .collect();
        let is_test = attributes.iter().any(|attribute| {
            attribute.starts_with("test]") || attribute.starts_with("tokio::test")
        });
        if is_test {
            let ignored = attributes
                .iter()
                .any(|attribute| attribute.starts_with("ignore"));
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
pub fn workspace_tests() -> BTreeMap<String, TestFunction> {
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
