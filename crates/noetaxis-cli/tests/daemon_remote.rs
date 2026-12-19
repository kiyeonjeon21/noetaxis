//! `noetaxis daemon` as an enrolled device: the built `noetaxis` binary
//! against the TLS remote listener of a real `noetaxisd run
//! --remote-listen`, and against a TLS server of its own that presents
//! another certificate.
//!
//! The daemon is the `noetaxisd` binary next to the `noetaxis` binary under
//! test, which `cargo test --workspace` builds with it.
//! When it is absent, as in `cargo test -p noetaxis-cli` alone, the tests
//! that need it skip with a notice, and they fail instead when `CI` is set,
//! as the PostgreSQL tests do.
//!
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, with both listeners on ports the operating system
//! chose, so copies of this binary run side by side.
//! No fixed sleep gates an assertion, except the wait past the one-second
//! lifetime of the token that has to expire: every other wait is for the
//! readiness line, an output line or an exit, with a generous deadline.

#[path = "../../noetaxis-daemon/tests/scratch_support/mod.rs"]
mod scratch_support;

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Once};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use noetaxis_protocol::EnrollmentPayload;
use rustls::crypto::aws_lc_rs;
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection};
use scratch_support::Scratch;
use serde_json::Value;

/// How long a test waits for a line, an exit or a connection before it
/// fails.
const DEADLINE: Duration = Duration::from_secs(120);

/// The `noetaxisd` binary next to the `noetaxis` binary under test, or `None`
/// when it is absent outside CI.
fn noetaxisd() -> Option<PathBuf> {
    let path = Path::new(env!("CARGO_BIN_EXE_noetaxis")).with_file_name("noetaxisd");
    if path.is_file() {
        return Some(path);
    }
    if std::env::var_os("CI").is_some_and(|value| !value.is_empty()) {
        panic!(
            "{} is not built, and CI is set, so the remote client tests cannot be skipped; run \
             them with `cargo test --workspace`, which builds noetaxisd",
            path.display()
        );
    }
    // Written to the stderr handle rather than with eprintln!, which the test
    // harness captures, so the notice shows in a normal `cargo test` run.
    static NOTICE: Once = Once::new();
    NOTICE.call_once(|| {
        let notice = format!(
            "notice: {} is not built, so the remote client tests are skipped; run them with \
             `cargo test --workspace`\n",
            path.display()
        );
        std::io::stderr().write_all(notice.as_bytes()).unwrap();
    });
    None
}

/// A fresh directory for one test; its state directory is `state` inside it,
/// which does not exist yet.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-cli-daemon-remote", test);
    fs::create_dir(&dir).unwrap();
    dir
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn lines(bytes: &[u8]) -> Vec<String> {
    text(bytes).lines().map(str::to_owned).collect()
}

/// The lines of a child's stdout, read on a thread.
fn lines_of(child: &mut Child) -> Receiver<String> {
    let stdout = child.stdout.take().unwrap();
    let (sender, lines) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    lines
}

/// The next line of `lines`, waiting up to [`DEADLINE`].
fn next_line(lines: &Receiver<String>, what: &str) -> String {
    match lines.recv_timeout(DEADLINE) {
        Ok(line) => line,
        Err(RecvTimeoutError::Timeout) => panic!("no {what} line within {DEADLINE:?}"),
        Err(RecvTimeoutError::Disconnected) => panic!("the output ended before the {what} line"),
    }
}

/// A `noetaxisd run` child with a remote listener, killed and waited for
/// when dropped.
struct RemoteDaemon {
    child: Child,
    binary: PathBuf,
    state_dir: PathBuf,
    /// The remote listener's address.
    address: String,
    /// The fingerprint of the daemon's certificate.
    fingerprint: String,
}

