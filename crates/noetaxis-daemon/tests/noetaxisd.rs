//! `noetaxisd` run as a real process: `--help` and `--version` print on stdout
//! and succeed, the help lists the commands, export and restore included,
//! and documents the state directory flag, variable and defaults, a bare
//! run prints the help and starts nothing, an unknown flag is a usage error
//! on stderr, `state-dir` prints the state directory chosen by the flag,
//! the variable or the platform default without creating it, and
//! `workspace policy` shows, sets and resets the query policy of a
//! workspace, printing the policy in effect, and refuses a bad policy, ID
//! or flag set with one error, and `workspace approvals` does the same for
//! the approval settings, the timeout and the Claude Code allow list, and
//! documents both in its help.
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
    assert_eq!(
        success(&["--version"]),
        format!("noetaxisd {}\n", env!("CARGO_PKG_VERSION"))
    );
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

/// The one `error:` line of `noetaxisd <args>`, which must fail with exit
/// status 1 and print nothing on stdout.
fn failure(args: &[&str]) -> String {
    let output = noetaxisd(args);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
    assert!(output.stdout.is_empty(), "{}", text(&output.stdout));
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(stderr.starts_with("error: "), "{stderr}");
    stderr.trim_end().to_owned()
}

#[test]
fn workspace_policy_shows_sets_and_resets_the_policy_and_refuses_a_bad_one() {
    let dir = scratch("workspace-policy");
    let state_dir = dir.join("state");
    let state_dir = state_dir.to_str().unwrap();
    let created = success(&["--state-dir", state_dir, "workspace", "create", "Alpha"]);
    let workspace = created
        .strip_prefix("ok ")
        .and_then(|rest| rest.split_once(' '))
        .map(|(id, _)| id.to_owned())
        .unwrap_or_else(|| panic!("not a commit: {created}"));
    let policy = |args: &[&str]| -> Vec<String> {
        ["--state-dir", state_dir, "workspace", "policy"]
            .iter()
            .chain(args)
            .map(|arg| (*arg).to_owned())
            .collect()
    };
    let line = |origin: &str, limits: &str, sources: &str| {
        format!("policy {workspace} origin={origin} {limits} sources={sources}\n")
    };
    let defaults = "max_rows=10000 max_result_bytes=16777216 statement_timeout_ms=30000";

    let help = success(&["workspace", "--help"]);
    assert!(
        help.lines()
            .any(|line| line.trim_start().starts_with("policy ")),
        "{help}"
    );
    let show = policy(&["show", &workspace]);
    let show: Vec<&str> = show.iter().map(String::as_str).collect();
    assert_eq!(success(&show), line("default", defaults, "all"));

    // A set changes the limits it names and keeps the others.
    let set = policy(&[
        "set",
        &workspace,
        "--max-rows",
        "3",
        "--statement-timeout-ms",
        "250",
    ]);
    let set: Vec<&str> = set.iter().map(String::as_str).collect();
    let limited = "max_rows=3 max_result_bytes=16777216 statement_timeout_ms=250";
    assert_eq!(success(&set), line("workspace", limited, "all"));
    let bytes = policy(&["set", &workspace, "--max-result-bytes", "65536"]);
    let bytes: Vec<&str> = bytes.iter().map(String::as_str).collect();
    let narrowed = "max_rows=3 max_result_bytes=65536 statement_timeout_ms=250";
    assert_eq!(success(&bytes), line("workspace", narrowed, "all"));
    assert_eq!(success(&show), line("workspace", narrowed, "all"));

    // A refused set changes nothing.
    let unknown_workspace = "ws_01jfz8m7r1n5c2h3k4p5q6r7s8";
    let unknown_source = "src_01jfz8m7r1n5c2h3k4p5q6r7sb";
    for (args, expected) in [
        (
            vec!["set", workspace.as_str(), "--max-result-bytes", "65535"],
            "error: the max_result_bytes of a query policy is from 65536 to \
             9223372036854775807, not 65535",
        ),
        (
            vec![
                "set",
                workspace.as_str(),
                "--max-rows",
                "9223372036854775808",
            ],
            "error: the max_rows of a query policy is from 1 to 9223372036854775807, \
             not 9223372036854775808",
        ),
        (
            vec![
                "set",
                workspace.as_str(),
                "--statement-timeout-ms",
                "86400001",
            ],
            "error: the statement_timeout_ms of a query policy is from 1 to 86400000, \
             not 86400001",
        ),
        (
            vec!["set", workspace.as_str(), "--allow-source", unknown_source],
            "error: no source has the ID src_01jfz8m7r1n5c2h3k4p5q6r7sb",
        ),
        (
            vec!["set", unknown_workspace, "--max-rows", "3"],
            "error: no workspace has the ID ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
        ),
        (
            vec!["show", unknown_workspace],
            "error: no workspace has the ID ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
        ),
        (
            vec!["reset", unknown_workspace],
            "error: no workspace has the ID ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
        ),
    ] {
        let args = policy(&args);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        assert_eq!(failure(&args), expected, "{args:?}");
    }
    for (args, expected) in [
        (vec!["show", "not-an-id"], "is not a workspace ID"),
        (
            vec!["set", workspace.as_str(), "--allow-source", "src_nope"],
            "is not a source ID",
        ),
    ] {
        let args = policy(&args);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let error = failure(&args);
        assert!(error.contains(expected), "{args:?}: {error}");
    }
    // A set without a change, with a limit of zero or with both kinds of
    // sources is a usage error.
    for (args, expected) in [
        (
            vec!["set", workspace.as_str()],
            "the following required arguments were not provided",
        ),
        (
            vec!["set", workspace.as_str(), "--max-rows", "0"],
            "invalid value '0' for '--max-rows <N>'",
        ),
        (
            vec![
                "set",
                workspace.as_str(),
                "--allow-source",
                unknown_source,
                "--allow-all-sources",
            ],
            "cannot be used with '--allow-all-sources'",
        ),
    ] {
        let args = policy(&args);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let output = noetaxisd(&args);
        let stderr = text(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(output.stdout.is_empty(), "{}", text(&output.stdout));
        assert!(stderr.starts_with("error: "), "{stderr}");
        assert!(stderr.contains(expected), "{stderr}");
    }
    assert_eq!(success(&show), line("workspace", narrowed, "all"));

    // A reset brings the defaults back, and a second one changes nothing.
    let reset = policy(&["reset", &workspace]);
    let reset: Vec<&str> = reset.iter().map(String::as_str).collect();
    assert_eq!(success(&reset), line("default", defaults, "all"));
    assert_eq!(success(&reset), line("default", defaults, "all"));
    assert_eq!(success(&show), line("default", defaults, "all"));
}

#[test]
fn workspace_approvals_shows_sets_and_resets_the_settings_and_refuses_a_bad_one() {
    let dir = scratch("workspace-approvals");
    let state_dir = dir.join("state");
    let state_dir = state_dir.to_str().unwrap();
    let created = success(&["--state-dir", state_dir, "workspace", "create", "Alpha"]);
    let workspace = created
        .strip_prefix("ok ")
        .and_then(|rest| rest.split_once(' '))
        .map(|(id, _)| id.to_owned())
        .unwrap_or_else(|| panic!("not a commit: {created}"));
    let approvals = |args: &[&str]| -> Vec<String> {
        ["--state-dir", state_dir, "workspace", "approvals"]
            .iter()
            .chain(args)
            .map(|arg| (*arg).to_owned())
            .collect()
    };
    let run = |args: &[&str]| -> String {
        let args = approvals(args);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        success(&args)
    };
    let line = |origin: &str, timeout_ms: u64, tools: &str| {
        format!(
            "approvals {workspace} origin={origin} timeout_ms={timeout_ms} \
             claude_code_tools={tools}\n"
        )
    };

    // The help documents both settings, their defaults and that no request
    // of the protocol changes them.
    let group = success(&["workspace", "--help"]);
    assert!(
        group
            .lines()
            .any(|line| line.trim_start().starts_with("approvals ")),
        "{group}"
    );
    let help = success(&["workspace", "approvals", "--help"]);
    for documented in [
        "timeout_ms",
        "Claude Code allow list",
        "a timeout never approves",
        "300000 ms",
        "no request of the session protocol changes the settings",
        "approvals <WORKSPACE_ID> origin=<default|workspace> timeout_ms=<N> \
         claude_code_tools=<none|NAME,...>",
    ] {
        assert!(help.contains(documented), "{documented}: {help}");
    }
    let set_help = success(&["workspace", "approvals", "set", "--help"]);
    for documented in [
        "--timeout-ms <N>",
        "--allow-tool <NAME>",
        "--no-allowed-tools",
        "86400000",
    ] {
        assert!(set_help.contains(documented), "{documented}: {set_help}");
    }

    assert_eq!(run(&["show", &workspace]), line("default", 300_000, "none"));

    // A set changes the setting it names and keeps the other.
    assert_eq!(
        run(&["set", &workspace, "--timeout-ms", "250"]),
        line("workspace", 250, "none")
    );
    assert_eq!(
        run(&[
            "set",
            &workspace,
            "--allow-tool",
            "Read",
            "--allow-tool",
            "mcp__github__create_issue",
            "--allow-tool",
            "Read",
        ]),
        line("workspace", 250, "Read,mcp__github__create_issue")
    );
    assert_eq!(
        run(&["show", &workspace]),
        line("workspace", 250, "Read,mcp__github__create_issue")
    );
    // A new list replaces the old one.
    assert_eq!(
        run(&["set", &workspace, "--allow-tool", "Grep"]),
        line("workspace", 250, "Grep")
    );

    // A refused set changes nothing.
    let unknown_workspace = "ws_01jfz8m7r1n5c2h3k4p5q6r7s8";
    let long_name = "a".repeat(129);
    for (args, expected) in [
        (
            vec!["set", workspace.as_str(), "--timeout-ms", "99"],
            "error: the timeout_ms of an approval policy is from 100 to 86400000, not 99"
                .to_owned(),
        ),
        (
            vec!["set", workspace.as_str(), "--timeout-ms", "0"],
            "error: the timeout_ms of an approval policy is from 100 to 86400000, not 0".to_owned(),
        ),
        (
            vec!["set", workspace.as_str(), "--timeout-ms", "86400001"],
            "error: the timeout_ms of an approval policy is from 100 to 86400000, not 86400001"
                .to_owned(),
        ),
        (
            vec!["set", workspace.as_str(), "--allow-tool", "Bash(git:*)"],
            "error: `Bash(git:*)` is not a Claude Code tool name: a tool name is 1 to 128 \
             ASCII letters, digits, `_`, `-` and `.`"
                .to_owned(),
        ),
        (
            vec!["set", workspace.as_str(), "--allow-tool", ""],
            "error: `` is not a Claude Code tool name: a tool name is 1 to 128 ASCII \
             letters, digits, `_`, `-` and `.`"
                .to_owned(),
        ),
        (
            vec!["set", workspace.as_str(), "--allow-tool", &long_name],
            format!(
                "error: `{long_name}` is not a Claude Code tool name: a tool name is 1 to \
                 128 ASCII letters, digits, `_`, `-` and `.`"
            ),
        ),
        (
            vec!["set", unknown_workspace, "--timeout-ms", "250"],
            "error: no workspace has the ID ws_01jfz8m7r1n5c2h3k4p5q6r7s8".to_owned(),
        ),
        (
            vec!["show", unknown_workspace],
            "error: no workspace has the ID ws_01jfz8m7r1n5c2h3k4p5q6r7s8".to_owned(),
        ),
        (
            vec!["reset", unknown_workspace],
            "error: no workspace has the ID ws_01jfz8m7r1n5c2h3k4p5q6r7s8".to_owned(),
        ),
    ] {
        let args = approvals(&args);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        assert_eq!(failure(&args), expected, "{args:?}");
    }
    let too_many: Vec<String> = (0..65).map(|n| format!("tool{n}")).collect();
    let mut args = vec!["set".to_owned(), workspace.clone()];
    for tool in &too_many {
        args.push("--allow-tool".to_owned());
        args.push(tool.clone());
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let error = failure(
        &approvals(&args)
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    );
    assert_eq!(
        error,
        "error: the Claude Code allow list of an approval policy names at most 64 tools, \
         not 65"
    );
    let error = failure(
        &approvals(&["show", "not-an-id"])
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    );
    assert!(error.contains("is not a workspace ID"), "{error}");
    // A set without a change, with a timeout that is not a number or with
    // both a list and no list is a usage error.
    for (args, expected) in [
        (
            vec!["set", workspace.as_str()],
            "the following required arguments were not provided",
        ),
        (
            vec!["set", workspace.as_str(), "--timeout-ms", "-1"],
            "--timeout-ms <N>",
        ),
        (
            vec![
                "set",
                workspace.as_str(),
                "--allow-tool",
                "Read",
                "--no-allowed-tools",
            ],
            "cannot be used with '--no-allowed-tools'",
        ),
    ] {
        let args = approvals(&args);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let output = noetaxisd(&args);
        let stderr = text(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(output.stdout.is_empty(), "{}", text(&output.stdout));
        assert!(stderr.starts_with("error: "), "{stderr}");
        assert!(stderr.contains(expected), "{stderr}");
    }
    assert_eq!(run(&["show", &workspace]), line("workspace", 250, "Grep"));

    // No allowed tools empties the list and keeps the timeout.
    assert_eq!(
        run(&["set", &workspace, "--no-allowed-tools"]),
        line("workspace", 250, "none")
    );
    // The query policy is a setting of its own, left as it was.
    let policy = success(&[
        "--state-dir",
        state_dir,
        "workspace",
        "policy",
        "show",
        &workspace,
    ]);
    assert!(policy.contains(" origin=default "), "{policy}");

    // A reset brings the defaults back, and a second one changes nothing.
    assert_eq!(
        run(&["reset", &workspace]),
        line("default", 300_000, "none")
    );
    assert_eq!(
        run(&["reset", &workspace]),
        line("default", 300_000, "none")
    );
    assert_eq!(run(&["show", &workspace]), line("default", 300_000, "none"));
}
