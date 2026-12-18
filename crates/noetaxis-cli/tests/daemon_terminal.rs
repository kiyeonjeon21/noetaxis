//! `noetaxis daemon terminal` end to end: the built `noetaxis` binary
//! creates terminal blocks on a real `noetaxisd run`, types into them,
//! resizes, signals and shows them, attaches to them and prints their
//! screens, as a local client over its loopback listener and as an enrolled
//! device over its TLS remote listener.
//!
//! The daemon is the `noetaxisd` binary next to the `noetaxis` binary under
//! test, which `cargo test --workspace` builds with it.
//! When it is absent, as in `cargo test -p noetaxis-cli` alone, these tests
//! skip with a notice, and they fail instead when `CI` is set, as the
//! PostgreSQL tests do.
//!
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, listening on ports the operating system chose, so
//! copies of this binary run side by side.
//! No fixed sleep gates an assertion: every wait is for the readiness line,
//! an output line or byte, an exit, or a terminal's status or screen polled
//! every [`POLL_INTERVAL`] until a generous deadline.

#[path = "../../noetaxis-daemon/tests/scratch_support/mod.rs"]
mod scratch_support;

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::Once;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use scratch_support::Scratch;
use serde_json::Value;

/// How long a test waits for a line, an answer, a screen or an exit before
/// it fails.
const DEADLINE: Duration = Duration::from_secs(120);

/// How long a poll of a terminal pauses before it reads it again.
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// The `PATH` of every terminal of these tests.
const PATH: &str = "PATH=/usr/bin:/bin";

/// A full-screen program on a 10 by 40 terminal: once a line arrives it
/// enters the alternate screen, draws words at known cells in several
/// styles, parks the cursor at row 6, column 12 (both counted from 1),
/// prints nothing more and waits on `read`; given another line, it leaves
/// the alternate screen, prints `bye` and exits 0.
const FULL_SCREEN: &str = "read go; \
     printf '\\033[?1049h\\033[2;5Hnoetaxis\\033[3;3H\\033[1;31mred\\033[0m\
     \\033[5;10H\\033[7mrev\\033[0m\\033[10;38Hend\\033[6;12H'; \
     read rest; printf '\\033[?1049lbye\\n'";

/// The bytes [`FULL_SCREEN`] prints last before it waits.
const PARKED: &[u8] = b"\x1b[6;12H";

/// The rows of the screen [`FULL_SCREEN`] draws, as `snapshot` prints them,
/// written from the program, not read from any terminal.
fn full_screen_rows() -> Vec<String> {
    let mut rows = vec![String::new(); 10];
    rows[1] = "    noetaxis".to_owned();
    rows[2] = "  red".to_owned();
    rows[4] = "         rev".to_owned();
    rows[9] = format!("{}end", " ".repeat(37));
    rows
}