impl RemoteDaemon {
    /// Starts `noetaxisd run` on `state_dir` with an ephemeral loopback port
    /// for each listener, and reads its remote line and its readiness line.
    fn start(binary: &Path, state_dir: &Path) -> Self {
        let mut child = Command::new(binary)
            .arg("--state-dir")
            .arg(state_dir)
            .args([
                "run",
                "--listen",
                "127.0.0.1:0",
                "--remote-listen",
                "127.0.0.1:0",
            ])
            .env_remove("NOETAXIS_STATE_DIR")
            .env_remove("NOETAXIS_EVENT_RETENTION")
            .env_remove("NOETAXIS_EVENT_BUFFER")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let lines = lines_of(&mut child);
        let remote = next_line(&lines, "remote");
        let (address, fingerprint) = remote
            .strip_prefix("noetaxisd remote listen=")
            .and_then(|rest| rest.split_once(" fingerprint="))
            .unwrap_or_else(|| panic!("not a remote line: {remote}"));
        let readiness = next_line(&lines, "readiness");
        assert!(
            readiness.starts_with("noetaxisd ready listen="),
            "{readiness}"
        );
        Self {
            child,
            binary: binary.to_path_buf(),
            state_dir: state_dir.to_path_buf(),
            address: address.to_owned(),
            fingerprint: fingerprint.to_owned(),
        }
    }

    /// The stdout lines of the administrative command `args` on the store,
    /// which must succeed.
    fn admin(&self, args: &[&str]) -> Vec<String> {
        let output = Command::new(&self.binary)
            .arg("--state-dir")
            .arg(&self.state_dir)
            .args(args)
            .env_remove("NOETAXIS_STATE_DIR")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{args:?}: {output:?}");
        lines(&output.stdout)
    }

    /// The enrollment payload of a new token valid for `ttl`, as `noetaxisd
    /// device token` prints it.
    fn token(&self, ttl: &str) -> String {
        let printed = self.admin(&["device", "token", "--ttl", ttl]);
        assert_eq!(printed.len(), 1, "{printed:?}");
        let payload = EnrollmentPayload::parse(&printed[0]).unwrap();
        assert_eq!(payload.fingerprint(), self.fingerprint);
        assert_eq!(payload.address(), Some(self.address.as_str()));
        printed[0].clone()
    }
}

impl Drop for RemoteDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `noetaxis daemon <args>` with neither `NOETAXIS_STATE_DIR` nor
/// `NOETAXIS_DEVICE` set, run to its end.
fn noetaxis(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .arg("daemon")
        .args(args)
        .env_remove("NOETAXIS_STATE_DIR")
        .env_remove("NOETAXIS_DEVICE")
        .output()
        .unwrap()
}

