//! Checks the landing page, `site/index.html`, against the workspace, so the
//! page that `.github/workflows/site.yml` publishes at https://noetaxis.dev
//! cannot drift from what the code does.
//!
//! - The terminal example is run again: each `$` line of the page's terminal
//!   runs through `sh` in `fixtures/data`, with the built `noetaxis` first on
//!   `PATH`, and its stdout and stderr must be the output the page prints, up
//!   to whitespace, since the page wraps long lines.
//!   The example pipes into `jq`, which must be on `PATH`.
//! - Every phase of `ROADMAP.md` from Phase 1 is on the page, in a row whose
//!   `data-phase` names it: under "What works today" when the roadmap says
//!   it is delivered, and under "What's next" when it says it is planned.
//! - The Rust version the page asks for is `rust-version` of `Cargo.toml`.
//! - The archives the page names, `noetaxis-<target>.tar.gz`, are exactly the
//!   targets that `.github/workflows/release.yml` builds, and the page
//!   downloads them from the latest release.

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

/// The page, relative to the repository root.
const SITE: &str = "site/index.html";

/// The directory the terminal example runs in, relative to the root.
const EXAMPLE_DATA: &str = "fixtures/data";

/// How many commands the terminal example runs at least, so a parser that
/// finds none cannot pass.
const MIN_EXAMPLE_COMMANDS: usize = 4;

/// Where the archives of the latest release are downloaded from.
const DOWNLOADS: &str = "https://github.com/kiyeonjeon21/noetaxis/releases/latest/download";

/// How the name of a release archive starts and ends, around its target.
const ARCHIVE_PREFIX: &str = "noetaxis-";
const ARCHIVE_SUFFIX: &str = ".tar.gz";

/// The repository root.
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A file of the repository, by its path relative to the root.
fn read(relative: &str) -> String {
    fs::read_to_string(root().join(relative)).unwrap_or_else(|error| panic!("{relative}: {error}"))
}

/// The part of `text` after the first `start` and before the next `end`.
fn between<'a>(text: &'a str, start: &str, end: &str) -> &'a str {
    let from = text
        .find(start)
        .unwrap_or_else(|| panic!("{start:?} is not in the page"))
        + start.len();
    let length = text[from..]
        .find(end)
        .unwrap_or_else(|| panic!("{end:?} does not follow {start:?}"));
    &text[from..from + length]
}

/// The text of an HTML fragment: its tags removed and the entities the page
/// uses decoded.
fn text(html: &str) -> String {
    let mut plain = String::new();
    let mut in_tag = false;
    for character in html.chars() {
        match character {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => plain.push(character),
            _ => {}
        }
    }
    plain
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// The words of `text` joined by single spaces, so a wrapped line compares
/// equal to the line it wraps.
fn words(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The commands of the page's terminal, each with the output the page prints
/// for it.
fn terminal_example(page: &str) -> Vec<(String, String)> {
    let block = between(page, "<div class=\"term", "</pre>");
    let pre = block.find("<pre>").expect("the terminal has no <pre>") + "<pre>".len();
    let terminal = text(&block[pre..]);
    let mut example: Vec<(String, String)> = Vec::new();
    for line in terminal.lines() {
        if let Some(command) = line.strip_prefix("$ ") {
            example.push((command.to_owned(), String::new()));
        } else {
            let (_, output) = example
                .last_mut()
                .unwrap_or_else(|| panic!("output before the first command: {line:?}"));
            output.push_str(line);
            output.push('\n');
        }
    }
    example
}

#[test]
fn the_terminal_example_prints_what_the_built_binary_prints() {
    let page = read(SITE);
    let example = terminal_example(&page);
    assert!(
        example.len() >= MIN_EXAMPLE_COMMANDS,
        "the terminal example has {} commands",
        example.len()
    );
    let binary = Path::new(env!("CARGO_BIN_EXE_noetaxis"));
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut search = vec![binary.parent().unwrap().to_path_buf()];
    search.extend(std::env::split_paths(&path));
    let path = std::env::join_paths(search).unwrap();
    for (command, printed) in example {
        assert!(
            command.starts_with("noetaxis "),
            "{command:?} does not run noetaxis"
        );
        let output = Command::new("sh")
            .arg("-c")
            .arg(format!("{{ {command}\n}} 2>&1"))
            .current_dir(root().join(EXAMPLE_DATA))
            .env("PATH", &path)
            .output()
            .unwrap();
        let actual = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            words(&printed),
            words(&actual),
            "the page's output of {command:?} is not what it prints"
        );
    }
}

/// Whether a phase of the roadmap is delivered or planned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Delivered,
    Planned,
}