/// The `noetaxisd` binary next to the `noetaxis` binary under test, or `None`
/// when it is absent outside CI.
fn noetaxisd() -> Option<PathBuf> {
    let path = Path::new(env!("CARGO_BIN_EXE_noetaxis")).with_file_name("noetaxisd");
    if path.is_file() {
        return Some(path);
    }
    if std::env::var_os("CI").is_some_and(|value| !value.is_empty()) {
        panic!(
            "{} is not built, and CI is set, so the terminal client tests cannot be skipped; run \
             them with `cargo test --workspace`, which builds noetaxisd",
            path.display()
        );
    }
    // Written to the stderr handle rather than with eprintln!, which the test
    // harness captures, so the notice shows in a normal `cargo test` run.
    static NOTICE: Once = Once::new();
    NOTICE.call_once(|| {
        let notice = format!(
            "notice: {} is not built, so the terminal client tests are skipped; run them with \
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
    let dir = scratch_support::scratch("noetaxis-cli-daemon-terminal", test);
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

/// The value `reached` answers once it answers one, asking again every
/// [`POLL_INTERVAL`] until [`DEADLINE`]; `what` names the wait in its
/// failure.
fn poll<T>(what: &str, mut reached: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(value) = reached() {
            return value;
        }
        assert!(
            started.elapsed() < DEADLINE,
            "{what} did not happen within {DEADLINE:?}"
        );
        thread::sleep(POLL_INTERVAL);
    }
}

/// A `noetaxisd run` child, killed and waited for when dropped.
struct Daemon {
    child: Child,
    binary: PathBuf,
    state_dir: PathBuf,
}

impl Daemon {
    /// Starts `noetaxisd run` on `state_dir` with an ephemeral loopback port
    /// and the extra `run` arguments `args`, and waits for its readiness
    /// line; with `--remote-listen`, the remote line before it is skipped.
    fn start(binary: &Path, state_dir: &Path, args: &[&str]) -> Self {
        let mut child = Command::new(binary)
            .arg("--state-dir")
            .arg(state_dir)
            .args(["run", "--listen", "127.0.0.1:0"])
            .args(args)
            .env_remove("NOETAXIS_STATE_DIR")
            .env_remove("NOETAXIS_EVENT_RETENTION")
            .env_remove("NOETAXIS_EVENT_BUFFER")
            .env_remove("NOETAXIS_TERMINAL_SCROLLBACK_BYTES")
            .env("NOETAXIS_SECRET_BACKEND", "file")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let lines = lines_of(&mut child);
        let mut readiness = next_line(&lines, "readiness");
        if readiness.starts_with("noetaxisd remote listen=") {
            readiness = next_line(&lines, "readiness");
        }
        assert!(
            readiness.starts_with("noetaxisd ready listen="),
            "not a readiness line: {readiness}"
        );
        Self {
            child,
            binary: binary.to_path_buf(),
            state_dir: state_dir.to_path_buf(),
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

    /// The local token the daemon minted, which no output may show.
    fn token(&self) -> String {
        fs::read_to_string(self.state_dir.join("local-token"))
            .unwrap()
            .trim_end()
            .to_owned()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `noetaxis daemon <target> <args>`, with neither `NOETAXIS_STATE_DIR` nor
/// `NOETAXIS_DEVICE` set, its stdin empty, run to its end; `target` is
/// `--state-dir` or `--device` and its value.
fn noetaxis(target: &[&str], args: &[&str]) -> Output {
    command(target, args).stdin(Stdio::null()).output().unwrap()
}

/// The command `noetaxis daemon <target> <args>`, with neither
/// `NOETAXIS_STATE_DIR` nor `NOETAXIS_DEVICE` set.
fn command(target: &[&str], args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_noetaxis"));
    command
        .arg("daemon")
        .args(target)
        .args(args)
        .env_remove("NOETAXIS_STATE_DIR")
        .env_remove("NOETAXIS_DEVICE");
    command
}

/// The target arguments of the local daemon on `state_dir`.
fn local(state_dir: &Path) -> [&str; 2] {
    ["--state-dir", state_dir.to_str().unwrap()]
}

/// The stdout lines of a client command that must succeed without writing
/// to stderr.
fn success(target: &[&str], args: &[&str]) -> Vec<String> {
    let output = noetaxis(target, args);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{args:?}: {stderr}");
    assert!(stderr.is_empty(), "{args:?}: {stderr}");
    lines(&output.stdout)
}

/// The one stderr line of a client command that must fail with status 1 and
/// print nothing on stdout but the line of a generated idempotency key.
fn failure(target: &[&str], args: &[&str]) -> String {
    let output = noetaxis(target, args);
    assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
    for line in lines(&output.stdout) {
        assert!(line.starts_with("idempotency-key "), "{args:?}: {line}");
    }
    let stderr = lines(&output.stderr);
    assert_eq!(stderr.len(), 1, "{args:?}: {stderr:?}");
    stderr.into_iter().next().unwrap()
}

/// The ID of the `ok <ID> ...` line among `printed`.
fn ok_id(printed: &[String]) -> String {
    printed
        .iter()
        .find_map(|line| line.strip_prefix("ok "))
        .and_then(|rest| rest.split(' ').next())
        .unwrap_or_else(|| panic!("no ok line in {printed:?}"))
        .to_owned()
}

/// The value of the field `name=<VALUE>` of `line`.
fn field<'a>(line: &'a str, name: &str) -> &'a str {
    let prefix = format!("{name}=");
    line.split(' ')
        .find_map(|part| part.strip_prefix(prefix.as_str()))
        .unwrap_or_else(|| panic!("no {name} in {line}"))
}

/// A workspace with an open session, made with the client on `state_dir`.
struct Desk {
    workspace_id: String,
    session_id: String,
}

impl Desk {
    fn open(state_dir: &Path) -> Self {
        let target = local(state_dir);
        let workspace_id = ok_id(&success(&target, &["workspace", "create", "terminals"]));
        let session_id = ok_id(&success(&target, &["session", "create", &workspace_id]));
        Self {
            workspace_id,
            session_id,
        }
    }

    /// Creates a `/bin/sh -c script` terminal of `rows` by `cols` in `dir`
    /// with [`PATH`], and answers its ID and the lines `create` printed.
    fn create(
        &self,
        target: &[&str],
        dir: &Path,
        rows: u16,
        cols: u16,
        script: &str,
    ) -> (String, Vec<String>) {
        let printed = success(
            target,
            &[
                "terminal",
                "create",
                &self.session_id,
                "--cwd",
                dir.to_str().unwrap(),
                "--env",
                PATH,
                "--rows",
                &rows.to_string(),
                "--cols",
                &cols.to_string(),
                "--",
                "/bin/sh",
                "-c",
                script,
            ],
        );
        let id = ok_id(&printed);
        assert!(id.starts_with("blk_"), "{printed:?}");
        (id, printed)
    }
}

/// The terminal line `terminal show` prints for `id`.
fn show(target: &[&str], id: &str) -> String {
    let printed = success(target, &["terminal", "show", id]);
    assert_eq!(printed.len(), 1, "{printed:?}");
    printed.into_iter().next().unwrap()
}

/// The terminal line of `id` once its state is `state`.
fn show_once(target: &[&str], id: &str, state: &str) -> String {
    poll(&format!("terminal {id} reaching {state}"), || {
        let line = show(target, id);
        (field(&line, "state") == state).then_some(line)
    })
}

/// The header and the rows `terminal snapshot` prints for `id`, with
/// `extra` arguments.
fn snapshot(target: &[&str], id: &str, extra: &[&str]) -> (String, Vec<String>) {
    let mut args = vec!["terminal", "snapshot", id];
    args.extend_from_slice(extra);
    let mut printed = success(target, &args).into_iter();
    let header = printed.next().expect("a header line");
    (header, printed.collect())
}

/// The bytes of a child's stdout, read on a thread.
fn bytes_of(child: &mut Child) -> Receiver<Vec<u8>> {
    let mut stdout = child.stdout.take().unwrap();
    let (sender, chunks) = mpsc::channel();
    thread::spawn(move || {
        let mut buffer = [0_u8; 4096];
        loop {
            match stdout.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    if sender.send(buffer[..read].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    chunks
}

/// Reads `chunks` until what it read holds `marker`, and answers all of it.
fn read_until(chunks: &Receiver<Vec<u8>>, marker: &[u8]) -> Vec<u8> {
    let mut seen = Vec::new();
    while !seen.windows(marker.len()).any(|window| window == marker) {
        match chunks.recv_timeout(DEADLINE) {
            Ok(chunk) => seen.extend(chunk),
            Err(error) => panic!(
                "no {:?} within {DEADLINE:?} ({error}) after {:?}",
                String::from_utf8_lossy(marker),
                String::from_utf8_lossy(&seen)
            ),
        }
    }
    seen
}

#[test]
fn the_help_lists_the_terminal_group_and_its_lines() {
    let help = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_noetaxis"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        text(&output.stdout)
    };
    let group = help(&["daemon", "--help"]);
    assert!(group.contains("terminal"), "{group}");
    assert!(group.contains("terminal blocks"), "{group}");

    let terminal = help(&["daemon", "terminal", "--help"]);
    for command in [
        "create", "show", "snapshot", "attach", "input", "resize", "signal",
    ] {
        assert!(terminal.contains(command), "{command}: {terminal}");
    }
    for part in [
        "terminal <ID> state=<running|exited|interrupted> exit=<code:N|signal:N|unknown|->",
        "reason=<process_exited|daemon_shutdown|daemon_restart|->",
        "output_offset=<N> persisted_offset=<N|-> dropped_output_bytes=<N> scrollback_rows=<N>",
        "policy_denied",
        "grant-terminal-input",
    ] {
        assert!(terminal.contains(part), "{part}: {terminal}");
    }
    let snapshot = help(&["daemon", "terminal", "snapshot", "--help"]);
    for part in [
        "screen <ID> state=<STATE> output_offset=<N> rows=<R> cols=<C> cursor=<ROW>,<COL>",
        "alternate=<true|false> history=<K>",
        "--styles",
        "--scrollback",
    ] {
        assert!(snapshot.contains(part), "{part}: {snapshot}");
    }
    let create = help(&["daemon", "terminal", "create", "--help"]);
    for part in [
        "--cwd",
        "--env <NAME[=VALUE]>",
        "--rows",
        "--cols",
        "--scrollback-bytes",
        "--idempotency-key",
        "-- <COMMAND>...",
    ] {
        assert!(create.contains(part), "{part}: {create}");
    }
    let attach = help(&["daemon", "terminal", "attach", "--help"]);
    for part in [
        "--until-offset",
        "--read-only",
        "resnapshot_required",
        "Ctrl-]",
    ] {
        assert!(attach.contains(part), "{part}: {attach}");
    }
    let input = help(&["daemon", "terminal", "input", "--help"]);
    for part in ["--stdin", "--escapes", "\\xHH", "ok <ID> written=<N>"] {
        assert!(input.contains(part), "{part}: {input}");
    }
    let follow = help(&["daemon", "follow", "--help"]);
    assert!(follow.contains("terminal.exited"), "{follow}");
    assert!(follow.contains("size=<ROWS>x<COLS>"), "{follow}");
}

#[test]
fn terminals_are_created_typed_into_resized_signalled_and_shown_with_their_events() {
    let Some(binary) = noetaxisd() else { return };
    let dir = scratch("drive");
    let state = dir.join("state");
    let daemon = Daemon::start(&binary, &state, &[]);
    let target = local(&state);
    let desk = Desk::open(&state);
    let mut printed = Vec::new();

    // Created running at its size, with a generated key printed first.
    let echo = "printf 'ready\\n'; while read line; do printf 'got:%s\\n' \"$line\"; done";
    let (echo_id, created) = desk.create(&target, &dir, 10, 40, echo);
    assert_eq!(created.len(), 3, "{created:?}");
    assert!(created[0].starts_with("idempotency-key "), "{created:?}");
    assert!(
        created[1].starts_with(&format!("ok {echo_id} seq=")),
        "{created:?}"
    );
    assert!(
        created[2].starts_with(&format!(
            "terminal {echo_id} state=running exit=- reason=- size=10x40 output_offset="
        )),
        "{created:?}"
    );
    assert_eq!(field(&created[2], "session"), desk.session_id);
    assert!(created[2].ends_with(" command=/bin/sh"), "{created:?}");
    printed.extend(created);

    // A create sent again with its key answers the first terminal.
    let keyed = |key: &str| {
        success(
            &target,
            &[
                "terminal",
                "create",
                &desk.session_id,
                "--idempotency-key",
                key,
                "--",
                "/bin/sh",
                "-c",
                "read never",
            ],
        )
    };
    let first = keyed("create-once");
    assert_eq!(first.len(), 2, "{first:?}");
    let again = keyed("create-once");
    assert_eq!(again[0], first[0]);
    assert!(
        field(&again[1], "size") == "24x80" && again[1].contains(" command=/bin/sh"),
        "{again:?}"
    );

    // Input is written as typed, and the next snapshot shows its echo.
    poll("the ready line", || {
        snapshot(&target, &echo_id, &[])
            .1
            .contains(&"ready".to_owned())
            .then_some(())
    });
    let typed = success(&target, &["terminal", "input", &echo_id, "-e", "hello\\r"]);
    assert_eq!(typed.len(), 2, "{typed:?}");
    assert!(typed[0].starts_with("idempotency-key "), "{typed:?}");
    assert_eq!(typed[1], format!("ok {echo_id} written=6"));
    let rows = poll("the echo of the input", || {
        let (_, rows) = snapshot(&target, &echo_id, &[]);
        rows.contains(&"got:hello".to_owned()).then_some(rows)
    });
    assert_eq!(rows.len(), 10, "{rows:?}");
    printed.extend(typed);

    // A resize shows in the next snapshot's header and records an event; the
    // same size again changes nothing.
    let resized = success(&target, &["terminal", "resize", &echo_id, "12", "50"]);
    assert!(
        resized[0].starts_with(&format!("ok {echo_id} seq=")),
        "{resized:?}"
    );
    assert_eq!(field(&resized[1], "size"), "12x50");
    let (header, rows) = snapshot(&target, &echo_id, &[]);
    assert!(
        header.starts_with(&format!("screen {echo_id} state=running output_offset=")),
        "{header}"
    );
    assert_eq!(
        (field(&header, "rows"), field(&header, "cols")),
        ("12", "50")
    );
    assert_eq!(field(&header, "history"), "0");
    assert_eq!(rows.len(), 12, "{rows:?}");
    let unchanged = success(&target, &["terminal", "resize", &echo_id, "12", "50"]);
    assert_eq!(unchanged[0], format!("ok {echo_id} unchanged"));
    printed.extend(resized);

    // A program that exits with status 7 shows it, keeps its screen and
    // refuses more input with one error line.
    let (exit_id, _) = desk.create(&target, &dir, 5, 20, "printf 'bye'; exit 7");
    let exited = show_once(&target, &exit_id, "exited");
    assert_eq!(field(&exited, "exit"), "code:7", "{exited}");
    assert_eq!(field(&exited, "reason"), "process_exited", "{exited}");
    let (header, rows) = snapshot(&target, &exit_id, &[]);
    assert_eq!(field(&header, "state"), "exited", "{header}");
    assert_eq!(rows[0], "bye");
    let refused = failure(&target, &["terminal", "input", &exit_id, "more"]);
    assert!(
        refused.starts_with("error: terminal_not_running: "),
        "{refused}"
    );
    printed.push(refused);

    // A signal ends a process, which shows the signal as its exit.
    let (sleep_id, _) = desk.create(&target, &dir, 5, 20, "exec sleep 600");
    let signalled = success(&target, &["terminal", "signal", &sleep_id, "terminate"]);
    assert!(
        signalled[0].starts_with("idempotency-key "),
        "{signalled:?}"
    );
    assert_eq!(signalled[1], format!("ok {sleep_id}"));
    assert!(
        signalled[2].starts_with(&format!("terminal {sleep_id} ")),
        "{signalled:?}"
    );
    let killed = show_once(&target, &sleep_id, "exited");
    assert_eq!(field(&killed, "exit"), "signal:15", "{killed}");
    assert_eq!(field(&killed, "reason"), "process_exited", "{killed}");
    printed.extend(signalled);

    // The workspace snapshot lists the terminals as blocks, and follow
    // prints the resize and both ends with their fields.
    let blocks = success(&target, &["snapshot", &desk.workspace_id]);
    for (id, state) in [
        (&echo_id, "running"),
        (&exit_id, "exited"),
        (&sleep_id, "exited"),
    ] {
        let prefix = format!("block {id} terminal {state} version=");
        assert!(
            blocks.iter().any(|line| line.starts_with(&prefix)),
            "{prefix}: {blocks:?}"
        );
    }
    let mut follow = command(&target, &["follow", &desk.workspace_id])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let followed = lines_of(&mut follow);
    let mut events = Vec::new();
    while !events
        .iter()
        .any(|line: &String| line.contains(&format!(" terminal.exited {sleep_id} ")))
    {
        events.push(next_line(&followed, "event"));
    }
    follow.kill().unwrap();
    follow.wait().unwrap();
    let event = |kind: &str, id: &str| {
        events
            .iter()
            .find(|line| line.contains(&format!(" {kind} {id}")))
            .unwrap_or_else(|| panic!("no {kind} of {id} in {events:?}"))
            .clone()
    };
    assert!(event("terminal.resized", &echo_id).ends_with(" size=12x50"));
    assert!(
        event("terminal.exited", &exit_id).ends_with(&format!(
            " state=exited exit=code:7 reason=process_exited output_offset={}",
            field(&exited, "output_offset")
        )),
        "{events:?}"
    );
    assert!(
        event("terminal.exited", &sleep_id)
            .contains(" state=exited exit=signal:15 reason=process_exited output_offset="),
        "{events:?}"
    );
    assert!(event("block.created", &echo_id).starts_with("event "));
    printed.extend(events);

    let unknown = failure(&target, &["terminal", "show", "blk_missing"]);
    assert!(
        unknown.starts_with("error: unknown_terminal: "),
        "{unknown}"
    );

    let token = daemon.token();
    for line in &printed {
        assert!(!line.contains(&token), "{line}");
    }
}

#[test]
fn a_snapshot_prints_the_full_screen_a_program_drew_after_its_attached_client_ended() {
    let Some(binary) = noetaxisd() else { return };
    let dir = scratch("screen");
    let state = dir.join("state");
    let daemon = Daemon::start(&binary, &state, &["--remote-listen", "127.0.0.1:0"]);
    let target = local(&state);
    let desk = Desk::open(&state);
    let (id, _) = desk.create(&target, &dir, 10, 40, FULL_SCREEN);
    let mut printed = Vec::new();

    // A client attaches, the program draws, and the client sees it drawn,
    // then ends.
    let mut attach = command(&target, &["terminal", "attach", &id])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let attached = bytes_of(&mut attach);
    success(&target, &["terminal", "input", &id, "--escapes", "\\r"]);
    let seen = read_until(&attached, PARKED);
    assert!(
        seen.windows(b"noetaxis".len()).any(|w| w == b"noetaxis"),
        "{:?}",
        String::from_utf8_lossy(&seen)
    );
    attach.kill().unwrap();
    attach.wait().unwrap();

    // With no client attached and nothing redrawn, the snapshot is the
    // screen the program drew, on its alternate screen with the cursor
    // where it parked it.
    let shown = show(&target, &id);
    assert_eq!(field(&shown, "state"), "running", "{shown}");
    let offset = field(&shown, "output_offset").to_owned();
    let (header, rows) = snapshot(&target, &id, &[]);
    assert_eq!(
        header,
        format!(
            "screen {id} state=running output_offset={offset} rows=10 cols=40 cursor=5,11 \
             alternate=true history=0"
        )
    );
    assert_eq!(rows, full_screen_rows());
    let (styled_header, styled) = snapshot(&target, &id, &["--styles"]);
    assert_eq!(styled_header, header);
    assert_eq!(styled[1], "    noetaxis");
    assert_eq!(styled[2], "  \u{1b}[0;1;38;5;1mred\u{1b}[0m");
    assert_eq!(styled[4], "         \u{1b}[0;7mrev\u{1b}[0m");
    assert_eq!(styled[9], rows[9]);
    printed.push(header.clone());
    printed.extend(rows.iter().cloned());

    // Attaching up to the current offset repaints that screen and stops.
    let repainted = command(
        &target,
        &["terminal", "attach", &id, "--until-offset", &offset],
    )
    .stdin(Stdio::null())
    .output()
    .unwrap();
    assert_eq!(repainted.status.code(), Some(0), "{repainted:?}");
    assert!(repainted.stderr.is_empty(), "{repainted:?}");
    let painted = String::from_utf8_lossy(&repainted.stdout).into_owned();
    assert!(painted.starts_with("\u{1b}[?1049h"), "{painted:?}");
    assert!(painted.contains("noetaxis"), "{painted:?}");
    assert!(painted.ends_with("\u{1b}[6;12H"), "{painted:?}");

    // An enrolled device prints the same screen with its credential file.
    let payload = daemon.admin(&["device", "token", "--ttl", "10m"]);
    let file = dir.join("phone.json");
    let phone = ["--device", file.to_str().unwrap()];
    let enrolled = success(&phone, &["enroll", &payload[0], "--name", "phone"]);
    let device_id = enrolled[0].strip_prefix("ok ").unwrap().to_owned();
    assert!(device_id.starts_with("dev_"), "{enrolled:?}");
    let credential: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    let secret = credential["secret"].as_str().unwrap().to_owned();
    assert_eq!(snapshot(&phone, &id, &[]), (header.clone(), rows.clone()));
    let on_phone = show(&phone, &id);
    assert!(
        on_phone.starts_with(&format!("terminal {id} state=running ")),
        "{on_phone}"
    );
    assert_eq!(field(&on_phone, "output_offset"), offset);

    // Without the terminal input grant, the device's input and creation are
    // refused with one error line, and nothing reaches the terminal.
    let refused = failure(&phone, &["terminal", "input", &id, "--escapes", "\\r"]);
    assert!(refused.starts_with("error: policy_denied: "), "{refused}");
    let created = failure(
        &phone,
        &[
            "terminal",
            "create",
            &desk.session_id,
            "--",
            "/bin/sh",
            "-c",
            "exit 0",
        ],
    );
    assert!(created.starts_with("error: policy_denied: "), "{created}");
    assert_eq!(field(&show(&target, &id), "output_offset"), offset);
    assert_eq!(snapshot(&target, &id, &[]), (header, rows));
    printed.extend([refused, created]);

    // The local owner's line ends the program, which leaves its screen.
    success(&target, &["terminal", "input", &id, "--escapes", "\\r"]);
    let ended = show_once(&target, &id, "exited");
    assert_eq!(field(&ended, "exit"), "code:0", "{ended}");
    let (_, rows) = snapshot(&target, &id, &[]);
    assert!(rows.contains(&"bye".to_owned()), "{rows:?}");

    let token = daemon.token();
    for line in &printed {
        assert!(!line.contains(&token), "{line}");
        assert!(!line.contains(&secret), "{line}");
    }
}
