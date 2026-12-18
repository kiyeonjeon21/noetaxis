//! The structured log of a real `noetaxisd run`: at the most verbose level
//! every stderr line is one JSON log record of the documented structure, the
//! local token appears in none, and stdout still starts with the readiness
//! line and carries the control answers; at the default level a quiet run
//! leaves stderr empty; the level and the secret backend come from their
//! flags or environment variables, and a wrong value is one `error:` line,
//! as is a terminal scrollback cap that is not a positive integer.
//!
//! Each daemon gets its settings explicitly, with the file secret backend
//! unless a test selects another, and its state directory under
//! `CARGO_TARGET_TMPDIR`.
//! No fixed sleep gates an assertion: every wait is for a line, a response
//! or an exit.

mod scratch_support;

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use noetaxis_protocol::local::{TOKEN_FILE, WORKSPACES_PATH};
use serde::Deserialize;
use serde_json::Value;

use scratch_support::Scratch;

/// How long a test waits for a line, a response or an exit before it fails.
const DEADLINE: Duration = Duration::from_secs(120);

/// The levels a record may have.
const LEVELS: [&str; 5] = ["error", "warn", "info", "debug", "trace"];

/// One log record, as the help of `noetaxisd run` documents it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    timestamp: String,
    level: String,
    target: String,
    message: String,
    fields: BTreeMap<String, Value>,
}

/// A fresh directory for one test, under the target tmp dir, that no other
/// test or run uses; nothing exists inside it.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-logging", test);
    fs::create_dir(&dir).unwrap();
    dir
}

/// `noetaxisd --state-dir <state_dir> run --listen 127.0.0.1:0 <args>` with
/// the settings of `run` removed from the environment and the file secret
/// backend selected.
fn run_command(state_dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_noetaxisd"));
    command
        .arg("--state-dir")
        .arg(state_dir)
        .args(["run", "--listen", "127.0.0.1:0"])
        .args(args)
        .env_remove("NOETAXIS_STATE_DIR")
        .env_remove("NOETAXIS_EVENT_RETENTION")
        .env_remove("NOETAXIS_EVENT_BUFFER")
        .env_remove("NOETAXIS_LOG_LEVEL")
        .env_remove("NOETAXIS_TERMINAL_SCROLLBACK_BYTES")
        .env("NOETAXIS_SECRET_BACKEND", "file");
    command
}

/// A running daemon with its stdin, its stdout lines and its whole stderr.
struct Running {
    child: Child,
    stdin: ChildStdin,
    stdout: Receiver<String>,
    stderr: Receiver<String>,
}

impl Running {
    fn start(mut command: Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let out = child.stdout.take().unwrap();
        let (line_sender, stdout) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(out).lines() {
                let Ok(line) = line else { break };
                if line_sender.send(line).is_err() {
                    break;
                }
            }
        });
        let mut err = child.stderr.take().unwrap();
        let (text_sender, stderr) = mpsc::channel();
        thread::spawn(move || {
            let mut text = String::new();
            let _ = err.read_to_string(&mut text);
            let _ = text_sender.send(text);
        });
        Self {
            child,
            stdin,
            stdout,
            stderr,
        }
    }

    fn line(&self) -> String {
        self.stdout
            .recv_timeout(DEADLINE)
            .unwrap_or_else(|error| panic!("no stdout line within {DEADLINE:?}: {error}"))
    }

    /// Sends the control command `command` and returns its answer.
    fn control(&mut self, command: &str) -> String {
        writeln!(self.stdin, "{command}").unwrap();
        self.stdin.flush().unwrap();
        self.line()
    }

    /// Kills the daemon and returns its whole stderr.
    fn stop(mut self) -> String {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
        self.stderr.recv_timeout(DEADLINE).unwrap()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The listening address of the readiness line `line`.
fn readiness_address(line: &str, state_dir: &Path) -> SocketAddr {
    let address = line
        .strip_prefix("noetaxisd ready listen=")
        .and_then(|rest| rest.strip_suffix(&format!(" state-dir={}", state_dir.display())))
        .unwrap_or_else(|| panic!("not the readiness line: {line}"));
    address.parse().unwrap()
}

/// `GET path` with the token on a connection of its own; the status line
/// of the response.
fn get(address: SocketAddr, path: &str, token: &str) -> String {
    let mut stream = TcpStream::connect(address).unwrap();
    stream.set_read_timeout(Some(DEADLINE)).unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nhost: localhost\r\nauthorization: Bearer {token}\r\nconnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response.lines().next().unwrap_or_default().to_owned()
}

/// Starts a daemon with `args`, sends it a request with its token and a
/// control command, and returns its token and whole stderr.
fn exercise(
    state_dir: &Path,
    args: &[&str],
    configure: impl FnOnce(&mut Command),
) -> (String, String) {
    let mut command = run_command(state_dir, args);
    configure(&mut command);
    let mut daemon = Running::start(command);
    let readiness = daemon.line();
    let address = readiness_address(&readiness, state_dir);
    let token = fs::read_to_string(state_dir.join(TOKEN_FILE)).unwrap();
    let token = token.trim_end().to_owned();
    assert_eq!(get(address, WORKSPACES_PATH, &token), "HTTP/1.1 200 OK");
    let answer = daemon.control("workspace create logged");
    assert!(answer.starts_with("ok ws_"), "{answer}");
    assert!(answer.ends_with(" seq=1"), "{answer}");
    let stderr = daemon.stop();
    (token, stderr)
}

/// The records of `stderr`, each line parsed as one record.
fn records(stderr: &str) -> Vec<Record> {
    stderr
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("{error}: {line}")))
        .collect()
}

