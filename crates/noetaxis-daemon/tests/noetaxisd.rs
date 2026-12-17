//! `noetaxisd` run as a real process: `--help` and `--version` print on stdout
//! and succeed, a bare run prints the help and starts nothing, and an unknown
//! flag is a usage error on stderr.

use std::process::{Command, Output};

fn noetaxisd(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_noetaxisd"))
        .args(args)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// The stdout of a run that must succeed without writing to stderr.
fn success(args: &[&str]) -> String {
    let output = noetaxisd(args);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{args:?}: {stderr}");
    assert!(stderr.is_empty(), "{args:?}: {stderr}");
    text(&output.stdout)
}

#[test]
fn help_prints_usage_naming_noetaxisd_on_stdout() {
    let stdout = success(&["--help"]);
    assert!(stdout.contains("Usage: noetaxisd"), "{stdout}");
    assert!(stdout.contains("no commands yet"), "{stdout}");
}

#[test]
fn version_prints_name_and_workspace_version_on_stdout() {
    assert_eq!(success(&["--version"]), "noetaxisd 0.1.0\n");
}

#[test]
fn bare_run_prints_help_on_stdout_and_succeeds() {
    let stdout = success(&[]);
    assert!(stdout.contains("Usage: noetaxisd"), "{stdout}");
    assert!(stdout.contains("no commands yet"), "{stdout}");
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
