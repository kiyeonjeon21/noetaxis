//! Checks what `.github/workflows/release.yml` relies on, so that the version
//! in `Cargo.toml` can always be released:
//!
//! - `CHANGELOG.md` has notes for the workspace version, as
//!   `scripts/release-notes.sh` prints them for the GitHub release, and its
//!   newest section is that version;
//! - the script refuses a version without notes;
//! - the command the workflow reads the version with gives the workspace
//!   version.

use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
};

/// The version of the workspace, which every crate inherits.
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The repository root.
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Runs a shell command in the repository root.
fn shell(program: &str, script: &str, arguments: &[&str]) -> Output {
    Command::new(program)
        .arg("-c")
        .arg(script)
        .arg(program)
        .args(arguments)
        .current_dir(root())
        .output()
        .unwrap()
}

/// Prints the release notes of one version.
fn release_notes(version: &str) -> Output {
    shell("bash", "bash scripts/release-notes.sh \"$1\"", &[version])
}

#[test]
fn the_changelog_has_notes_for_the_workspace_version() {
    let output = release_notes(VERSION);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let notes = String::from_utf8(output.stdout).unwrap();
    assert!(!notes.trim().is_empty());
    assert!(!notes.starts_with('\n'), "{notes:?}");
    assert!(
        !notes.contains("\n## "),
        "the notes run into the next section: {notes:?}"
    );
}

#[test]
fn the_newest_changelog_section_is_the_workspace_version() {
    let changelog = std::fs::read_to_string(root().join("CHANGELOG.md")).unwrap();
    let newest = changelog
        .lines()
        .find(|line| line.starts_with("## "))
        .expect("CHANGELOG.md has no section");
    let heading = format!("## {VERSION}");
    assert!(
        newest == heading || newest.starts_with(&format!("{heading} ")),
        "the newest section is {newest:?}, not {heading:?}"
    );
}

#[test]
fn a_version_without_notes_is_refused() {
    let output = release_notes("0.0.0-no-such-release");
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no notes"));
}

#[test]
fn the_release_workflow_reads_the_workspace_version() {
    let workflow = std::fs::read_to_string(root().join(".github/workflows/release.yml")).unwrap();
    let read_version = workflow
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("version=$("))
        .expect("release.yml does not read the version");
    let output = shell(
        "sh",
        &format!("{read_version}\nprintf '%s' \"$version\""),
        &[],
    );
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap(), VERSION);
}