/// Each phase of the roadmap's phase table, from Phase 1, with its status.
fn roadmap_phases() -> Vec<(u32, Status)> {
    let roadmap = read("ROADMAP.md");
    let table = between(
        &roadmap,
        "| Phase | Goal | Status |\n|---|---|---|\n",
        "\n\n",
    );
    let phases: Vec<(u32, Status)> = table
        .lines()
        .map(|row| {
            let cells: Vec<&str> = row.split('|').map(str::trim).collect();
            let phase: u32 = cells[1]
                .parse()
                .unwrap_or_else(|_| panic!("{row:?} names no phase"));
            let status = if cells[3].starts_with("Delivered") {
                Status::Delivered
            } else if cells[3].starts_with("Planned") {
                Status::Planned
            } else {
                panic!(
                    "phase {phase} is neither delivered nor planned: {:?}",
                    cells[3]
                );
            };
            (phase, status)
        })
        .filter(|(phase, _)| *phase >= 1)
        .collect();
    assert!(
        phases.len() >= 9,
        "the roadmap lists {} phases",
        phases.len()
    );
    phases
}

/// The phases the rows of one section of the page name in `data-phase`.
fn section_phases(page: &str, id: &str) -> BTreeSet<u32> {
    let section = between(page, &format!("<section id=\"{id}\""), "</section>");
    section
        .split("data-phase=\"")
        .skip(1)
        .flat_map(|rest| {
            let names = &rest[..rest.find('"').unwrap()];
            names
                .split_whitespace()
                .map(|phase| phase.parse::<u32>().unwrap())
                .collect::<Vec<_>>()
        })
        .collect()
}

#[test]
fn every_phase_of_the_roadmap_is_on_the_page_under_its_status() {
    let page = read(SITE);
    let today = section_phases(&page, "today");
    let next = section_phases(&page, "next");
    assert_eq!(
        page.matches("data-phase=\"").count(),
        page.matches("<div class=\"row\" data-phase=\"").count(),
        "a data-phase outside a row"
    );
    for (phase, status) in roadmap_phases() {
        let (shown, other, section) = match status {
            Status::Delivered => (&today, &next, "What works today"),
            Status::Planned => (&next, &today, "What's next"),
        };
        assert!(
            shown.contains(&phase),
            "phase {phase} is {status:?} in ROADMAP.md but no row of {section} names it"
        );
        assert!(
            !other.contains(&phase),
            "phase {phase} is {status:?} in ROADMAP.md but is also on the page under the other status"
        );
    }
}

/// The value of `key` in the `[workspace.package]` table of `Cargo.toml`.
fn workspace_package(key: &str) -> String {
    let manifest = read("Cargo.toml");
    let package = between(&manifest, "[workspace.package]\n", "\n[");
    package
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once('=')?;
            (name.trim() == key).then(|| value.trim().trim_matches('"').to_owned())
        })
        .unwrap_or_else(|| panic!("no {key} in [workspace.package]"))
}

#[test]
fn the_page_asks_for_the_rust_version_the_workspace_requires() {
    let page = read(SITE);
    assert_eq!(
        between(&page, "data-fact=\"rust-version\">", "<"),
        workspace_package("rust-version")
    );
}

/// The targets of the archives the page names, `noetaxis-<target>.tar.gz`.
fn archive_targets(page: &str) -> BTreeSet<&str> {
    page.split(ARCHIVE_PREFIX)
        .skip(1)
        .filter_map(|rest| {
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
                .unwrap_or(rest.len());
            rest[end..]
                .starts_with(ARCHIVE_SUFFIX)
                .then(|| &rest[..end])
        })
        .collect()
}

#[test]
fn the_page_links_an_archive_for_exactly_the_targets_a_release_builds() {
    let page = read(SITE);
    assert!(
        page.contains(DOWNLOADS),
        "the page does not download from {DOWNLOADS}"
    );
    let workflow = read(".github/workflows/release.yml");
    let built: BTreeSet<&str> = workflow
        .lines()
        .filter_map(|line| line.trim().strip_prefix("- target: "))
        .collect();
    assert!(!built.is_empty(), "release.yml builds no target");
    assert_eq!(archive_targets(&page), built);
}

#[test]
fn an_archive_name_is_found_only_with_its_suffix() {
    let page = "noetaxis-x86_64-unknown-linux-gnu.tar.gz noetaxis-aarch64-apple-darwin/noetaxis \
                \"$url/noetaxis-aarch64-apple-darwin.tar.gz\"";
    assert_eq!(
        archive_targets(page),
        BTreeSet::from(["x86_64-unknown-linux-gnu", "aarch64-apple-darwin"])
    );
}
