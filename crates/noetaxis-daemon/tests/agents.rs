//! Agent blocks of a real `noetaxisd run` whose Claude Code is the fake
//! executable of `examples/fake_claude.rs`, replaying lines each test
//! writes in the shapes of Claude Code's stream-json output: the arguments
//! the fake receives for a first and a resumed turn, the bounds and flags
//! of oversize texts and unreadable lines, a daemon that reads and writes
//! nothing of Claude Code's own configuration, a message from an enrolled
//! device over the remote listener that resumes the session as that
//! device, a client that comes later and finds the block in its snapshot
//! and attach, the answers of the permission request route by the
//! workspace's allow list, replayed by their key, and its refusals, and the
//! refusals that start no process.
//! The permission requests here are sent by the test itself; the tests of
//! `noetaxis-cli` (tests/daemon_agent_permissions.rs) send them through the
//! MCP server the adapter's configuration launches.
//!
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, on ports the operating system chose, with a fake
//! of its own; every wait is for an event or a response, never for a fixed
//! time.

mod daemon_support;

#[path = "daemon_support/agents.rs"]
mod agent_support;

#[path = "daemon_support/remote.rs"]
mod remote_support;

mod scratch_support;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use noetaxis_protocol::local::{self, bearer};
use noetaxis_protocol::{
    AgentPermissionOutcome, AgentPermissionResponse, AgentState, AgentStateReason,
    AgentTranscriptEntry, AgentTranscriptItem, AgentTurnOutcome, ApprovalAction, ApprovalDecider,
    ApprovalState, AttachResponse, BoundedText, CreateAgentBlockResponse, DEFAULT_RESUME_MESSAGE,
    DecideApprovalResponse, ErrorCode, EventType, InvalidLineReason, ListApprovalsResponse,
    MAX_AGENT_LINE_BYTES, MAX_AGENT_MESSAGE_BYTES, MAX_AGENT_TOOL_RESULT_BYTES, Principal,
    Snapshot,
};
use serde_json::{Value, json};

use agent_support::{
    Events, FakeClaude, Requests, appended, create, create_with, desk, init, key, message,
    message_with, result, resume, resume_with, show, text, tool_result, tool_use, transcript, turn,
};
use daemon_support::{Client, DEADLINE, Daemon, Reply, websocket_handshake};
use remote_support::{Follower, Received, RemoteDaemon, TlsClient};
use scratch_support::Scratch;

impl Requests for TlsClient {
    fn get(&mut self, path: &str) -> Reply {
        TlsClient::get(self, path)
    }

    fn post(&mut self, path: &str, key: Option<&str>, body: &str) -> Reply {
        TlsClient::post(self, path, key, body)
    }
}

/// The Claude Code session ID of the scenarios.
const SESSION: &str = "6e1f0a2b-3c4d-4e5f-9a8b-7c6d5e4f3a2b";

/// The flag that would skip Claude Code's permission checks, which the
/// adapter never passes; written in two halves so that no source of the
/// workspace holds it whole.
const SKIP_FLAG: &str = concat!("--dangerously", "-skip-permissions");

/// The flag that would allow skipping them.
const ALLOW_SKIP_FLAG: &str = concat!("--allow-dangerously", "-skip-permissions");

/// The permission modes the adapter never passes.
const FORBIDDEN_MODES: [&str; 3] = [concat!("bypass", "Permissions"), "acceptEdits", "auto"];

/// The variables the adapter gives Claude Code, when the daemon has them.
const ALLOWED_VARS: [&str; 12] = [
    "HOME",
    "PATH",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "LC_MESSAGES",
    "TZ",
    "CLAUDE_CONFIG_DIR",
];

/// A fresh directory for one test; its state directory is `state` inside
/// it, which does not exist yet, and its fake Claude Code lives in `bin`.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-agents", test);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// The arguments the fake recorded for one start.
fn arguments(invocation: &Value) -> Vec<String> {
    invocation["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|arg| arg.as_str().unwrap().to_owned())
        .collect()
}

/// Checks the arguments of one start of the fake against the adapter's
/// documented list, resuming `resume` when given, with the permission mode
/// `manual` exactly once and none of the flags or modes that skip Claude
/// Code's permission checks or accept tool calls without asking, and
/// answers the MCP
/// configuration file it names, which must lie in `state_dir`.
fn check_arguments(invocation: &Value, state_dir: &Path, resume: Option<&str>) -> PathBuf {
    let args = arguments(invocation);
    let config = PathBuf::from(&args[7]);
    let mut expected: Vec<String> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--mcp-config",
    ]
    .map(str::to_owned)
    .to_vec();
    expected.push(config.display().to_string());
    expected.extend(
        [
            "--strict-mcp-config",
            "--permission-mode",
            "manual",
            "--permission-prompt-tool",
            "mcp__noetaxis__permission_prompt",
        ]
        .map(str::to_owned),
    );
    if let Some(session) = resume {
        expected.extend(["--resume".to_owned(), session.to_owned()]);
    }
    assert_eq!(args, expected);
    assert!(
        config.starts_with(state_dir.join("agent-runs")),
        "{config:?}"
    );
    assert_eq!(
        config.extension().and_then(|ext| ext.to_str()),
        Some("json")
    );
    for arg in &args {
        assert_ne!(arg, SKIP_FLAG);
        assert_ne!(arg, ALLOW_SKIP_FLAG);
        assert!(!arg.starts_with("--permission-mode="), "{arg}");
        assert!(!FORBIDDEN_MODES.contains(&arg.as_str()), "{arg}");
    }
    let modes: Vec<&str> = args
        .windows(2)
        .filter(|pair| pair[0] == "--permission-mode")
        .map(|pair| pair[1].as_str())
        .collect();
    assert_eq!(modes, ["manual"]);
    config
}

