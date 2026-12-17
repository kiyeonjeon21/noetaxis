//! `noetaxisd` run as a real process: `--help` and `--version` print on stdout
//! and succeed, the help lists the commands, export and restore included,
//! and documents the state directory flag, variable and defaults, a bare
//! run prints the help and starts nothing, an unknown flag is a usage error
//! on stderr, and `state-dir` prints the state directory chosen by the flag,
//! the variable or the platform default without creating it.
//!
//! Every child gets its environment set explicitly, so the environment of
//! the test run cannot choose its state directory; every path lives under
//! `CARGO_TARGET_TMPDIR`.

mod scratch_support;

use std::fs;
use std::process::{Command, Output};

use scratch_support::Scratch;

/// A fresh directory for one test, under the target tmp dir, that no other
/// test or run uses; nothing exists inside it.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-noetaxisd", test);
    fs::create_dir(&dir).unwrap();
    dir
}

/// `noetaxisd` with `args`, without the state directory variable and with
/// `HOME` and `XDG_STATE_HOME` unset.
fn command(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_noetaxisd"));
    command
        .args(args)
        .env_remove("NOETAXIS_STATE_DIR")
        .env_remove("HOME")
        .env_remove("XDG_STATE_HOME");
    command
}

fn noetaxisd(args: &[&str]) -> Output {
    command(args).output().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// The stdout of a run that must succeed without writing to stderr.
fn succeeded(output: Output, what: &str) -> String {
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{what}: {stderr}");
    assert!(stderr.is_empty(), "{what}: {stderr}");
    text(&output.stdout)
}

fn success(args: &[&str]) -> String {
    succeeded(noetaxisd(args), &format!("{args:?}"))
}

/// Checks that `help` is the long help of `noetaxisd`.
fn assert_long_help(help: &str) {
    assert!(help.contains("Usage: noetaxisd"), "{help}");
    for command in [
        "run",
        "state-dir",
        "workspace",
        "session",
        "backup",
        "export",
        "restore",
    ] {
        assert!(
            help.lines()
                .any(|line| line.trim_start().starts_with(&format!("{command} "))),
            "{command}: {help}"
        );
    }
    for documented in [
        "--state-dir <DIR>",
        "NOETAXIS_STATE_DIR",
        "the flag wins",
        "$HOME/Library/Application Support/noetaxis on macOS",
        "$XDG_STATE_HOME/noetaxis, else $HOME/.local/state/noetaxis, on Linux",
    ] {
        assert!(help.contains(documented), "{documented}: {help}");
    }
    assert!(!help.contains("no commands yet"), "{help}");
}

#[test]
fn help_lists_the_commands_and_documents_the_state_directory_on_stdout() {
    assert_long_help(&success(&["--help"]));
}

#[test]
fn version_prints_name_and_workspace_version_on_stdout() {
    assert_eq!(success(&["--version"]), "noetaxisd 0.1.0\n");
}

#[test]
fn bare_run_prints_help_on_stdout_and_succeeds() {
    let dir = scratch("bare-run");
    let state_dir = dir.join("state");
    let stdout = succeeded(
        command(&[])
            .env("NOETAXIS_STATE_DIR", &state_dir)
            .output()
            .unwrap(),
        "bare run",
    );
    assert_long_help(&stdout);
    assert!(!state_dir.exists());
}

#[test]
fn unknown_flag_is_a_usage_error_on_stderr() {
    let output = noetaxisd(&["--no-such-flag"]);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(output.stdout.is_empty(), "{}", text(&output.stdout));
    assert!(stderr.contains("--no-such-flag"), "{stderr}");
    assert!(stderr.contains("Usage: noetaxisd"), "{stderr}");
}

#[test]
fn state_dir_prints_the_flag_without_creating_it() {
    let dir = scratch("state-dir-flag");
    let flag = dir.join("from flag");
    let stdout = success(&["--state-dir", flag.to_str().unwrap(), "state-dir"]);
    assert_eq!(stdout, format!("{}\n", flag.display()));
    // The flag is global: it also follows the command.
    let stdout = success(&["state-dir", "--state-dir", flag.to_str().unwrap()]);
    assert_eq!(stdout, format!("{}\n", flag.display()));
    assert!(!flag.exists());
}

#[test]
fn state_dir_prints_the_variable_without_the_flag() {
    let dir = scratch("state-dir-variable");
    let variable = dir.join("from variable");
    let output = command(&["state-dir"])
        .env("NOETAXIS_STATE_DIR", &variable)
        .output()
        .unwrap();
    assert_eq!(
        succeeded(output, "variable"),
        format!("{}\n", variable.display())
    );
    assert!(!variable.exists());
}

#[test]
fn state_dir_prints_the_flag_when_both_are_set() {
    let dir = scratch("state-dir-both");
    let flag = dir.join("from flag");
    let variable = dir.join("from variable");
    let output = command(&["--state-dir", flag.to_str().unwrap(), "state-dir"])
        .env("NOETAXIS_STATE_DIR", &variable)
        .output()
        .unwrap();
    assert_eq!(succeeded(output, "both"), format!("{}\n", flag.display()));
}

#[test]
fn state_dir_prints_the_platform_default_without_flag_or_variable() {
    let dir = scratch("state-dir-default");
    let home = dir.join("home");
    let xdg = dir.join("xdg-state");

    let output = command(&["state-dir"]).env("HOME", &home).output().unwrap();
    let expected = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/noetaxis")
    } else {
        home.join(".local/state/noetaxis")
    };
    assert_eq!(
        succeeded(output, "HOME only"),
        format!("{}\n", expected.display())
    );

    let output = command(&["state-dir"])
        .env("HOME", &home)
        .env("XDG_STATE_HOME", &xdg)
        .output()
        .unwrap();
    let expected = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/noetaxis")
    } else {
        xdg.join("noetaxis")
    };
    assert_eq!(
        succeeded(output, "HOME and XDG_STATE_HOME"),
        format!("{}\n", expected.display())
    );
    assert!(!home.exists());
    assert!(!xdg.exists());
}

#[test]
fn state_dir_without_any_choice_or_home_is_one_error_line() {
    let output = noetaxisd(&["state-dir"]);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(output.stdout.is_empty(), "{}", text(&output.stdout));
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(stderr.starts_with("error: "), "{stderr}");
    assert!(stderr.contains("HOME"), "{stderr}");
    assert!(stderr.contains("NOETAXIS_STATE_DIR"), "{stderr}");
}
