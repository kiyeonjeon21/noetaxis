//! `noetaxis daemon agent` end to end: the built `noetaxis` binary creates
//! Agent blocks on a real `noetaxisd run` whose Claude Code is the fake of
//! the daemon's tests (crates/noetaxis-daemon/examples/fake_claude.rs),
//! sends them messages, resumes them, shows them and prints and follows
//! their transcripts, once as a local client over the loopback listener and
//! once as an enrolled device over the TLS remote listener, and checks every
//! printed line against the turns the fake played and the block as the
//! protocol serves it.
//! It also checks the event lines `noetaxis daemon follow` prints for the
//! Agent block events, the block line of `attach`, and that `noetaxis daemon
//! --help` and `noetaxis daemon agent --help` list the commands.
//!
//! The daemon is the `noetaxisd` binary next to the `noetaxis` binary under
//! test, and the fake the example `fake_claude` beside them, which `cargo
//! test --workspace` builds.
//! When either is absent, as in `cargo test -p noetaxis-cli` alone, these
//! tests skip with a notice, and they fail instead when `CI` is set.
//! The fake is linked and driven by tests/mcp_support/agents.rs.
//!
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, listening on ports the operating system chose, so
//! copies of this binary run side by side.
//! No fixed sleep gates an assertion: every wait is for the readiness line,
//! an output line, an exit, or a block's transcript polled every
//! [`POLL_INTERVAL`] until [`DEADLINE`]; a running turn is held by a `wait`
//! step of the fake until the test tells it to go on.

#[path = "../../noetaxis-daemon/tests/scratch_support/mod.rs"]
mod scratch_support;

#[path = "mcp_support/agents.rs"]
mod agent_support;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::Once;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use agent_support::{FakeClaude, create_agent, request};
use scratch_support::Scratch;
use serde_json::{Value, json};

/// The tests' name in a skip notice.
const SUITE: &str = "Agent block client";

/// How long a test waits for a line, an answer or an exit before it fails.
const DEADLINE: Duration = Duration::from_secs(120);

/// How long a poll of a transcript pauses before it reads it again.
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// The Claude Code session ID the fake reports.
const SESSION: &str = "7c4e2a1b-9d3f-4b8a-a6c5-0e1f2d3c4b5a";

/// The ID of no Agent block, in the shape of a block ID.
const UNKNOWN_BLOCK: &str = "blk_01jfz8m7r1n5c2h3k4p5q6r7sa";

/// The `noetaxisd` binary next to the `noetaxis` binary under test, or `None`
/// when it is absent outside CI.
fn noetaxisd() -> Option<PathBuf> {
    let path = Path::new(env!("CARGO_BIN_EXE_noetaxis")).with_file_name("noetaxisd");
    if path.is_file() {
        return Some(path);
    }
    if std::env::var_os("CI").is_some_and(|value| !value.is_empty()) {
        panic!(
            "{} is not built, and CI is set, so the {SUITE} tests cannot be skipped; run them \
             with `cargo test --workspace`, which builds noetaxisd",
            path.display()
        );
    }
    // Written to the stderr handle rather than with eprintln!, which the test
    // harness captures, so the notice shows in a normal `cargo test` run.
    static NOTICE: Once = Once::new();
    NOTICE.call_once(|| {
        let notice = format!(
            "notice: {} is not built, so the {SUITE} tests are skipped; run them with `cargo \
             test --workspace`\n",
            path.display()
        );
        std::io::stderr().write_all(notice.as_bytes()).unwrap();
    });
    None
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

/// Waits for `child` to exit within [`DEADLINE`] and answers its output.
fn finished(mut child: Child, what: &str) -> Output {
    let started = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if started.elapsed() >= DEADLINE {
            let _ = child.kill();
            panic!("{what} did not end within {DEADLINE:?}");
        }
        thread::sleep(POLL_INTERVAL);
    }
    child.wait_with_output().unwrap()
}