/// The names of the environment the fake recorded for one start.
fn environment(invocation: &Value) -> BTreeMap<String, String> {
    invocation["env"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(name, value)| (name.clone(), value.as_str().unwrap().to_owned()))
        .collect()
}

/// Waits until `path` no longer exists.
fn wait_gone(path: &Path) {
    let started = Instant::now();
    while path.exists() {
        assert!(
            started.elapsed() < DEADLINE,
            "{} was not removed within {DEADLINE:?}",
            path.display()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

/// The kinds of the entries of `items`, in order.
fn kinds(items: &[AgentTranscriptItem]) -> Vec<&'static str> {
    items
        .iter()
        .map(|item| match &item.entry {
            AgentTranscriptEntry::UserMessage { .. } => "user_message",
            AgentTranscriptEntry::AssistantMessage { .. } => "assistant_message",
            AgentTranscriptEntry::ToolCall { .. } => "tool_call",
            AgentTranscriptEntry::ToolResult { .. } => "tool_result",
            AgentTranscriptEntry::Progress { .. } => "progress",
            AgentTranscriptEntry::PermissionRequest { .. } => "permission_request",
            AgentTranscriptEntry::PermissionOutcome { .. } => "permission_outcome",
            AgentTranscriptEntry::TurnResult(_) => "turn_result",
            AgentTranscriptEntry::InvalidLine { .. } => "invalid_line",
            AgentTranscriptEntry::Unknown => "unknown",
        })
        .collect()
}

fn whole(text: &str) -> BoundedText {
    BoundedText {
        text: text.to_owned(),
        truncated: false,
    }
}

/// The user message of the stream-json line the fake read.
fn stdin_message(line: &Value) -> String {
    let parsed: Value = serde_json::from_str(line["line"].as_str().unwrap()).unwrap();
    assert_eq!(parsed["type"], "user", "{parsed}");
    assert_eq!(parsed["message"]["role"], "user", "{parsed}");
    parsed["message"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn the_fake_receives_the_documented_arguments_for_a_first_and_a_resumed_run() {
    let dir = scratch("arguments");
    let state_dir = dir.join("state");
    let answer = |reply: &str| {
        turn(vec![
            init(SESSION),
            text(SESSION, reply),
            result(SESSION, reply),
        ])
    };
    let turns = [answer("Three regions."), answer("By month, two.")];
    let Some(fake) = FakeClaude::install(&dir.join("bin"), &turns) else {
        return;
    };
    let daemon = Daemon::start_with(&state_dir, |command| fake.configure(command));
    let mut client = daemon.client();
    let (workspace_id, session_id) = desk(&mut client);
    let mut events = Events::local(&daemon, &workspace_id, 0);

    let first_key = key("agent");
    let first = create_with(&mut client, &session_id, &first_key, "How many regions?");
    let created: CreateAgentBlockResponse = first.json();
    let id = created.agent.id.clone();
    let ended = events.until_turn_ends(&id);
    // A retry of the key answers the first response and starts nothing.
    assert_eq!(
        create_with(&mut client, &session_id, &first_key, "How many regions?"),
        first
    );
    let block = show(&mut client, &id);
    assert_eq!(block.state, AgentState::Idle);
    assert_eq!(block.state_reason, Some(AgentStateReason::TurnCompleted));
    assert_eq!(block.claude_code_session_id.as_deref(), Some(SESSION));
    assert!(ended.iter().any(|event| {
        event.event_type == EventType::AgentSessionRecorded
            && event.payload["claude_code_session_id"] == SESSION
    }));

    message(&mut client, &id, "And by month?");
    events.until_turn_ends(&id);
    let invocations = fake.invocations();
    assert_eq!(invocations.len(), 2, "{invocations:?}");
    let first_config = check_arguments(&invocations[0], &state_dir, None);
    let second_config = check_arguments(&invocations[1], &state_dir, Some(SESSION));
    assert_ne!(first_config, second_config);

    let noetaxisd = Path::new(env!("CARGO_BIN_EXE_noetaxisd"));
    let token = daemon.token().to_owned();
    for (invocation, config) in invocations.iter().zip([&first_config, &second_config]) {
        assert_eq!(
            invocation["mcp_config_path"],
            json!(config.display().to_string())
        );
        assert_eq!(invocation["mcp_config_mode"], json!(0o600));
        let server = &invocation["mcp_config"]["mcpServers"]["noetaxis"];
        assert_eq!(server["type"], "stdio", "{invocation}");
        let command = PathBuf::from(server["command"].as_str().unwrap());
        assert_eq!(command.file_name().unwrap(), "noetaxis");
        assert_eq!(
            command.parent().unwrap().canonicalize().unwrap(),
            noetaxisd.parent().unwrap().canonicalize().unwrap()
        );
        assert_eq!(
            server["args"],
            json!([
                "mcp",
                "--state-dir",
                state_dir.display().to_string(),
                "--workspace",
                workspace_id,
                "--session",
                session_id,
                "--agent-block",
                id,
            ])
        );
        assert!(!invocation.to_string().contains(&token));
        let env = environment(invocation);
        for name in env.keys() {
            assert!(ALLOWED_VARS.contains(&name.as_str()), "{name}");
        }
        assert_eq!(env.get("PATH"), std::env::var("PATH").ok().as_ref());
        assert_eq!(
            Path::new(invocation["cwd"].as_str().unwrap())
                .canonicalize()
                .unwrap(),
            state_dir.join("agents").join(&id).canonicalize().unwrap()
        );
        // Each turn's configuration is removed once the turn ended.
        wait_gone(config);
    }
    let stdin = fake.stdin();
    let read: Vec<(u64, String)> = stdin
        .iter()
        .map(|line| (line["invocation"].as_u64().unwrap(), stdin_message(line)))
        .collect();
    assert_eq!(
        read,
        [
            (1, "How many regions?".to_owned()),
            (2, "And by month?".to_owned()),
        ]
    );

    let items = transcript(&mut client, &id, 3);
    assert_eq!(
        kinds(&items),
        [
            "user_message",
            "progress",
            "assistant_message",
            "turn_result",
            "user_message",
            "progress",
            "assistant_message",
            "turn_result",
        ]
    );
    assert_eq!(
        items[0].entry,
        AgentTranscriptEntry::UserMessage {
            sender: Principal::LocalOwner,
            text: whole("How many regions?"),
        }
    );
    assert_eq!(
        items[2].entry,
        AgentTranscriptEntry::AssistantMessage {
            text: whole("Three regions.")
        }
    );
    assert!(matches!(
        &items[7].entry,
        AgentTranscriptEntry::TurnResult(result)
            if result.outcome == AgentTurnOutcome::Success
                && result.text == whole("By month, two.")
                && result.duration_ms == Some(1234)
    ));
}

#[test]
fn oversize_texts_and_unreadable_lines_are_bounded_and_flagged_without_a_crash() {
    let dir = scratch("bounds");
    let state_dir = dir.join("state");
    let long_message = "m".repeat(MAX_AGENT_MESSAGE_BYTES + 100);
    let long_result = "r".repeat(MAX_AGENT_TOOL_RESULT_BYTES + 100);
    let turns = [
        turn(vec![
            init(SESSION),
            text(SESSION, &long_message),
            tool_use(
                SESSION,
                "toolu_big",
                "mcp__noetaxis__execute_query",
                &json!({"statement": "SELECT 1"}),
            ),
            tool_result(SESSION, "toolu_big", &long_result),
            json!({"raw": "Warning: this line is not JSON"}),
            json!({"long_line": MAX_AGENT_LINE_BYTES + 1}),
            json!({"emit": {"type": "assistant", "session_id": SESSION}}),
            result(SESSION, "done"),
        ]),
        json!({"steps": [init(SESSION), {"raw": "garbage"}], "exit_code": 1}),
    ];
    let Some(fake) = FakeClaude::install(&dir.join("bin"), &turns) else {
        return;
    };
    let daemon = Daemon::start_with(&state_dir, |command| fake.configure(command));
    let mut client = daemon.client();
    let (workspace_id, session_id) = desk(&mut client);
    let mut events = Events::local(&daemon, &workspace_id, 0);

    // A user message over the cap is refused before anything starts.
    let refused = create_with(
        &mut client,
        &session_id,
        &key("agent"),
        &"u".repeat(MAX_AGENT_MESSAGE_BYTES + 1),
    );
    assert_eq!(refused.error(400).code, ErrorCode::InvalidRequest);
    assert!(fake.invocations().is_empty());

    let block = create(&mut client, &session_id, "Run it.");
    let ended = events.until_turn_ends(&block.id);
    let items = transcript(&mut client, &block.id, 500);
    assert_eq!(appended(&ended, &block.id), items);
    assert_eq!(
        kinds(&items),
        [
            "user_message",
            "progress",
            "assistant_message",
            "tool_call",
            "tool_result",
            "invalid_line",
            "invalid_line",
            "invalid_line",
            "turn_result",
        ]
    );
    let AgentTranscriptEntry::AssistantMessage { text } = &items[2].entry else {
        panic!("{:?}", items[2]);
    };
    assert_eq!(text.text.len(), MAX_AGENT_MESSAGE_BYTES);
    assert!(text.truncated);
    assert_eq!(
        items[3].entry,
        AgentTranscriptEntry::ToolCall {
            tool_use_id: "toolu_big".to_owned(),
            tool: "mcp__noetaxis__execute_query".to_owned(),
            input: whole(r#"{"statement":"SELECT 1"}"#),
        }
    );
    let AgentTranscriptEntry::ToolResult {
        tool_use_id,
        is_error,
        content,
    } = &items[4].entry
    else {
        panic!("{:?}", items[4]);
    };
    assert_eq!((tool_use_id.as_str(), *is_error), ("toolu_big", false));
    assert_eq!(content.text.len(), MAX_AGENT_TOOL_RESULT_BYTES);
    assert!(content.truncated);
    assert_eq!(
        items[5].entry,
        AgentTranscriptEntry::InvalidLine {
            reason: InvalidLineReason::NotJson,
            excerpt: whole("Warning: this line is not JSON"),
        }
    );
    assert_eq!(
        items[6].entry,
        AgentTranscriptEntry::InvalidLine {
            reason: InvalidLineReason::TooLong,
            excerpt: BoundedText {
                text: String::new(),
                truncated: true,
            },
        }
    );
    assert!(matches!(
        &items[7].entry,
        AgentTranscriptEntry::InvalidLine { reason: InvalidLineReason::UnexpectedShape, excerpt }
            if excerpt.text.contains("\"assistant\"") && !excerpt.truncated
    ));
    let idle = show(&mut client, &block.id);
    assert_eq!(idle.state, AgentState::Idle);
    assert_eq!(idle.transcript_len, 9);

    // A turn whose process ends without a result fails, and the daemon
    // serves on.
    message(&mut client, &block.id, "Again.");
    let ended = events.until_turn_ends(&block.id);
    let last = ended.last().unwrap();
    assert_eq!(last.event_type, EventType::AgentTurnEnded);
    assert_eq!(last.payload["state"], "failed");
    assert_eq!(last.payload["result"], Value::Null);
    let failed = show(&mut client, &block.id);
    assert_eq!(failed.state, AgentState::Failed);
    assert_eq!(failed.state_reason, Some(AgentStateReason::ProcessFailed));
    let items = transcript(&mut client, &block.id, 500);
    assert_eq!(
        kinds(&items[9..]),
        ["user_message", "progress", "invalid_line"]
    );
    assert_eq!(fake.invocations().len(), 2);
}

/// Every file under `root` with its bytes, and every directory, read with
/// the files made readable for the read and given back mode 000.
fn tree(root: &Path) -> (BTreeSet<PathBuf>, BTreeMap<PathBuf, Vec<u8>>) {
    let mut dirs = BTreeSet::new();
    let mut files = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        dirs.insert(dir.clone());
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
                files.insert(path.clone(), fs::read(&path).unwrap());
                fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
            }
        }
    }
    (dirs, files)
}

#[test]
fn the_daemon_reads_and_writes_nothing_of_claude_codes_own_configuration() {
    let dir = scratch("configuration");
    let state_dir = dir.join("state");
    // The user's Claude Code configuration: the home directory's `.claude`
    // directory and `.claude.json`, and a `CLAUDE_CONFIG_DIR`, each file
    // unreadable by the daemon, which runs as its owner, while the test
    // does not read it.
    let sentinel = dir.join("sentinel");
    let home = sentinel.join("home");
    let config_dir = sentinel.join("config");
    for (path, content) in [
        (
            home.join(".claude/settings.json"),
            r#"{"sentinel": "settings"}"#,
        ),
        (
            home.join(".claude/projects/p/session.jsonl"),
            r#"{"sentinel": "session"}"#,
        ),
        (home.join(".claude.json"), r#"{"sentinel": "state"}"#),
        (
            config_dir.join("settings.json"),
            r#"{"sentinel": "config"}"#,
        ),
        (
            config_dir.join(".credentials.json"),
            r#"{"sentinel": "credentials"}"#,
        ),
    ] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    }
    let before = tree(&sentinel);
    assert_eq!(before.1.len(), 5);

    let turns = [
        turn(vec![
            init(SESSION),
            text(SESSION, "Hi."),
            result(SESSION, "Hi."),
        ]),
        json!({"steps": [init(SESSION)], "exit_code": 1}),
        turn(vec![
            init(SESSION),
            text(SESSION, "Back."),
            result(SESSION, "Back."),
        ]),
    ];
    let Some(fake) = FakeClaude::install(&dir.join("bin"), &turns) else {
        return;
    };
    let daemon = Daemon::start_with(&state_dir, |command| {
        fake.configure(command);
        command
            .env("HOME", &home)
            .env("CLAUDE_CONFIG_DIR", &config_dir);
    });
    let mut client = daemon.client();
    let (workspace_id, session_id) = desk(&mut client);
    let mut events = Events::local(&daemon, &workspace_id, 0);
    let block = create(&mut client, &session_id, "Hello.");
    events.until_turn_ends(&block.id);
    message(&mut client, &block.id, "Fail now.");
    events.until_turn_ends(&block.id);
    assert_eq!(show(&mut client, &block.id).state, AgentState::Failed);
    resume(&mut client, &block.id, &json!({}));
    events.until_turn_ends(&block.id);
    assert_eq!(show(&mut client, &block.id).state, AgentState::Idle);

    let invocations = fake.invocations();
    assert_eq!(invocations.len(), 3);
    check_arguments(&invocations[0], &state_dir, None);
    for invocation in &invocations[1..] {
        let config = check_arguments(invocation, &state_dir, Some(SESSION));
        assert!(!config.starts_with(&sentinel), "{config:?}");
        // Claude Code itself is told where its configuration is.
        let env = environment(invocation);
        assert_eq!(env.get("HOME"), Some(&home.display().to_string()));
        assert_eq!(
            env.get("CLAUDE_CONFIG_DIR"),
            Some(&config_dir.display().to_string())
        );
    }
    let stdin = fake.stdin();
    assert_eq!(stdin_message(&stdin[2]), DEFAULT_RESUME_MESSAGE);
    drop(daemon);

    // Every file is byte for byte what it was, and no file or directory was
    // added.
    let after = tree(&sentinel);
    assert_eq!(after, before);
}

#[test]
fn a_message_from_an_enrolled_device_resumes_the_session_as_that_device() {
    let dir = scratch("remote-message");
    let state_dir = dir.join("state");
    let turns = [
        turn(vec![
            init(SESSION),
            text(SESSION, "Three."),
            result(SESSION, "Three."),
        ]),
        turn(vec![
            init(SESSION),
            text(SESSION, "Two in May."),
            result(SESSION, "Two."),
        ]),
    ];
    let Some(fake) = FakeClaude::install(&dir.join("bin"), &turns) else {
        return;
    };
    let remote = RemoteDaemon::start_with(&state_dir, |command| fake.configure(command));
    let mut owner = remote.daemon.client();
    let (workspace_id, session_id) = desk(&mut owner);
    let mut events = Events::local(&remote.daemon, &workspace_id, 0);
    let block = create(&mut owner, &session_id, "How many regions?");
    events.until_turn_ends(&block.id);

    let device = remote.enrolled("phone");
    assert_eq!(
        remote
            .handshake(&local::events_path(&workspace_id), None)
            .status,
        401
    );
    let mut phone = remote.connect(Some(&device.authorization()));
    let (mut device_events, subscribed) = remote.follow(&device, &workspace_id, 0);
    let (mut owner_events, _) =
        Follower::local(&remote.daemon, &workspace_id, subscribed.latest_seq);
    let sent = message(&mut phone, &block.id, "And by month?");
    assert_eq!(sent.id, block.id);
    loop {
        // The device replays the first turn too; the second one ends later.
        let event = device_events.event();
        if event.seq > subscribed.latest_seq
            && event.subject_id == block.id
            && event.event_type == EventType::AgentTurnEnded
        {
            assert_eq!(event.payload["state"], "idle");
            break;
        }
    }
    match owner_events.receive() {
        Received::Event(event) => {
            assert_eq!(event.event_type, EventType::AgentTurnStarted);
            assert_eq!(event.subject_id, block.id);
        }
        Received::Closed(code, reason) => panic!("the stream closed: {code} {reason}"),
    }

    let invocations = fake.invocations();
    assert_eq!(invocations.len(), 2);
    check_arguments(&invocations[0], &state_dir, None);
    let args = arguments(&invocations[1]);
    let resume = args.iter().position(|arg| arg == "--resume").unwrap();
    assert_eq!(args[resume + 1], SESSION);
    check_arguments(&invocations[1], &state_dir, Some(SESSION));

    let items = transcript(&mut phone, &block.id, 100);
    assert_eq!(
        kinds(&items[4..]),
        [
            "user_message",
            "progress",
            "assistant_message",
            "turn_result"
        ]
    );
    assert_eq!(
        items[4].entry,
        AgentTranscriptEntry::UserMessage {
            sender: Principal::Device {
                device_id: device.id.clone(),
            },
            text: whole("And by month?"),
        }
    );
    assert_eq!(
        items[6].entry,
        AgentTranscriptEntry::AssistantMessage {
            text: whole("Two in May.")
        }
    );
    let shown = show(&mut phone, &block.id);
    assert_eq!(shown.state, AgentState::Idle);
    assert_eq!(shown.claude_code_session_id.as_deref(), Some(SESSION));
    assert_eq!(transcript(&mut owner, &block.id, 2), items);
}

#[test]
fn a_late_client_finds_the_block_and_a_running_turn_takes_no_message() {
    let dir = scratch("late-client");
    let state_dir = dir.join("state");
    let turns = [
        turn(vec![
            init(SESSION),
            text(SESSION, "Ready."),
            result(SESSION, "Ready."),
        ]),
        turn(vec![init(SESSION), json!({"hang": true})]),
    ];
    let Some(fake) = FakeClaude::install(&dir.join("bin"), &turns) else {
        return;
    };
    let daemon = Daemon::start_with(&state_dir, |command| fake.configure(command));
    let mut first = daemon.client();
    let (workspace_id, session_id) = desk(&mut first);
    let mut events = Events::local(&daemon, &workspace_id, 0);
    let block = create(&mut first, &session_id, "Get ready.");
    events.until_turn_ends(&block.id);
    drop(first);

    // A client that comes later finds the block in its attach and its
    // snapshot, and reads the same status and transcript.
    let mut late = daemon.client();
    let attached: AttachResponse = late
        .post(&local::attach_session_path(&session_id), None, "")
        .json();
    let snapshot: Snapshot = late.get(&local::snapshot_path(&workspace_id)).json();
    for blocks in [&attached.snapshot.blocks, &snapshot.blocks] {
        let found: Vec<_> = blocks.iter().filter(|found| found.id == block.id).collect();
        assert_eq!(found.len(), 1, "{blocks:?}");
        assert_eq!(found[0].block_type, "agent");
        assert_eq!(found[0].lifecycle, "idle");
        assert_eq!(found[0].session_id, session_id);
    }
    let shown = show(&mut late, &block.id);
    assert_eq!((shown.state, shown.transcript_len), (AgentState::Idle, 4));
    assert_eq!(
        transcript(&mut late, &block.id, 1),
        transcript(&mut late, &block.id, 500)
    );
    let refused = resume_with(&mut late, &block.id, &json!({}));
    assert_eq!(refused.error(409).code, ErrorCode::AgentBlockNotResumable);

    // While a turn runs, a message and a resume are refused and start
    // nothing.
    message(&mut late, &block.id, "Wait for me.");
    // The fake records its start before it writes its first line, so once
    // that line's progress is recorded the start is in its record.
    loop {
        let event = events.next();
        if event.subject_id == block.id
            && event.event_type == EventType::AgentItemAppended
            && event.payload["item"]["entry"]["kind"] == "progress"
        {
            break;
        }
    }
    let busy = message_with(&mut late, &block.id, "Me too.");
    assert_eq!(busy.error(409).code, ErrorCode::AgentBlockBusy);
    let busy = resume_with(&mut late, &block.id, &json!({"message": "Go."}));
    assert_eq!(busy.error(409).code, ErrorCode::AgentBlockBusy);
    assert_eq!(show(&mut late, &block.id).state, AgentState::Running);
    assert_eq!(fake.invocations().len(), 2);
}

/// Asks, as the local owner, whether the Agent block `block_id` may use
/// `tool` with the input `{"command":"ls"}` as the call `tool_use_id`, under
/// the key `key`.
fn ask(client: &mut Client, block_id: &str, key: &str, tool: &str, tool_use_id: &str) -> Reply {
    client.post(
        &local::agent_permissions_path(block_id),
        Some(key),
        &json!({"tool_name": tool, "input": {"command": "ls"}, "tool_use_id": tool_use_id})
            .to_string(),
    )
}

#[test]
fn permission_requests_are_decided_by_the_allow_list_replayed_by_key_and_refused_without_a_turn() {
    let dir = scratch("permissions");
    let state_dir = dir.join("state");
    // The first block's turn runs until the daemon stops; the second one's
    // ends at once.
    let turns = [
        turn(vec![init(SESSION), json!({"hang": true})]),
        turn(vec![init(SESSION), result(SESSION, "Done.")]),
    ];
    let Some(fake) = FakeClaude::install(&dir.join("bin"), &turns) else {
        return;
    };
    let daemon = Daemon::start_with(&state_dir, |command| fake.configure(command));
    let mut client = daemon.client();
    let (workspace_id, session_id) = desk(&mut client);
    let set = Command::new(env!("CARGO_BIN_EXE_noetaxisd"))
        .arg("--state-dir")
        .arg(&state_dir)
        .args(["workspace", "approvals", "set", &workspace_id])
        .args(["--allow-tool", "Read"])
        .env_remove("NOETAXIS_STATE_DIR")
        .output()
        .unwrap();
    assert!(set.status.success(), "{set:?}");
    let mut events = Events::local(&daemon, &workspace_id, 0);
    let block = create(&mut client, &session_id, "Look around.");
    // The fake plays its turns by the order of its starts, not of the
    // blocks: the second block starts only once this one's fake recorded its
    // session, so this block plays the turn that runs until the daemon stops.
    loop {
        let event = events.next();
        if event.subject_id == block.id && event.event_type == EventType::AgentSessionRecorded {
            break;
        }
    }
    let approvals = |client: &mut Client| -> ListApprovalsResponse {
        client.get(&local::approvals_path(&workspace_id)).json()
    };

    // A tool on the allow list is allowed at once, with no approval; its
    // key answers the same response again and records nothing more.
    let read_key = key("permission");
    let allowed = ask(&mut client, &block.id, &read_key, "Read", "toolu_read");
    let first: AgentPermissionResponse = allowed.json();
    assert_eq!(first.outcome, AgentPermissionOutcome::Allow);
    assert_eq!((first.approval, first.message), (None, None));
    assert_eq!(first.block_id, block.id);
    let again = ask(&mut client, &block.id, &read_key, "Read", "toolu_read");
    assert_eq!(again.body, allowed.body);
    assert!(approvals(&mut client).approvals.is_empty());
    let recorded: Vec<AgentTranscriptEntry> = transcript(&mut client, &block.id, 500)
        .into_iter()
        .map(|item| item.entry)
        .filter(|entry| {
            matches!(
                entry,
                AgentTranscriptEntry::PermissionRequest { .. }
                    | AgentTranscriptEntry::PermissionOutcome { .. }
            )
        })
        .collect();
    assert_eq!(
        recorded,
        [
            AgentTranscriptEntry::PermissionRequest {
                tool_use_id: "toolu_read".to_owned(),
                tool: "Read".to_owned(),
                input: whole(r#"{"command":"ls"}"#),
                approval_id: None,
            },
            AgentTranscriptEntry::PermissionOutcome {
                tool_use_id: "toolu_read".to_owned(),
                outcome: AgentPermissionOutcome::Allow,
                approval_id: None,
                decided_by: None,
            },
        ]
    );

    // Another tool waits for an approval of the block, once per key.
    let bash_key = key("permission");
    let pending = ask(&mut client, &block.id, &bash_key, "Bash", "toolu_bash");
    let asked: AgentPermissionResponse = pending.json();
    assert_eq!(asked.outcome, AgentPermissionOutcome::Pending);
    let approval = asked.approval.unwrap();
    assert_eq!(approval.state, ApprovalState::Pending);
    assert_eq!(approval.block_id.as_deref(), Some(block.id.as_str()));
    assert_eq!(approval.requester.principal, Principal::LocalOwner);
    assert!(matches!(
        &approval.action,
        ApprovalAction::ClaudeCodeTool { tool, block_id, .. } if tool == "Bash" && *block_id == block.id
    ));
    let again = ask(&mut client, &block.id, &bash_key, "Bash", "toolu_bash");
    assert_eq!(again.body, pending.body);
    assert_eq!(approvals(&mut client).approvals.len(), 1);
    let reused = ask(&mut client, &block.id, &bash_key, "Grep", "toolu_bash");
    assert_eq!(reused.error(409).code, ErrorCode::IdempotencyKeyReused);

    // Approving it touches nothing but the approval, and its outcome is
    // appended to the transcript.
    let decided: DecideApprovalResponse = client
        .post(
            &local::decide_approval_path(&approval.id),
            None,
            r#"{"decision":"approve"}"#,
        )
        .json();
    assert_eq!(decided.approval.state, ApprovalState::Approved);
    let outcome = AgentTranscriptEntry::PermissionOutcome {
        tool_use_id: "toolu_bash".to_owned(),
        outcome: AgentPermissionOutcome::Allow,
        approval_id: Some(approval.id.clone()),
        decided_by: Some(ApprovalDecider::LocalOwner),
    };
    loop {
        let event = events.next();
        if event.subject_id == block.id
            && event.event_type == EventType::AgentItemAppended
            && event.payload["item"]["entry"] == serde_json::to_value(&outcome).unwrap()
        {
            break;
        }
    }
    let items = transcript(&mut client, &block.id, 500);
    assert_eq!(items.last().map(|item| &item.entry), Some(&outcome));

    // Refusals write nothing.
    let before = show(&mut client, &block.id).transcript_len;
    let path = local::agent_permissions_path(&block.id);
    for (reply, status, code) in [
        (
            client.post(
                &path,
                None,
                r#"{"tool_name":"Bash","input":{},"tool_use_id":"t"}"#,
            ),
            400,
            ErrorCode::MissingIdempotencyKey,
        ),
        (
            ask(
                &mut client,
                &block.id,
                &key("permission"),
                "",
                "toolu_empty",
            ),
            400,
            ErrorCode::InvalidRequest,
        ),
        (
            ask(&mut client, &block.id, &key("permission"), "Bash", ""),
            400,
            ErrorCode::InvalidRequest,
        ),
        (
            client.post(&path, Some(&key("permission")), r#"{"tool":"Bash"}"#),
            400,
            ErrorCode::InvalidRequest,
        ),
        (
            ask(
                &mut client,
                "blk_01jfz92a3b4c5d6e7f8g9h0j1k",
                &key("permission"),
                "Bash",
                "toolu_unknown",
            ),
            404,
            ErrorCode::UnknownAgentBlock,
        ),
    ] {
        assert_eq!(reply.error(status).code, code, "{}", reply.body);
    }
    assert_eq!(show(&mut client, &block.id).transcript_len, before);

    // A block that runs no turn takes no permission request.
    let ended = create(&mut client, &session_id, "Finish at once.");
    events.until_turn_ends(&ended.id);
    let refused = ask(
        &mut client,
        &ended.id,
        &key("permission"),
        "Read",
        "toolu_late",
    );
    assert_eq!(refused.error(409).code, ErrorCode::AgentBlockNotRunning);
    assert_eq!(approvals(&mut client).approvals.len(), 1);
}

#[test]
fn a_claude_code_that_cannot_start_refuses_the_block_and_records_nothing() {
    let dir = scratch("spawn-failed");
    let state_dir = dir.join("state");
    let missing = dir.join("missing").join("claude");
    // A path that does not exist, given by the environment variable, and a
    // name on no directory of PATH, given by the flag.
    let configures: [fn(&mut Command, &Path); 2] = [
        |command, missing| {
            command.env("NOETAXIS_CLAUDE_CODE", missing);
        },
        |command, _| {
            command.args(["--claude-code", "no-such-claude-on-any-path"]);
        },
    ];
    for configure in configures {
        let daemon = Daemon::start_with(&state_dir, |command| configure(command, &missing));
        let mut client = daemon.client();
        let (workspace_id, session_id) = desk(&mut client);
        let agent_key = key("agent");
        for _ in 0..2 {
            let refused = create_with(&mut client, &session_id, &agent_key, "Hello.");
            let error = refused.error(422);
            assert_eq!(error.code, ErrorCode::AgentSpawnFailed);
            assert!(
                error.message.starts_with("cannot start Claude Code"),
                "{}",
                error.message
            );
        }
        let snapshot: Snapshot = client.get(&local::snapshot_path(&workspace_id)).json();
        assert!(snapshot.blocks.is_empty(), "{snapshot:?}");
        let runs = state_dir.join("agent-runs");
        if runs.exists() {
            assert_eq!(fs::read_dir(&runs).unwrap().count(), 0);
        }
    }
}

#[test]
fn unknown_blocks_and_malformed_requests_are_refused_and_start_nothing() {
    let dir = scratch("refusals");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let readiness = daemon.readiness().to_owned();
    let mut client = daemon.client();
    let (workspace_id, session_id) = desk(&mut client);
    let unknown = "blk_01jfz92a3b4c5d6e7f8g9h0j1k";
    for reply in [
        client.get(&local::agent_block_path(unknown)),
        client.get(&local::agent_transcript_path(unknown)),
        client.get(&local::agent_block_path("not-an-id")),
        message_with(&mut client, unknown, "Hello."),
        resume_with(&mut client, unknown, &json!({})),
        client.upgrade(&local::agent_block_path(unknown)),
    ] {
        assert_eq!(reply.error(404).code, ErrorCode::UnknownAgentBlock);
    }
    for reply in [
        create_with(&mut client, &session_id, &key("agent"), " \n"),
        client.post(
            &local::agent_blocks_path(&session_id),
            Some(&key("agent")),
            r#"{"text":"no message"}"#,
        ),
        client.get(&format!(
            "{}?limit=0",
            local::agent_transcript_path(unknown)
        )),
        client.get(&format!(
            "{}?after=x",
            local::agent_transcript_path(unknown)
        )),
    ] {
        assert_eq!(reply.error(400).code, ErrorCode::InvalidRequest);
    }
    let refused = client.post(
        &local::agent_blocks_path(&session_id),
        None,
        r#"{"message":"Hello."}"#,
    );
    assert_eq!(refused.error(400).code, ErrorCode::MissingIdempotencyKey);
    let refused = create_with(
        &mut client,
        "ses_01jfz92a3b4c5d6e7f8g9h0j1k",
        &key("agent"),
        "Hi.",
    );
    assert_eq!(refused.error(404).code, ErrorCode::UnknownSession);
    // Without the local token, nothing is served.
    let mut stranger = Client::connect(daemon.address(), None);
    assert_eq!(
        stranger
            .get(&local::agent_block_path(unknown))
            .error(401)
            .code,
        ErrorCode::Unauthenticated
    );
    let mut wrong = Client::connect(daemon.address(), Some(&bearer("wrong")));
    assert_eq!(wrong.get(&local::agent_block_path(unknown)).status, 401);
    assert_eq!(
        websocket_handshake(daemon.address(), &local::events_path(&workspace_id), None).status,
        401
    );
    let snapshot: Snapshot = client.get(&local::snapshot_path(&workspace_id)).json();
    assert!(snapshot.blocks.is_empty());
    let stopped = daemon.stop();
    assert_eq!(stopped.stdout, format!("{readiness}\n"));
    assert!(stopped.stderr.is_empty(), "{}", stopped.stderr);
    assert!(!state_dir.join("agents").exists());
}