/// `args` after `--state-dir <state>`.
fn local_args<'a>(state: &'a Path, args: &[&'a str]) -> Vec<&'a str> {
    let mut all = vec!["--state-dir", state.to_str().unwrap()];
    all.extend_from_slice(args);
    all
}

/// `args` after `--device <device>`.
fn device_args<'a>(device: &'a Path, args: &[&'a str]) -> Vec<&'a str> {
    let mut all = vec!["--device", device.to_str().unwrap()];
    all.extend_from_slice(args);
    all
}

/// The stdout lines of a client command that must succeed without writing
/// to stderr.
fn success(args: &[&str]) -> Vec<String> {
    let output = noetaxis(args);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{args:?}: {stderr}");
    assert!(stderr.is_empty(), "{args:?}: {stderr}");
    lines(&output.stdout)
}

/// The one stderr line of a client command that must fail with status 1 and
/// print nothing on stdout.
fn failure(args: &[&str]) -> String {
    let output = noetaxis(args);
    assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
    assert_eq!(text(&output.stdout), "", "{args:?}");
    let stderr = lines(&output.stderr);
    assert_eq!(stderr.len(), 1, "{args:?}: {stderr:?}");
    stderr.into_iter().next().unwrap()
}

/// The ID of an `ok <ID> seq=<N>` line.
fn ok_id(line: &str) -> String {
    line.strip_prefix("ok ")
        .and_then(|rest| rest.split_once(" seq="))
        .map(|(id, _)| id.to_owned())
        .unwrap_or_else(|| panic!("not an ok line: {line}"))
}

/// Enrolls into the new credential file `device` with `payload` under the
/// name `name`, and returns the device ID it printed.
fn enroll(device: &Path, payload: &str, name: &str) -> String {
    let printed = success(&device_args(device, &["enroll", payload, "--name", name]));
    let [line] = printed.as_slice() else {
        panic!("expected one line, got {printed:?}");
    };
    let id = line
        .strip_prefix("ok ")
        .unwrap_or_else(|| panic!("not an ok line: {line}"));
    assert!(id.starts_with("dev_"), "{line}");
    id.to_owned()
}

/// The JSON of the credential file at `path`.
fn credential(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

/// The mode bits of the file at `path`.
fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// Writes `credential` to the new file `path` with mode 0600.
fn write_credential(path: &Path, credential: &Value) {
    fs::write(path, credential.to_string()).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

/// `fingerprint` with its last hexadecimal digit changed.
fn other_fingerprint(fingerprint: &str) -> String {
    let (head, last) = fingerprint.split_at(fingerprint.len() - 1);
    format!("{head}{}", if last == "0" { "1" } else { "0" })
}

/// A running `noetaxis daemon follow`, killed and waited for when dropped.
struct Follower {
    child: Option<Child>,
    lines: Receiver<String>,
}

impl Follower {
    /// Follows `workspace_id` from the start with the target arguments
    /// `target` (`--state-dir` or `--device` and its value).
    fn start(target: &[&str], workspace_id: &str) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_noetaxis"))
            .arg("daemon")
            .args(target)
            .args(["follow", workspace_id])
            .env_remove("NOETAXIS_STATE_DIR")
            .env_remove("NOETAXIS_DEVICE")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = lines_of(&mut child);
        Self {
            child: Some(child),
            lines,
        }
    }

    fn next(&self, what: &str) -> String {
        next_line(&self.lines, what)
    }

    /// Waits up to [`DEADLINE`] for the follower to end by itself and
    /// returns its exit status and stderr.
    fn ended(mut self) -> (Option<i32>, String) {
        let child = self.child.take().unwrap();
        let (sender, ended) = mpsc::channel();
        thread::spawn(move || {
            let _ = sender.send(child.wait_with_output());
        });
        let output = ended
            .recv_timeout(DEADLINE)
            .unwrap_or_else(|_| panic!("the follower did not end within {DEADLINE:?}"))
            .unwrap();
        (output.status.code(), text(&output.stderr))
    }

    /// Kills the follower and returns every line it printed after those
    /// already read.
    fn stop(mut self) -> Vec<String> {
        if let Some(mut child) = self.child.take() {
            child.kill().unwrap();
            child.wait().unwrap();
        }
        let mut rest = Vec::new();
        let deadline = Instant::now() + DEADLINE;
        loop {
            match self
                .lines
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(line) => rest.push(line),
                Err(RecvTimeoutError::Disconnected) => return rest,
                Err(RecvTimeoutError::Timeout) => {
                    panic!("the follower's stdout did not end within {DEADLINE:?}")
                }
            }
        }
    }
}

impl Drop for Follower {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[test]
fn the_daemon_help_lists_enroll_and_the_device_option() {
    let output = Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .args(["daemon", "--help"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let help = text(&output.stdout);
    assert!(help.contains("enroll"), "{help}");
    assert!(help.contains("--device <FILE>"), "{help}");

    let output = Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .args(["daemon", "enroll", "--help"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let help = text(&output.stdout);
    for expected in [
        "<PAYLOAD>",
        "--name <NAME>",
        "--device <FILE>",
        "--address <HOST:PORT>",
        "noetaxisd device token",
        "0600",
    ] {
        assert!(help.contains(expected), "{expected}: {help}");
    }

    // The device option leaves no room for the local ones.
    for args in [
        &[
            "--device",
            "d.json",
            "--state-dir",
            "s",
            "workspace",
            "list",
        ][..],
        &[
            "--device",
            "d.json",
            "--token-file",
            "t",
            "workspace",
            "list",
        ],
    ] {
        assert_eq!(noetaxis(args).status.code(), Some(2), "{args:?}");
    }
}

#[test]
fn an_enrolled_device_lists_attaches_snapshots_and_follows_as_a_local_client_does() {
    let Some(binary) = noetaxisd() else { return };
    let dir = scratch("as-local");
    let state = dir.join("state");
    let daemon = RemoteDaemon::start(&binary, &state);
    let workspace = ok_id(
        &success(&local_args(
            &state,
            &["workspace", "create", "sales", "--idempotency-key", "w1"],
        ))[0],
    );
    let session = ok_id(
        &success(&local_args(
            &state,
            &["session", "create", &workspace, "--idempotency-key", "s1"],
        ))[0],
    );

    let payload = daemon.token("10m");
    let token = EnrollmentPayload::parse(&payload)
        .unwrap()
        .token()
        .to_owned();
    let device = dir.join("laptop.json");
    let enrolled = noetaxis(&device_args(
        &device,
        &["enroll", &payload, "--name", "laptop"],
    ));
    assert_eq!(enrolled.status.code(), Some(0), "{enrolled:?}");
    let mut printed = vec![text(&enrolled.stdout), text(&enrolled.stderr)];
    let device_id = text(&enrolled.stdout)
        .strip_prefix("ok ")
        .and_then(|rest| rest.strip_suffix('\n'))
        .unwrap_or_else(|| panic!("not an ok line: {enrolled:?}"))
        .to_owned();
    assert!(device_id.starts_with("dev_"), "{device_id}");
    assert_eq!(text(&enrolled.stderr), "");

    // The credential file is the owner's only and holds what the client
    // needs to reach the daemon as the device.
    assert_eq!(mode(&device), 0o600);
    let file = credential(&device);
    assert_eq!(file["device_id"], device_id.as_str());
    assert_eq!(file["address"], daemon.address.as_str());
    assert_eq!(file["fingerprint"], daemon.fingerprint.as_str());
    let secret = file["secret"].as_str().unwrap().to_owned();
    assert!(!secret.is_empty());
    let listed = daemon.admin(&["device", "list"]);
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert!(
        listed[0].starts_with(&format!("device {device_id} enrolled="))
            && listed[0].ends_with(" revoked=- terminal_input=none name=laptop"),
        "{listed:?}"
    );

    // Each command shows as the device what it shows as a local client.
    for args in [
        &["workspace", "list"][..],
        &["workspace", "show", &workspace],
        &["session", "list", &workspace],
        &["snapshot", &workspace],
        &["attach", &session],
    ] {
        let local = success(&local_args(&state, args));
        let remote = noetaxis(&device_args(&device, args));
        assert_eq!(remote.status.code(), Some(0), "{args:?}: {remote:?}");
        assert_eq!(lines(&remote.stdout), local, "{args:?}");
        printed.push(text(&remote.stdout));
        printed.push(text(&remote.stderr));
    }
    let snapshot = success(&device_args(&device, &["snapshot", &workspace]));
    assert_eq!(snapshot[0], format!("snapshot {workspace} seq=2"));

    // A follower as the device sees what a local follower sees, replayed
    // and live, also of a change the device makes.
    let local_follower = Follower::start(&local_args(&state, &[]), &workspace);
    let device_follower = Follower::start(&device_args(&device, &[]), &workspace);
    let mut seen = [Vec::new(), Vec::new()];
    for (follower, seen) in [&local_follower, &device_follower]
        .into_iter()
        .zip(&mut seen)
    {
        for what in ["subscription", "replayed event", "replayed event"] {
            seen.push(follower.next(what));
        }
    }
    let created = success(&device_args(
        &device,
        &["session", "create", &workspace, "--idempotency-key", "s2"],
    ));
    let second_session = ok_id(&created[0]);
    for (follower, seen) in [&local_follower, &device_follower]
        .into_iter()
        .zip(&mut seen)
    {
        seen.push(follower.next("live event"));
    }
    let expected = [
        format!("following {workspace} after=0 latest_seq=2"),
        format!("event 1 workspace.created {workspace}"),
        format!("event 2 session.created {session}"),
        format!("event 3 session.created {second_session}"),
    ];
    assert_eq!(seen[0], expected);
    assert_eq!(seen[1], expected);
    assert_eq!(device_follower.stop(), Vec::<String>::new());
    local_follower.stop();
    printed.extend(seen[1].iter().cloned());

    // NOETAXIS_DEVICE selects the credential file without any state
    // directory.
    let output = Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .args(["daemon", "session", "list", &workspace])
        .env("NOETAXIS_DEVICE", &device)
        .env_remove("NOETAXIS_STATE_DIR")
        .env_remove("HOME")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        lines(&output.stdout),
        [
            format!("session {session} open"),
            format!("session {second_session} open"),
        ]
    );

    // A credential file other users may read is refused before anything is
    // sent, without showing the secret.
    fs::set_permissions(&device, fs::Permissions::from_mode(0o644)).unwrap();
    let error = failure(&device_args(&device, &["workspace", "list"]));
    assert!(error.contains("chmod 600"), "{error}");
    printed.push(error);
    fs::set_permissions(&device, fs::Permissions::from_mode(0o600)).unwrap();

    // No output ever held the secret or the token.
    for output in printed
        .iter()
        .chain(&daemon.admin(&["device", "list"]))
        .chain(&daemon.admin(&["workspace", "show", &workspace]))
    {
        assert!(!output.contains(&secret), "{output}");
        assert!(!output.contains(&token), "{output}");
    }
}

#[test]
fn enrollment_refuses_an_existing_file_a_used_or_expired_payload_and_another_certificate() {
    let Some(binary) = noetaxisd() else { return };
    let dir = scratch("refusals");
    let state = dir.join("state");
    let daemon = RemoteDaemon::start(&binary, &state);
    let payload = daemon.token("10m");

    // An existing file is refused and kept, and the token is not used up.
    let existing = dir.join("existing.json");
    fs::write(&existing, "keep\n").unwrap();
    let error = failure(&device_args(&existing, &["enroll", &payload]));
    assert!(error.contains("already exists"), "{error}");
    assert_eq!(fs::read_to_string(&existing).unwrap(), "keep\n");
    // Without a file to write, nothing is sent either.
    let error = failure(&["enroll", &payload]);
    assert!(error.contains("--device <FILE>"), "{error}");
    let first = enroll(&dir.join("first.json"), &payload, "first");

    // The same payload a second time is refused with its code and leaves no
    // file.
    let again = dir.join("again.json");
    let error = failure(&device_args(&again, &["enroll", &payload]));
    assert!(
        error.starts_with("error: enrollment_token_used: "),
        "{error}"
    );
    assert!(!again.exists());

    // A payload whose fingerprint is not the daemon's fails in the TLS
    // handshake: the token never reaches the daemon, so it still enrolls.
    let payload = daemon.token("10m");
    let parsed = EnrollmentPayload::parse(&payload).unwrap();
    let wrong = EnrollmentPayload::new(
        parsed.token(),
        other_fingerprint(&daemon.fingerprint),
        Some(daemon.address.clone()),
    )
    .unwrap()
    .encode();
    let mismatched = dir.join("mismatched.json");
    let error = failure(&device_args(&mismatched, &["enroll", &wrong]));
    assert!(
        error.starts_with("error: certificate fingerprint mismatch: "),
        "{error}"
    );
    assert!(!mismatched.exists());
    // A payload without an address needs --address.
    let addressless = EnrollmentPayload::new(parsed.token(), daemon.fingerprint.clone(), None)
        .unwrap()
        .encode();
    let error = failure(&device_args(
        &dir.join("addressless.json"),
        &["enroll", &addressless],
    ));
    assert!(error.contains("--address"), "{error}");
    // So does a payload with a wildcard address, which would reach this
    // machine; nothing is sent and no file is left.
    let port = daemon.address.rsplit_once(':').unwrap().1;
    let wildcard = EnrollmentPayload::new(
        parsed.token(),
        daemon.fingerprint.clone(),
        Some(format!("0.0.0.0:{port}")),
    )
    .unwrap()
    .encode();
    let unreached = dir.join("wildcard.json");
    let error = failure(&device_args(&unreached, &["enroll", &wildcard]));
    assert!(error.contains("0.0.0.0"), "{error}");
    assert!(error.contains("--address"), "{error}");
    assert!(!unreached.exists());
    let second = dir.join("second.json");
    let printed = success(&device_args(
        &second,
        &["--address", &daemon.address, "enroll", &addressless],
    ));
    assert!(printed[0].starts_with("ok dev_"), "{printed:?}");
    assert_eq!(credential(&second)["address"], daemon.address.as_str());

    // An expired payload is refused with its code and leaves no file.
    let short = daemon.token("1");
    // A deliberate wall-clock wait past the token's one-second lifetime,
    // which only the clock ends; it waits for no state of the daemon.
    thread::sleep(Duration::from_millis(1500));
    let late = dir.join("late.json");
    let error = failure(&device_args(&late, &["enroll", &short]));
    assert!(
        error.starts_with("error: enrollment_token_expired: "),
        "{error}"
    );
    assert!(!late.exists());

    // A malformed payload is refused without quoting it.
    let error = failure(&device_args(
        &dir.join("malformed.json"),
        &["enroll", "noetaxis-enroll/1/s3cr3t-token"],
    ));
    assert!(!error.contains("s3cr3t"), "{error}");

    // Two devices enrolled, the first and the one with --address.
    let listed = daemon.admin(&["device", "list"]);
    assert_eq!(listed.len(), 2, "{listed:?}");
    assert!(
        listed[0].starts_with(&format!("device {first} ")),
        "{listed:?}"
    );
}

#[test]
fn a_revoked_device_has_its_follow_ended_and_its_next_command_refused() {
    let Some(binary) = noetaxisd() else { return };
    let dir = scratch("revoked");
    let state = dir.join("state");
    let daemon = RemoteDaemon::start(&binary, &state);
    let workspace = ok_id(
        &success(&local_args(
            &state,
            &["workspace", "create", "sales", "--idempotency-key", "w1"],
        ))[0],
    );
    let laptop = dir.join("laptop.json");
    let laptop_id = enroll(&laptop, &daemon.token("10m"), "laptop");
    let tablet = dir.join("tablet.json");
    enroll(&tablet, &daemon.token("10m"), "tablet");

    let follower = Follower::start(&device_args(&laptop, &[]), &workspace);
    assert_eq!(
        follower.next("subscription"),
        format!("following {workspace} after=0 latest_seq=1")
    );
    assert_eq!(
        follower.next("replayed event"),
        format!("event 1 workspace.created {workspace}")
    );

    // Revoked beside the running daemon, the device's stream is closed
    // without a restart, naming the reason.
    assert_eq!(
        daemon.admin(&["device", "revoke", &laptop_id]),
        [format!("ok {laptop_id}")]
    );
    let (status, stderr) = follower.ended();
    assert_eq!(status, Some(1), "{stderr}");
    let stderr = lines(stderr.as_bytes());
    assert_eq!(stderr.len(), 1, "{stderr:?}");
    assert!(
        stderr[0].starts_with(
            "error: device_revoked: the daemon revoked this device and closed the event stream"
        ),
        "{stderr:?}"
    );

    // Its next command is refused with the device error; the other device
    // and the local client go on.
    for args in [
        &["workspace", "list"][..],
        &["snapshot", &workspace],
        &["follow", &workspace],
    ] {
        let error = failure(&device_args(&laptop, args));
        assert!(error.starts_with("error: device_revoked: "), "{error}");
    }
    let listed = [format!("workspace {workspace} seq=1 name=sales")];
    assert_eq!(
        success(&device_args(&tablet, &["workspace", "list"])),
        listed
    );
    assert_eq!(success(&local_args(&state, &["workspace", "list"])), listed);
}

#[test]
fn a_credential_file_with_another_fingerprint_fails_before_any_request() {
    let Some(binary) = noetaxisd() else { return };
    let dir = scratch("wrong-pin");
    let state = dir.join("state");
    let daemon = RemoteDaemon::start(&binary, &state);
    let device = dir.join("device.json");
    enroll(&device, &daemon.token("10m"), "device");
    let mut wrong = credential(&device);
    let secret = wrong["secret"].as_str().unwrap().to_owned();
    wrong["fingerprint"] = Value::from(other_fingerprint(&daemon.fingerprint));
    let pinned_elsewhere = dir.join("pinned-elsewhere.json");
    write_credential(&pinned_elsewhere, &wrong);

    for args in [&["workspace", "list"][..], &["follow", "ws_any"]] {
        let error = failure(&device_args(&pinned_elsewhere, args));
        assert!(
            error.starts_with("error: certificate fingerprint mismatch: "),
            "{error}"
        );
        assert!(error.contains(&daemon.fingerprint), "{error}");
        assert!(error.contains("no request was sent"), "{error}");
        assert!(!error.contains(&secret), "{error}");
    }
    // The right pin still works.
    assert_eq!(
        success(&device_args(&device, &["workspace", "list"])),
        Vec::<String>::new()
    );
}

/// What a TLS server of [`serve_another_certificate`] saw on one
/// connection.
#[derive(Debug)]
struct Seen {
    /// Whether the TLS handshake completed, or why it did not.
    handshake: Result<(), String>,
    /// Every byte the client sent on the TCP connection.
    received: Vec<u8>,
    /// The application data the client sent after a completed handshake.
    plaintext: Vec<u8>,
}

/// A TCP stream that keeps a copy of every byte it reads.
struct Recording<'a> {
    stream: &'a mut TcpStream,
    received: Vec<u8>,
}

impl Read for Recording<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.stream.read(buf)?;
        self.received.extend_from_slice(&buf[..read]);
        Ok(read)
    }
}

impl Write for Recording<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

/// Serves `connections` TLS connections on an ephemeral loopback port with
/// a fresh self-signed certificate, and records what each client sent.
fn serve_another_certificate(connections: usize) -> (SocketAddr, JoinHandle<Vec<Seen>>) {
    let certified = rcgen::generate_simple_self_signed(vec!["noetaxisd".to_owned()]).unwrap();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        certified.signing_key.serialize_der(),
    ));
    let config = Arc::new(
        ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certified.cert.der().clone()], key)
            .unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let mut seen = Vec::new();
        for _ in 0..connections {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(DEADLINE)).unwrap();
            let mut connection = ServerConnection::new(Arc::clone(&config)).unwrap();
            let mut recording = Recording {
                stream: &mut stream,
                received: Vec::new(),
            };
            let handshake = loop {
                if !connection.is_handshaking() {
                    break Ok(());
                }
                match connection.complete_io(&mut recording) {
                    Ok((0, 0)) => break Err("the client closed the connection".to_owned()),
                    Ok(_) => {}
                    Err(error) => break Err(error.to_string()),
                }
            };
            let mut plaintext = Vec::new();
            if handshake.is_ok() {
                recording
                    .stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let _ = connection.complete_io(&mut recording);
                let _ = connection.reader().read_to_end(&mut plaintext);
            }
            seen.push(Seen {
                handshake,
                received: recording.received,
                plaintext,
            });
        }
        seen
    });
    (address, server)
}