/// A `noetaxisd run` child whose Claude Code is a fake, killed and waited
/// for when dropped.
struct Daemon {
    child: Child,
    binary: PathBuf,
    state_dir: PathBuf,
    /// The local listener's address.
    address: String,
}

impl Daemon {
    /// Starts `noetaxisd run` on `state_dir` with an ephemeral loopback port,
    /// `fake` as its Claude Code and the extra `run` arguments `args`, and
    /// waits for its readiness line; with `--remote-listen`, the remote line
    /// before it is skipped.
    fn start(binary: &Path, state_dir: &Path, fake: &FakeClaude, args: &[&str]) -> Self {
        let mut child = Command::new(binary)
            .arg("--state-dir")
            .arg(state_dir)
            .args([
                "run",
                "--listen",
                "127.0.0.1:0",
                "--claude-code",
                fake.path(),
            ])
            .args(args)
            .env_remove("NOETAXIS_STATE_DIR")
            .env_remove("NOETAXIS_EVENT_RETENTION")
            .env_remove("NOETAXIS_EVENT_BUFFER")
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
        let address = readiness
            .strip_prefix("noetaxisd ready ")
            .and_then(|rest| {
                rest.split(' ')
                    .find_map(|field| field.strip_prefix("listen="))
            })
            .unwrap_or_else(|| panic!("not a readiness line: {readiness}"))
            .to_owned();
        Self {
            child,
            binary: binary.to_path_buf(),
            state_dir: state_dir.to_path_buf(),
            address,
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

    /// The local token the daemon minted.
    fn token(&self) -> String {
        fs::read_to_string(self.state_dir.join("local-token"))
            .unwrap()
            .trim_end()
            .to_owned()
    }

    /// `GET path` on the local listener, which must succeed.
    fn get(&self, path: &str) -> Value {
        let (status, body) = request(&self.address, &self.token(), "GET", path, None, None);
        assert_eq!(status, 200, "{path}: {body}");
        body
    }

    /// The Agent block `id` as the protocol serves it.
    fn agent(&self, id: &str) -> Value {
        self.get(&format!("/v1/agent-blocks/{id}"))["agent"].clone()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The command `noetaxis daemon <target> <args>`, with neither
/// `NOETAXIS_STATE_DIR` nor `NOETAXIS_DEVICE` set and its stdin empty.
fn command(target: &[String], args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_noetaxis"));
    command
        .arg("daemon")
        .args(target)
        .args(args)
        .env_remove("NOETAXIS_STATE_DIR")
        .env_remove("NOETAXIS_DEVICE")
        .stdin(Stdio::null());
    command
}

/// The stdout lines of a client command that must succeed without writing
/// to stderr.
fn success(target: &[String], args: &[&str]) -> Vec<String> {
    let output = command(target, args).output().unwrap();
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{args:?}: {stderr}");
    assert!(stderr.is_empty(), "{args:?}: {stderr}");
    lines(&output.stdout)
}

/// The one stderr line of a client command that must fail with status 1 and
/// print nothing on stdout but the line of a generated idempotency key.
fn failure(target: &[String], args: &[&str]) -> String {
    let output = command(target, args).output().unwrap();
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

/// Checks that `printed` is the line of a generated idempotency key and the
/// line of a request that started a turn of `id`, and answers its sequence
/// number.
fn started(printed: &[String], id: &str) -> u64 {
    let [key, ok] = printed else {
        panic!("two lines: {printed:?}");
    };
    let key = key.strip_prefix("idempotency-key ").unwrap();
    assert_eq!(key.len(), 32, "{printed:?}");
    started_line(ok, id)
}

/// Checks that `line` is `ok <ID> seq=<N> state=running` and answers `N`.
fn started_line(line: &str, id: &str) -> u64 {
    let seq = line
        .strip_prefix(&format!("ok {id} seq="))
        .and_then(|rest| rest.strip_suffix(" state=running"))
        .unwrap_or_else(|| panic!("not a started line of {id}: {line}"));
    seq.parse().unwrap()
}

/// The one agent line `agent show` prints for `id`.
fn show(target: &[String], id: &str) -> String {
    let printed = success(target, &["agent", "show", id]);
    assert_eq!(printed.len(), 1, "{printed:?}");
    printed.into_iter().next().unwrap()
}

/// The agent line the protocol's record `agent` prints as, built from the
/// record's fields by this test.
fn expected_agent_line(agent: &Value) -> String {
    let or_dash = |value: &Value| value.as_str().unwrap_or("-").to_owned();
    let mut line = format!(
        "agent {} state={} reason={} claude_code_session={} transcript_len={} session={} \
         last_turn={}",
        agent["id"].as_str().unwrap(),
        agent["state"].as_str().unwrap(),
        or_dash(&agent["state_reason"]),
        or_dash(&agent["claude_code_session_id"]),
        agent["transcript_len"],
        agent["session_id"].as_str().unwrap(),
        or_dash(&agent["last_turn"]["outcome"]),
    );
    let turn = &agent["last_turn"];
    if !turn.is_null() {
        line.push_str(&format!(
            " duration_ms={} truncated={} result={}",
            turn["duration_ms"],
            turn["text"]["truncated"],
            turn["text"]["text"].as_str().unwrap()
        ));
    }
    line
}

/// The step of the fake that writes Claude Code's `system` line of subtype
/// `init`.
fn init() -> Value {
    json!({ "emit": {
        "type": "system",
        "subtype": "init",
        "session_id": SESSION,
        "tools": ["Bash", "Read"],
        "mcp_servers": [{"name": "noetaxis", "status": "connected"}],
    }})
}

/// The step of the fake that writes an `assistant` line with `text`.
fn say(text: &str) -> Value {
    json!({ "emit": {
        "type": "assistant",
        "session_id": SESSION,
        "message": {"role": "assistant", "content": [{"type": "text", "text": text}]},
    }})
}

/// The step of the fake that writes a successful `result` line with `text`.
fn result(text: &str) -> Value {
    json!({ "emit": {
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "duration_ms": 1234,
        "result": text,
        "session_id": SESSION,
    }})
}

/// The turns the fake plays, one per start: the first turn of the block,
/// held before its answer until the test tells `first`; the turn of a
/// message; a turn held until `third` that ends without a result; and the
/// turn of a resume, which every later start plays too.
fn turns() -> Vec<Value> {
    vec![
        json!({ "steps": [
            init(),
            say("Counting the regions."),
            { "emit": {
                "type": "assistant",
                "session_id": SESSION,
                "message": {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {"file_path": "regions.csv"}},
                ]},
            }},
            { "emit": {
                "type": "user",
                "session_id": SESSION,
                "message": {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_1", "content": "north\nsouth\neast"},
                ]},
            }},
            { "wait": "first" },
            say("There are 3 regions."),
            result("There are 3 regions."),
        ]}),
        json!({ "steps": [init(), say("By month: 12."), result("By month: 12.")] }),
        json!({ "steps": [init(), { "wait": "third" }], "exit_code": 1 }),
        json!({ "steps": [init(), result("Resumed.")] }),
    ]
}

/// One daemon whose Claude Code is the fake, with a workspace and an open
/// session made by the local client, and the target arguments of the client
/// that drives the Agent blocks.
struct Fixture {
    daemon: Daemon,
    fake: FakeClaude,
    /// The client's target arguments: `--state-dir` or `--device` and its
    /// value.
    target: Vec<String>,
    /// The principal the daemon records for the client, as a line prints it.
    principal: String,
    workspace_id: String,
    session_id: String,
    // Dropped last, so the daemon stops before its directory goes.
    _dir: Scratch,
}

impl Fixture {
    /// The fixture of `test`, driven as an enrolled device over the remote
    /// listener when `remote`, else as the local owner; `None` when the
    /// tests skip.
    fn start(test: &str, remote: bool) -> Option<Self> {
        let binary = noetaxisd()?;
        let dir = scratch_support::scratch("noetaxis-cli-daemon-agent", test);
        fs::create_dir(&dir).unwrap();
        let fake = FakeClaude::install(&dir.join("fake"), SUITE)?;
        fake.play(&turns());
        let state = dir.join("state");
        let extra: &[&str] = if remote {
            &["--remote-listen", "127.0.0.1:0"]
        } else {
            &[]
        };
        let daemon = Daemon::start(&binary, &state, &fake, extra);
        let local = vec!["--state-dir".to_owned(), state.to_str().unwrap().to_owned()];
        let workspace_id = ok_id(&success(&local, &["workspace", "create", "agents"]));
        let session_id = ok_id(&success(&local, &["session", "create", &workspace_id]));
        let (target, principal) = if remote {
            let payload = daemon.admin(&["device", "token", "--ttl", "10m"]);
            let file = dir.join("phone.json");
            let phone = vec!["--device".to_owned(), file.to_str().unwrap().to_owned()];
            let enrolled = success(&phone, &["enroll", &payload[0], "--name", "phone"]);
            let device_id = enrolled[0].strip_prefix("ok ").unwrap().to_owned();
            assert!(device_id.starts_with("dev_"), "{enrolled:?}");
            (phone, format!("device:{device_id}"))
        } else {
            (local, "local_owner".to_owned())
        };
        Some(Self {
            daemon,
            fake,
            target,
            principal,
            workspace_id,
            session_id,
            _dir: dir,
        })
    }

    /// The stdout lines of `noetaxis daemon <target> <args>`, which must
    /// succeed.
    fn success(&self, args: &[&str]) -> Vec<String> {
        success(&self.target, args)
    }

    /// The stderr line of `noetaxis daemon <target> <args>`, which must fail.
    fn failure(&self, args: &[&str]) -> String {
        failure(&self.target, args)
    }

    /// `agent transcript <id> --after <after> --follow`, started.
    fn follow(&self, id: &str, after: u64) -> Child {
        command(
            &self.target,
            &[
                "agent",
                "transcript",
                id,
                "--after",
                &after.to_string(),
                "--follow",
            ],
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
    }

    /// The item lines `agent transcript <id> --after <after> --follow`
    /// printed, once it ended by itself with status 0.
    fn followed(&self, id: &str, after: u64) -> Vec<String> {
        let output = finished(self.follow(id, after), "transcript --follow");
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert_eq!(text(&output.stderr), "");
        lines(&output.stdout)
    }

    /// Waits until the transcript of `id` holds `len` items.
    fn wait_for_items(&self, id: &str, len: u64) {
        poll(&format!("{len} items in the transcript of {id}"), || {
            (self.daemon.agent(id)["transcript_len"] == len).then_some(())
        });
    }

    /// The arguments of every start of the fake.
    fn starts(&self) -> Vec<Vec<String>> {
        fs::read_to_string(self.fake.file(".invocations"))
            .unwrap()
            .lines()
            .map(|line| {
                let invocation: Value = serde_json::from_str(line).unwrap();
                invocation["args"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|arg| arg.as_str().unwrap().to_owned())
                    .collect()
            })
            .collect()
    }
}

/// Whether `args` resume the Claude Code session [`SESSION`].
fn resumes(args: &[String]) -> bool {
    args.windows(2).any(|pair| pair == ["--resume", SESSION])
}

/// Drives every `agent` command of the client of `fixture` through the
/// life of an Agent block, and checks what each prints.
fn drive(fixture: &Fixture) {
    let me = &fixture.principal;
    let mut events = command(
        &fixture.target,
        &["follow", &fixture.workspace_id, "--after", "0"],
    )
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .spawn()
    .unwrap();
    let event_lines = lines_of(&mut events);

    // create: a generated key and the started line.
    let created = fixture.success(&[
        "agent",
        "create",
        &fixture.session_id,
        "--message",
        "How many regions?",
    ]);
    let id = ok_id(&created);
    assert!(id.starts_with("blk_"), "{created:?}");
    started(&created, &id);

    // show while the first turn runs, held before its answer.
    fixture.wait_for_items(&id, 5);
    let running = show(&fixture.target, &id);
    assert_eq!(
        running,
        format!(
            "agent {id} state=running reason=- claude_code_session={SESSION} transcript_len=5 \
             session={} last_turn=-",
            fixture.session_id
        )
    );
    assert_eq!(running, expected_agent_line(&fixture.daemon.agent(&id)));

    // transcript --follow prints what is recorded, keeps following the
    // running turn, and ends by itself once the turn ended.
    let mut follower = fixture.follow(&id, 0);
    let followed = lines_of(&mut follower);
    let first: Vec<String> = (0..5).map(|_| next_line(&followed, "item")).collect();
    assert_eq!(
        first,
        [
            format!("item 1 user_message sender={me} truncated=false text=How many regions?"),
            "item 2 progress truncated=false text=session started".to_owned(),
            "item 3 assistant_message truncated=false text=Counting the regions.".to_owned(),
            "item 4 tool_call tool_use=toolu_1 tool=Read truncated=false \
             input={\"file_path\":\"regions.csv\"}"
                .to_owned(),
            "item 5 tool_result tool_use=toolu_1 is_error=false truncated=false \
             content=north\\nsouth\\neast"
                .to_owned(),
        ]
    );
    assert!(follower.try_wait().unwrap().is_none(), "follow ended early");
    fixture.fake.tell("first");
    let output = finished(follower, "transcript --follow");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(text(&output.stderr), "");
    // Its output ended with it.
    let rest: Vec<String> = followed.iter().collect();
    assert_eq!(
        rest,
        [
            "item 6 assistant_message truncated=false text=There are 3 regions.",
            "item 7 turn_result outcome=success duration_ms=1234 truncated=false \
             text=There are 3 regions.",
        ]
    );

    // show once the turn ended, as the protocol serves the block.
    let idle = show(&fixture.target, &id);
    assert_eq!(
        idle,
        format!(
            "agent {id} state=idle reason=turn_completed claude_code_session={SESSION} \
             transcript_len=7 session={} last_turn=success duration_ms=1234 truncated=false \
             result=There are 3 regions.",
            fixture.session_id
        )
    );
    assert_eq!(idle, expected_agent_line(&fixture.daemon.agent(&id)));

    // send with a key of its own: the same line again on a retry, which
    // starts nothing.
    let send = [
        "agent",
        "send",
        &id,
        "--message",
        "And by month?",
        "--idempotency-key",
        "send-by-month",
    ];
    let sent = fixture.success(&send);
    let [line] = sent.as_slice() else {
        panic!("one line: {sent:?}");
    };
    started_line(line, &id);
    assert_eq!(
        fixture.followed(&id, 7),
        [
            format!("item 8 user_message sender={me} truncated=false text=And by month?"),
            "item 9 progress truncated=false text=session started".to_owned(),
            "item 10 assistant_message truncated=false text=By month: 12.".to_owned(),
            "item 11 turn_result outcome=success duration_ms=1234 truncated=false \
             text=By month: 12."
                .to_owned(),
        ]
    );
    assert_eq!(fixture.success(&send), sent);
    let starts = fixture.starts();
    assert_eq!(starts.len(), 2, "{starts:?}");
    assert!(!resumes(&starts[0]) && resumes(&starts[1]), "{starts:?}");

    // A block whose turn runs takes no message and no resume.
    let third = fixture.success(&["agent", "send", &id, "--message", "Count again."]);
    started(&third, &id);
    let busy = fixture.failure(&["agent", "send", &id, "--message", "Hurry."]);
    assert!(busy.starts_with("error: agent_block_busy: "), "{busy}");
    let busy = fixture.failure(&["agent", "resume", &id]);
    assert!(busy.starts_with("error: agent_block_busy: "), "{busy}");
    // The turn ends without a result: the block failed, its last result
    // stays that of the turn before.
    fixture.fake.tell("third");
    assert_eq!(
        fixture.followed(&id, 11),
        [
            format!("item 12 user_message sender={me} truncated=false text=Count again."),
            "item 13 progress truncated=false text=session started".to_owned(),
        ]
    );
    let failed = show(&fixture.target, &id);
    assert_eq!(
        failed,
        format!(
            "agent {id} state=failed reason=process_failed claude_code_session={SESSION} \
             transcript_len=13 session={} last_turn=success duration_ms=1234 truncated=false \
             result=By month: 12.",
            fixture.session_id
        )
    );
    assert_eq!(failed, expected_agent_line(&fixture.daemon.agent(&id)));

    // resume without a message sends the default one.
    let resumed = fixture.success(&["agent", "resume", &id]);
    started(&resumed, &id);
    assert_eq!(
        fixture.followed(&id, 13),
        [
            format!(
                "item 14 user_message sender={me} truncated=false text=Continue from where you \
                 stopped."
            ),
            "item 15 progress truncated=false text=session started".to_owned(),
            "item 16 turn_result outcome=success duration_ms=1234 truncated=false \
             text=Resumed."
                .to_owned(),
        ]
    );
    assert!(show(&fixture.target, &id).starts_with(&format!(
        "agent {id} state=idle reason=turn_completed claude_code_session={SESSION} \
         transcript_len=16 "
    )));
    let starts = fixture.starts();
    assert_eq!(starts.len(), 4, "{starts:?}");
    assert!(starts[1..].iter().all(|args| resumes(args)), "{starts:?}");
    // A block that is idle is not resumed.
    let refused = fixture.failure(&["agent", "resume", &id]);
    assert!(
        refused.starts_with("error: agent_block_not_resumable: "),
        "{refused}"
    );

    // transcript without --follow prints every item, or those after --after,
    // and a block that runs no turn ends --follow at once.
    let whole = fixture.success(&["agent", "transcript", &id]);
    assert_eq!(whole.len(), 16, "{whole:?}");
    for (index, line) in whole.iter().enumerate() {
        assert!(line.starts_with(&format!("item {} ", index + 1)), "{line}");
    }
    assert_eq!(
        fixture.success(&["agent", "transcript", &id, "--after", "13"]),
        whole[13..]
    );
    assert_eq!(fixture.followed(&id, 0), whole);
    assert_eq!(
        fixture.success(&["agent", "transcript", &id, "--after", "16"]),
        Vec::<String>::new()
    );

    // A block another client created, through the protocol as the local
    // owner, is shown and read the same way.
    let other = create_agent(
        &fixture.daemon.address,
        &fixture.daemon.token(),
        &fixture.session_id,
        "Anything else?",
    );
    assert_eq!(
        fixture.followed(&other, 0),
        [
            "item 1 user_message sender=local_owner truncated=false text=Anything else?",
            "item 2 progress truncated=false text=session started",
            "item 3 turn_result outcome=success duration_ms=1234 truncated=false text=Resumed.",
        ]
    );
    assert_eq!(
        show(&fixture.target, &other),
        expected_agent_line(&fixture.daemon.agent(&other))
    );

    // An unknown block is refused with its code.
    for args in [
        vec!["agent", "show", UNKNOWN_BLOCK],
        vec!["agent", "transcript", UNKNOWN_BLOCK],
        vec!["agent", "send", UNKNOWN_BLOCK, "--message", "Hi."],
    ] {
        let refused = fixture.failure(&args);
        assert!(
            refused.starts_with("error: unknown_agent_block: "),
            "{args:?}: {refused}"
        );
    }

    // follow printed the Agent block events with their fields, up to the
    // end of the other block's turn.
    let ended = format!(
        "agent.turn_ended {other} from=running state=idle reason=turn_completed \
         last_turn=success"
    );
    let mut followed_events = Vec::new();
    while !followed_events
        .last()
        .is_some_and(|line: &String| line.ends_with(&ended))
    {
        let line = next_line(&event_lines, "event");
        if let Some(rest) = line.strip_prefix("event ") {
            let (_, event) = rest.split_once(' ').unwrap();
            followed_events.push(event.to_owned());
        }
    }
    let _ = events.kill();
    let _ = events.wait();
    for wanted in [
        format!("block.created {id}"),
        format!("agent.item_appended {id} item=1 kind=user_message"),
        format!("agent.session_recorded {id} claude_code_session={SESSION}"),
        format!("agent.item_appended {id} item=4 kind=tool_call"),
        format!("agent.item_appended {id} item=7 kind=turn_result"),
        format!(
            "agent.turn_ended {id} from=running state=idle reason=turn_completed \
             last_turn=success"
        ),
        format!("agent.turn_started {id} from=idle state=running"),
        format!(
            "agent.turn_ended {id} from=running state=failed reason=process_failed last_turn=-"
        ),
        format!("agent.turn_started {id} from=failed state=running"),
        ended,
    ] {
        assert!(
            followed_events
                .iter()
                .any(|line| line == &wanted || line.starts_with(&format!("{wanted} "))),
            "{wanted}: {followed_events:#?}"
        );
    }

    // attach lists both blocks as blocks of the type agent.
    let attached = fixture.success(&["attach", &fixture.session_id]);
    for block in [&id, &other] {
        assert!(
            attached
                .iter()
                .any(|line| line.starts_with(&format!("block {block} agent idle version="))),
            "{attached:?}"
        );
    }
}

#[test]
fn the_help_lists_the_agent_commands_and_their_lines() {
    let help = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_noetaxis"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        text(&output.stdout)
    };
    let group = help(&["daemon", "--help"]);
    assert!(group.contains("  agent "), "{group}");
    assert!(group.contains("Agent blocks"), "{group}");

    let agent = help(&["daemon", "agent", "--help"]);
    for command in ["create", "send", "resume", "show", "transcript"] {
        assert!(
            agent.contains(&format!("  {command} ")),
            "{command}: {agent}"
        );
    }
    for part in [
        "ok <ID> seq=<N> state=running",
        "agent <ID> state=<running|idle|failed|interrupted>",
        "reason=<turn_completed|process_failed|daemon_shutdown|daemon_restart|->",
        "claude_code_session=<ID|-> transcript_len=<N> session=<SESSION_ID>",
        "last_turn=<success|error|->",
        "item <INDEX> <KIND>",
    ] {
        assert!(agent.contains(part), "{part}: {agent}");
    }
    let create = help(&["daemon", "agent", "create", "--help"]);
    for part in [
        "<SESSION_ID>",
        "--message <TEXT>",
        "--idempotency-key",
        "agent_spawn_failed",
    ] {
        assert!(create.contains(part), "{part}: {create}");
    }
    let send = help(&["daemon", "agent", "send", "--help"]);
    assert!(send.contains("agent_block_busy"), "{send}");
    let resume = help(&["daemon", "agent", "resume", "--help"]);
    assert!(resume.contains("agent_block_not_resumable"), "{resume}");
    let transcript = help(&["daemon", "agent", "transcript", "--help"]);
    for part in [
        "--after <N>",
        "--follow",
        "user_message",
        "permission_outcome",
    ] {
        assert!(transcript.contains(part), "{part}: {transcript}");
    }
    let follow = help(&["daemon", "follow", "--help"]);
    for part in ["agent.item_appended", "item=<INDEX> kind=<KIND>"] {
        assert!(follow.contains(part), "{part}: {follow}");
    }
}

#[test]
fn agent_blocks_are_created_messaged_resumed_shown_and_followed_as_a_local_client() {
    let Some(fixture) = Fixture::start("local", false) else {
        return;
    };
    drive(&fixture);
}

#[test]
fn agent_blocks_are_created_messaged_resumed_shown_and_followed_as_an_enrolled_device() {
    let Some(fixture) = Fixture::start("device", true) else {
        return;
    };
    assert!(fixture.principal.starts_with("device:dev_"));
    drive(&fixture);
}
