//! Checks what `.github/workflows/release.yml` relies on, so that the version
//! in `Cargo.toml` can always be released:
//!
//! - `docs/releases/` has notes for the workspace version, which the GitHub
//!   release publishes, and for no newer one;
//! - the notes hold no relative link, since they are read from three places,
//!   their own file, `CHANGELOG.md` and the GitHub release;
//! - `CHANGELOG.md` is what `scripts/changelog.sh` generates from the notes;
//! - the command the workflow reads the version with gives the workspace
//!   version.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

/// The version of the workspace, which every crate inherits.
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Where the notes of each release are, as `<version>.md`.
const NOTES: &str = "docs/releases";

/// The repository root.
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The standard output of a program that must succeed in the root.
fn stdout(program: &str, arguments: &[&str]) -> String {
    let output = Command::new(program)
        .args(arguments)
        .current_dir(root())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{program} {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

/// The three numbers of a version, which order it.
fn numbers(version: &str) -> [u64; 3] {
    let parsed: Option<Vec<u64>> = version.split('.').map(|part| part.parse().ok()).collect();
    parsed
        .and_then(|numbers| numbers.try_into().ok())
        .unwrap_or_else(|| panic!("{version:?} is not three numbers"))
}

/// The versions that have notes.
fn versions() -> Vec<String> {
    fs::read_dir(root().join(NOTES))
        .unwrap()
        .map(|entry| {
            let name = entry.unwrap().file_name().into_string().unwrap();
            name.strip_suffix(".md")
                .unwrap_or_else(|| panic!("{NOTES}/{name} is not <version>.md"))
                .to_owned()
        })
        .collect()
}

#[test]
fn the_newest_release_notes_are_those_of_the_workspace_version() {
    let newest = versions()
        .into_iter()
        .max_by_key(|version| numbers(version));
    assert_eq!(newest.as_deref(), Some(VERSION));
}

#[test]
fn every_release_note_has_text_and_no_relative_link() {
    for version in versions() {
        let notes = fs::read_to_string(root().join(NOTES).join(format!("{version}.md"))).unwrap();
        assert!(!notes.trim().is_empty(), "{version} has empty notes");
        for target in notes.split("](").skip(1) {
            assert!(
                target.starts_with("https://"),
                "{version} has a relative link: {target:.60}"
            );
        }
    }
}

#[test]
fn the_changelog_is_generated_from_the_release_notes() {
    let committed = fs::read_to_string(root().join("CHANGELOG.md")).unwrap();
    assert!(
        committed == stdout("bash", &["scripts/changelog.sh"]),
        "CHANGELOG.md is not generated from {NOTES}: \
         run `bash scripts/changelog.sh > CHANGELOG.md`"
    );
}

#[test]
fn the_release_workflow_reads_the_workspace_version() {
    let workflow = fs::read_to_string(root().join(".github/workflows/release.yml")).unwrap();
    let read_version = workflow
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("version=$("))
        .expect("release.yml does not read the version");
    let script = format!("{read_version}\nprintf '%s' \"$version\"");
    assert_eq!(stdout("sh", &["-c", &script]), VERSION);
}