#[test]
fn a_server_with_another_certificate_sees_no_completed_handshake_and_no_request() {
    let dir = scratch("another-certificate");
    let (address, server) = serve_another_certificate(3);
    let address = address.to_string();
    // The pins name some other certificate than the one the server presents.
    let pinned = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
    let token = "enr_01jfz8m7r1n5c2h3k4p5q6r7sg.70k3n0123456789";
    let secret = "5ecr3t0123456789abcdef";
    let payload = EnrollmentPayload::new(token, pinned, Some(address.clone()))
        .unwrap()
        .encode();
    let device = dir.join("device.json");
    write_credential(
        &device,
        &serde_json::json!({
            "device_id": "dev_01jfz8m7r1n5c2h3k4p5q6r7sf",
            "secret": secret,
            "address": address,
            "fingerprint": pinned,
        }),
    );

    let enrolled = dir.join("enrolled.json");
    for args in [
        device_args(&enrolled, &["enroll", &payload]),
        device_args(&device, &["workspace", "list"]),
        device_args(&device, &["follow", "ws_any"]),
    ] {
        let error = failure(&args);
        assert!(
            error.starts_with("error: certificate fingerprint mismatch: "),
            "{error}"
        );
        assert!(
            error.contains(&format!("not the pinned {pinned}")),
            "{error}"
        );
        assert!(!error.contains(secret) && !error.contains(token), "{error}");
    }
    assert!(!enrolled.exists());

    let seen = server.join().unwrap();
    assert_eq!(seen.len(), 3);
    for seen in seen {
        assert!(seen.handshake.is_err(), "{seen:?}");
        assert!(seen.plaintext.is_empty(), "{seen:?}");
        // The client sent its hello and the alert, and nothing of a request
        // or a credential, not even in the clear.
        assert!(!seen.received.is_empty(), "{seen:?}");
        let received = String::from_utf8_lossy(&seen.received);
        for absent in [secret, token, "Device ", "HTTP/1.1", "/negotiate"] {
            assert!(!received.contains(absent), "{absent}: {seen:?}");
        }
    }
}