#[test]
fn the_most_verbose_level_writes_json_records_without_the_token() {
    let state_dir = scratch("most_verbose");
    let (token, stderr) = exercise(&state_dir, &["--log-level", "trace"], |_| {});
    assert!(!stderr.is_empty());
    assert!(!stderr.contains(&token), "{stderr}");
    let records = records(&stderr);
    assert!(!records.is_empty());
    for record in &records {
        assert!(LEVELS.contains(&record.level.as_str()), "{record:?}");
        assert!(record.timestamp.ends_with('Z'), "{record:?}");
        assert!(!record.target.is_empty(), "{record:?}");
    }
    let selected = records
        .iter()
        .find(|record| record.message == "secret backend selected")
        .unwrap_or_else(|| panic!("no backend record in {stderr}"));
    assert_eq!(selected.level, "info");
    assert_eq!(selected.fields["backend"], "file");
    let listening = records
        .iter()
        .find(|record| record.message == "listening for local clients")
        .unwrap_or_else(|| panic!("no listening record in {stderr}"));
    assert!(listening.fields.contains_key("listen"), "{listening:?}");
}

#[test]
fn the_default_level_leaves_a_quiet_run_s_stderr_empty() {
    let state_dir = scratch("default_level");
    let (_, stderr) = exercise(&state_dir, &[], |_| {});
    assert_eq!(stderr, "");
}

#[test]
fn the_environment_sets_the_level_and_the_flag_wins() {
    let state_dir = scratch("environment_level");
    let (_, stderr) = exercise(&state_dir, &[], |command| {
        command.env("NOETAXIS_LOG_LEVEL", "info");
    });
    let records = records(&stderr);
    assert!(
        records
            .iter()
            .any(|record| record.message == "secret backend selected"),
        "{stderr}"
    );
    assert!(
        records.iter().all(|record| record.level == "info"),
        "{stderr}"
    );

    let state_dir = scratch("flag_wins");
    let (_, stderr) = exercise(&state_dir, &["--log-level", "warn"], |command| {
        command.env("NOETAXIS_LOG_LEVEL", "trace");
    });
    assert_eq!(stderr, "");
}

#[test]
fn the_file_backend_creates_an_owner_only_secrets_directory() {
    use std::os::unix::fs::PermissionsExt;

    let state_dir = scratch("file_backend");
    let (_, stderr) = exercise(&state_dir, &["--secret-backend", "file"], |command| {
        command.env("NOETAXIS_SECRET_BACKEND", "keychain");
    });
    assert_eq!(stderr, "");
    let mode = fs::metadata(state_dir.join("secrets"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);
}

fn output(command: &mut Command) -> Output {
    command.stdin(Stdio::null()).output().unwrap()
}

#[test]
fn a_wrong_level_or_backend_in_the_environment_is_one_error_line() {
    let state_dir = scratch("wrong_environment");
    for (var, value, expected) in [
        (
            "NOETAXIS_LOG_LEVEL",
            "loud",
            "one of error, warn, info, debug, trace",
        ),
        ("NOETAXIS_SECRET_BACKEND", "vault", "keychain or file"),
    ] {
        let out = output(run_command(&state_dir, &[]).env(var, value));
        assert_eq!(out.status.code(), Some(1), "{var}");
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "");
        assert_eq!(
            String::from_utf8(out.stderr).unwrap(),
            format!("error: {var} must be {expected}, not {value:?}\n")
        );
    }
}

