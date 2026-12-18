//! A stand-in for Claude Code in the daemon's tests: `noetaxisd` runs it as
//! its Claude Code executable, and it replays the lines a test wrote for it
//! and records how it was started.
//!
//! It is an example of `noetaxis-daemon`, built by `cargo test` and never
//! installed, and it uses only the standard library and `serde_json`.
//! The daemon gives Claude Code an environment of a fixed allowlist, so a
//! test cannot reach it through a variable: everything goes through files
//! beside the path it is started as, its `argv[0]`, which a test makes a
//! symbolic link to the built example in a directory of its own:
//!
//! - `<PATH>.scenario`, which the test writes, is a JSON object with a
//!   `turns` array; the n-th start plays the n-th turn, and a start past the
//!   last turn plays the last one.
//! - `<PATH>.invocations` gets one JSON line per start, appended before
//!   anything else is done: `args` (the arguments after `argv[0]`), `env`
//!   (the whole environment, as an object), `cwd`, `pid` (its own process
//!   ID), and, when the arguments
//!   name one with `--mcp-config`, `mcp_config_path`, `mcp_config_mode` (its
//!   mode bits) and `mcp_config` (its content as JSON, or null when it cannot
//!   be read as JSON).
//! - `<PATH>.stdin` gets one JSON line per line read on standard input:
//!   `invocation` (the 1-based number of the start) and `line`.
//!
//! A turn is a JSON object:
//!
//! - `read_stdin` (default true): read standard input to its end before
//!   the steps, recording each line;
//! - `steps`: an array of objects, each with one of `emit` (a JSON value,
//!   written as one line), `raw` (a text, written as one line as it is),
//!   `long_line` (a number of `x` bytes, written as one line), `sleep_ms`,
//!   `stderr` (a text, written as one line on standard error), `hang`
//!   (true: write a line of an unknown type every 100 ms until standard
//!   output is closed, so the process ends once its reader is gone) or
//!   `wait` (a name: the same as `hang` until the file `<PATH>.<name>`
//!   exists, which a test creates to tell the turn to go on, then the next
//!   step);
//! - `exit_code` (default 0): the status it exits with.
//!
//! A write to standard output that fails, as when the daemon is gone, ends
//! the process with status 0.

use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{self, ExitCode};
use std::thread;
use std::time::Duration;

use serde_json::{Map, Value, json};

fn main() -> ExitCode {
    let args: Vec<String> = env::args_os()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let Some(program) = args.first().map(PathBuf::from) else {
        return ExitCode::from(2);
    };
    let file = |suffix: &str| {
        let mut name = program.clone().into_os_string();
        name.push(suffix);
        PathBuf::from(name)
    };

    let invocation = match record_start(&file(".invocations"), &args[1..]) {
        Ok(invocation) => invocation,
        Err(error) => {
            eprintln!("fake_claude: cannot record the start: {error}");
            return ExitCode::from(3);
        }
    };
    let scenario: Value = match fs::read_to_string(file(".scenario"))
        .map_err(|error| error.to_string())
        .and_then(|text| serde_json::from_str(&text).map_err(|error| error.to_string()))
    {
        Ok(scenario) => scenario,
        Err(error) => {
            eprintln!("fake_claude: cannot read the scenario: {error}");
            return ExitCode::from(4);
        }
    };
    let turns = scenario["turns"].as_array().cloned().unwrap_or_default();
    let Some(turn) = turns
        .get(
            invocation
                .saturating_sub(1)
                .min(turns.len().saturating_sub(1)),
        )
        .cloned()
    else {
        eprintln!("fake_claude: the scenario has no turn");
        return ExitCode::from(4);
    };

    if turn["read_stdin"].as_bool().unwrap_or(true) {
        let stdin_file = file(".stdin");
        for line in io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let record = json!({"invocation": invocation, "line": line});
            if append(&stdin_file, &record).is_err() {
                return ExitCode::from(3);
            }
        }
    }

    for step in turn["steps"].as_array().cloned().unwrap_or_default() {
        if play(&step, file).is_err() {
            return ExitCode::SUCCESS;
        }
    }
    let code = turn["exit_code"].as_u64().unwrap_or(0);
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}

/// Records this start in `path` and answers its 1-based number.
fn record_start(path: &PathBuf, args: &[String]) -> io::Result<usize> {
    let environment: Map<String, Value> = env::vars_os()
        .map(|(name, value)| {
            (
                name.to_string_lossy().into_owned(),
                Value::String(value.to_string_lossy().into_owned()),
            )
        })
        .collect();
    let mut record = json!({
        "args": args,
        "env": environment,
        "cwd": env::current_dir()?.to_string_lossy(),
        "pid": process::id(),
    });
    if let Some(config) = args
        .iter()
        .position(|arg| arg == "--mcp-config")
        .and_then(|index| args.get(index + 1))
    {
        record["mcp_config_path"] = json!(config);
        record["mcp_config_mode"] = json!(
            fs::metadata(config)
                .map(|metadata| metadata.permissions().mode() & 0o7777)
                .ok()
        );
        record["mcp_config"] = fs::read_to_string(config)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or(Value::Null);
    }
    append(path, &record)?;
    Ok(fs::read_to_string(path)?.lines().count())
}

/// Appends `value` to `path` as one line, in one write.
fn append(path: &PathBuf, value: &Value) -> io::Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(format!("{value}\n").as_bytes())
}

/// Plays one step, whose files beside the fake `file` names by their
/// suffix; an error is a write that failed.
fn play(step: &Value, file: impl Fn(&str) -> PathBuf) -> io::Result<()> {
    if let Some(value) = step.get("emit") {
        return line(value.to_string().as_bytes());
    }
    if let Some(text) = step.get("raw").and_then(Value::as_str) {
        return line(text.as_bytes());
    }
    if let Some(length) = step.get("long_line").and_then(Value::as_u64) {
        let length = usize::try_from(length).unwrap_or(usize::MAX);
        return line(&vec![b'x'; length]);
    }
    if let Some(millis) = step.get("sleep_ms").and_then(Value::as_u64) {
        thread::sleep(Duration::from_millis(millis));
        return Ok(());
    }
    if let Some(text) = step.get("stderr").and_then(Value::as_str) {
        let mut stderr = io::stderr().lock();
        stderr.write_all(text.as_bytes())?;
        return stderr.write_all(b"\n");
    }
    if step.get("hang").and_then(Value::as_bool) == Some(true) {
        loop {
            keepalive()?;
        }
    }
    if let Some(name) = step.get("wait").and_then(Value::as_str) {
        let told = file(&format!(".{name}"));
        while !told.exists() {
            keepalive()?;
        }
    }
    Ok(())
}

/// Writes a line of an unknown type, which fails once standard output is
/// closed, and pauses 100 ms.
fn keepalive() -> io::Result<()> {
    line(json!({"type": "fake_keepalive"}).to_string().as_bytes())?;
    thread::sleep(Duration::from_millis(100));
    Ok(())
}

/// Writes `bytes` and a newline to standard output and flushes it.
fn line(bytes: &[u8]) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(bytes)?;
    stdout.write_all(b"\n")?;
    stdout.flush()
}