#[test]
fn a_wrong_level_or_backend_flag_is_a_usage_error() {
    let state_dir = scratch("wrong_flag");
    for args in [["--log-level", "loud"], ["--secret-backend", "vault"]] {
        let out = output(&mut run_command(&state_dir, &args));
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(stderr.contains(args[0]), "{stderr}");
    }
}

#[test]
fn a_terminal_scrollback_cap_that_is_not_a_positive_integer_is_refused_and_documented() {
    let state_dir = scratch("terminal_scrollback");
    for value in ["0", "-1", "lots", "1.5"] {
        let out =
            output(run_command(&state_dir, &[]).env("NOETAXIS_TERMINAL_SCROLLBACK_BYTES", value));
        assert_eq!(out.status.code(), Some(1), "{value}");
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "");
        assert_eq!(
            String::from_utf8(out.stderr).unwrap(),
            format!(
                "error: NOETAXIS_TERMINAL_SCROLLBACK_BYTES must be a positive integer, not \
                 {value:?}\n"
            )
        );
        let flag = format!("--terminal-scrollback-bytes={value}");
        let out = output(&mut run_command(&state_dir, &[&flag]));
        assert_eq!(out.status.code(), Some(2), "{value}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(stderr.contains("--terminal-scrollback-bytes"), "{stderr}");
    }
    assert_eq!(
        fs::read_dir(&state_dir).unwrap().count(),
        0,
        "a refused setting touches no state"
    );

    let out = output(Command::new(env!("CARGO_BIN_EXE_noetaxisd")).args(["run", "--help"]));
    assert_eq!(out.status.code(), Some(0));
    let help = String::from_utf8(out.stdout).unwrap();
    for text in [
        "--terminal-scrollback-bytes <BYTES>",
        "NOETAXIS_TERMINAL_SCROLLBACK_BYTES",
        "the default is 4194304 (4 MiB)",
    ] {
        assert!(help.contains(text), "{text} is missing from:\n{help}");
    }
}

#[cfg(not(target_os = "macos"))]
#[test]
fn the_keychain_backend_off_macos_fails_at_startup_with_one_error_line() {
    let state_dir = scratch("keychain_off_macos");
    let out = output(&mut run_command(
        &state_dir,
        &["--secret-backend", "keychain"],
    ));
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "");
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        "error: the keychain secret backend is not available on this platform; select the file backend\n"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn the_keychain_backend_on_macos_is_selected_without_touching_the_keychain() {
    let state_dir = scratch("keychain_on_macos");
    let (_, stderr) = exercise(
        &state_dir,
        &["--secret-backend", "keychain", "--log-level", "info"],
        |_| {},
    );
    let records = records(&stderr);
    let selected = records
        .iter()
        .find(|record| record.message == "secret backend selected")
        .unwrap_or_else(|| panic!("no backend record in {stderr}"));
    assert_eq!(selected.fields["backend"], "keychain");
    assert!(!state_dir.join("secrets").exists());
}

#[test]
fn the_run_help_documents_the_level_and_the_backend() {
    let out = output(Command::new(env!("CARGO_BIN_EXE_noetaxisd")).args(["run", "--help"]));
    assert_eq!(out.status.code(), Some(0));
    let help = String::from_utf8(out.stdout).unwrap();
    for text in [
        "--log-level <LEVEL>",
        "NOETAXIS_LOG_LEVEL",
        "the default is warn",
        "trace, the most verbose",
        "--secret-backend <BACKEND>",
        "NOETAXIS_SECRET_BACKEND",
        "the default is keychain on macOS",
        "file elsewhere",
        "timestamp",
        "[REDACTED]",
    ] {
        assert!(help.contains(text), "{text} is missing from:\n{help}");
    }
}
