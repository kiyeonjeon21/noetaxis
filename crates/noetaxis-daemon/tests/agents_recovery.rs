//! Agent blocks across a stop of a real `noetaxisd run` whose Claude Code is
//! the fake executable of `examples/fake_claude.rs`, playing turns that stay
//! running until the test tells them to go on.
//! After a `kill -9` of the daemon, a block whose turn was running is
//! recorded `interrupted` exactly once at the next start, with the reason
//! `daemon_restart` and one `agent.interrupted` event, its transcript reads
//! back unchanged, the restart starts no Claude Code (the fake's record of
//! its starts does not grow), signals nothing and removes the turn's
//! run-local MCP configuration, and a second restart records nothing more;
//! only an explicit resume starts Claude Code again, with the resume option
//! and the recorded session ID.
//! After a graceful stop (SIGTERM) a running block is `interrupted` with the
//! reason `daemon_shutdown`, the daemon killed and reaped its Claude Code
//! before it exited, so no process of the adapter is left, its MCP
//! configuration is removed, a block whose turn had ended stays `idle`, and
//! only a message starts Claude Code again.
//!
//! Each test runs its own daemons on its own state directory under
//! `CARGO_TARGET_TMPDIR`, on ports the operating system chose, with a fake
//! of its own.
//! The daemon is stopped by a real SIGKILL or SIGTERM of its process; the
//! fake's process ID is the one it recorded for its start, checked with
//! `ps` to be the daemon's child, and the daemon's descriptors are counted
//! by the system.
//! Every wait is for an event, a response, an exit or a process state,
//! never for a fixed time.

mod daemon_support;

#[path = "daemon_support/agents.rs"]
mod agent_support;

#[path = "daemon_support/processes.rs"]
mod process_support;

#[path = "daemon_support/signals.rs"]
mod signal_support;

mod scratch_support;

use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};

use noetaxis_daemon::id::WorkspaceId;
use noetaxis_daemon::store::Store;
use noetaxis_protocol::local::{self, bearer};
use noetaxis_protocol::{
    AgentBlock, AgentState, AgentStateReason, AgentTranscriptEntry, DEFAULT_RESUME_MESSAGE,
    ErrorCode, Event, EventType, Snapshot,
};
use serde_json::{Value, json};

use agent_support::{
    Events, FakeClaude, appended, create, desk, init, message, result, resume, show, text,
    tool_result, tool_use, transcript, turn,
};
use daemon_support::{Client, Daemon, websocket_handshake};
use scratch_support::Scratch;

/// The Claude Code session ID of the first block of the scenarios.
const SESSION: &str = "0b5f3c1e-8d2a-4f6b-9c7e-1a2b3c4d5e6f";

/// The Claude Code session ID of the second block of the graceful stop.
const OTHER_SESSION: &str = "7d9e2f4a-6b1c-4e8d-a3f5-0c9b8a7d6e5f";

/// A fresh directory for one test; its state directory is `state` inside
/// it, which does not exist yet, and its fake Claude Code lives in `bin`.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-agents-recovery", test);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// The step of the fake that stays in its turn until [`tell`] names `name`.
fn wait(name: &str) -> Value {
    json!({ "wait": name })
}

/// Tells the turns of the fake installed in `bin` that wait for `name` to go
/// on: the file `claude.<name>` beside it, which the fake polls.
fn tell(bin: &Path, name: &str) {
    fs::write(bin.join(format!("claude.{name}")), b"").unwrap();
}

/// The process ID of a running daemon.
fn pid_of(daemon: &Daemon) -> u32 {
    daemon.child.id()
}

/// The process ID the fake recorded for one start.
fn fake_pid(invocation: &Value) -> u32 {
    u32::try_from(invocation["pid"].as_u64().unwrap()).unwrap()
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

/// Whether the arguments of one start resume the Claude Code session
/// `session`: the resume option followed by the session ID.
fn resumes(invocation: &Value, session: &str) -> bool {
    arguments(invocation)
        .windows(2)
        .any(|pair| pair[0] == "--resume" && pair[1] == session)
}

/// The MCP configuration file the arguments of one start name.
fn mcp_config(invocation: &Value) -> PathBuf {
    PathBuf::from(invocation["mcp_config_path"].as_str().unwrap())
}

/// How many entries the agent-runs directory of `state_dir` holds.
fn run_files(state_dir: &Path) -> usize {
    match fs::read_dir(state_dir.join("agent-runs")) {
        Ok(entries) => entries.count(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
        Err(error) => panic!("cannot read the agent-runs directory: {error}"),
    }
}

/// Every event of `events` up to the `agent.item_appended` of the block
/// `block_id` whose entry `wanted` takes, which is the last.
fn until_item(
    events: &mut Events,
    block_id: &str,
    wanted: impl Fn(&AgentTranscriptEntry) -> bool,
) -> Vec<Event> {
    let mut seen = Vec::new();
    loop {
        let event = events.next();
        let found = event.subject_id == block_id
            && event.event_type == EventType::AgentItemAppended
            && wanted(
                &serde_json::from_value::<AgentTranscriptEntry>(
                    event.payload["item"]["entry"].clone(),
                )
                .unwrap(),
            );
        seen.push(event);
        if found {
            return seen;
        }
    }
}

/// Whether `entry` is an assistant message with the text `wanted`.
fn says(entry: &AgentTranscriptEntry, wanted: &str) -> bool {
    matches!(entry, AgentTranscriptEntry::AssistantMessage { text } if text.text == wanted)
}

/// The `(type, subject_id)` of every event of the workspace `workspace_id`,
/// read from the store beside the daemon.
fn recorded(state_dir: &Path, workspace_id: &str) -> Vec<(String, String)> {
    Store::open(state_dir)
        .unwrap()
        .events(&WorkspaceId::parse(workspace_id).unwrap())
        .unwrap()
        .into_iter()
        .map(|event| (event.kind.as_str().to_owned(), event.subject_id))
        .collect()
}

/// How many `agent.interrupted` events of the block `id` are among `events`.
fn interruptions(events: &[(String, String)], id: &str) -> usize {
    events
        .iter()
        .filter(|(kind, subject)| kind == "agent.interrupted" && subject == id)
        .count()
}

/// The fields of every log record of `stderr`, the daemon's JSON log at the
/// level `info`, whose message is `message`.
fn logged(stderr: &str, message: &str) -> Vec<Value> {
    stderr
        .lines()
        .map(|line| {
            serde_json::from_str::<Value>(line).unwrap_or_else(|error| panic!("{error}: {line}"))
        })
        .filter(|record| record["message"] == message)
        .map(|record| record["fields"].clone())
        .collect()
}

/// The sequence number of the last event of the workspace `workspace_id`,
/// from its snapshot, after which a stream sees only what comes next.
fn latest(client: &mut Client, workspace_id: &str) -> u64 {
    let snapshot: Snapshot = client.get(&local::snapshot_path(workspace_id)).json();
    snapshot.seq
}

/// Checks that the block `id`, as `client` reads it, is `interrupted` with
/// `reason`, kept its Claude Code session `session` and its block in the
/// snapshot of its workspace at `version`.
fn interrupted(
    client: &mut Client,
    id: &str,
    reason: AgentStateReason,
    session: &str,
    version: u64,
) -> AgentBlock {
    let shown = show(client, id);
    assert_eq!(shown.state, AgentState::Interrupted);
    assert_eq!(shown.state_reason, Some(reason));
    assert_eq!(shown.claude_code_session_id.as_deref(), Some(session));
    let snapshot: Snapshot = client
        .get(&local::snapshot_path(&shown.workspace_id))
        .json();
    let block = snapshot
        .blocks
        .iter()
        .find(|block| block.id == id)
        .unwrap_or_else(|| panic!("no block {id} in {snapshot:?}"));
    assert_eq!(
        (
            block.block_type.as_str(),
            block.lifecycle.as_str(),
            block.version
        ),
        ("agent", "interrupted", version)
    );
    shown
}

/// Cross-device case: restart leaves the block interrupted.
/// Section 9 label: state recovery.
///
/// After `kill -9` of the daemon while an Agent block's turn runs, the next
/// start records the block `interrupted` once with the reason
/// `daemon_restart` and one `agent.interrupted` event, its transcript reads
/// back as it was before the kill, item for item, the fake's record of its
/// starts does not grow, the daemon has no child, the turn's MCP
/// configuration is removed, and the local token of the killed daemon is
/// refused; a second restart, with no Claude Code configured at all,
/// records nothing more; an explicit resume then starts the fake again with
/// the resume option and the recorded session ID, appends to the same
/// transcript, and a later turn leaves no process and no descriptor behind.
#[test]
fn kill_9_and_a_restart_leave_a_running_agent_block_interrupted_once_with_its_transcript() {
    let dir = scratch("kill-9");
    let state_dir = dir.join("state");
    let bin = dir.join("bin");
    let turns = [
        turn(vec![
            init(SESSION),
            text(SESSION, "Reading the notes."),
            tool_use(
                SESSION,
                "toolu_01",
                "Read",
                &json!({"file_path": "notes.md"}),
            ),
            tool_result(SESSION, "toolu_01", "The notes say hello."),
            wait("never"),
        ]),
        turn(vec![
            init(SESSION),
            text(SESSION, "Picking up again."),
            result(SESSION, "Picking up again."),
        ]),
        turn(vec![
            init(SESSION),
            text(SESSION, "Done."),
            result(SESSION, "Done."),
        ]),
    ];
    let Some(fake) = FakeClaude::install(&bin, &turns) else {
        return;
    };
    let daemon = Daemon::start_with(&state_dir, |command| fake.configure(command));
    let old_token = daemon.token().to_owned();
    let mut client = daemon.client();
    let (workspace_id, session_id) = desk(&mut client);
    let mut events = Events::local(&daemon, &workspace_id, 0);
    let block = create(&mut client, &session_id, "Read the notes.");
    let seen = until_item(
        &mut events,
        &block.id,
        |entry| matches!(entry, AgentTranscriptEntry::ToolResult { content, .. } if content.text == "The notes say hello."),
    );
    // The turn runs: the fake waits, a child of the daemon, and everything
    // it wrote is in the transcript, as the events carried it.
    let running = show(&mut client, &block.id);
    assert_eq!(running.state, AgentState::Running);
    assert_eq!(running.claude_code_session_id.as_deref(), Some(SESSION));
    let before = transcript(&mut client, &block.id, 2);
    assert_eq!(appended(&seen, &block.id), before);
    assert!(before.len() >= 5, "{before:?}");
    let invocations = fake.invocations();
    assert_eq!(invocations.len(), 1);
    let pid = fake_pid(&invocations[0]);
    assert_eq!(
        process_support::parent(pid),
        pid_of(&daemon),
        "the fake Claude Code is the daemon's child"
    );
    let config = mcp_config(&invocations[0]);
    assert!(config.starts_with(&state_dir), "{}", config.display());
    assert!(config.is_file());
    drop(events);
    drop(client);

    signal_support::send(&daemon, "KILL");
    let killed = signal_support::exit(daemon);
    assert_eq!(killed.status.signal(), Some(9));
    assert!(
        killed.stdout.starts_with("noetaxisd ready "),
        "{}",
        killed.stdout
    );
    // The fake's output has no reader anymore, so it ends by itself and is
    // reaped by the system, not by any daemon.
    process_support::wait_gone(pid);
    // Nothing removed the turn's MCP configuration: the daemon was killed.
    assert!(config.is_file());
    let before_restart = recorded(&state_dir, &workspace_id);
    assert_eq!(interruptions(&before_restart, &block.id), 0);

    let daemon = Daemon::start_with(&state_dir, |command| {
        fake.configure(command);
        command.env("NOETAXIS_LOG_LEVEL", "info");
    });
    assert_eq!(
        process_support::children(pid_of(&daemon)),
        Vec::<u32>::new(),
        "the restart starts no process"
    );
    assert_eq!(
        fake.invocations().len(),
        1,
        "the restart starts no Claude Code"
    );
    assert!(
        !config.exists(),
        "the restart removes the stale MCP configuration"
    );
    assert_eq!(run_files(&state_dir), 0);
    let mut client = daemon.client();
    let shown = interrupted(
        &mut client,
        &block.id,
        AgentStateReason::DaemonRestart,
        SESSION,
        2,
    );
    assert_eq!(shown.transcript_len, before.len() as u64);
    assert_eq!(transcript(&mut client, &block.id, 2), before);
    assert_eq!(transcript(&mut client, &block.id, 500), before);
    let after_restart = recorded(&state_dir, &workspace_id);
    assert_eq!(
        interruptions(&after_restart, &block.id),
        1,
        "{after_restart:?}"
    );
    assert_eq!(after_restart.len(), before_restart.len() + 1);
    // The killed daemon's token opens nothing; the new one does.
    assert_ne!(daemon.token(), old_token);
    let mut stale = Client::connect(daemon.address(), Some(&bearer(&old_token)));
    assert_eq!(
        stale
            .get(&local::agent_block_path(&block.id))
            .error(401)
            .code,
        ErrorCode::Unauthenticated
    );
    assert_eq!(
        stale
            .upgrade(&local::events_path(&workspace_id))
            .error(401)
            .code,
        ErrorCode::Unauthenticated
    );
    assert_eq!(
        websocket_handshake(
            daemon.address(),
            &local::events_path(&workspace_id),
            Some(&bearer(daemon.token()))
        )
        .status,
        101
    );
    drop(stale);
    drop(client);
    let readiness = daemon.readiness().to_owned();
    let stopped = daemon.stop();
    assert!(stopped.stdout.contains(&readiness), "{}", stopped.stdout);
    let fields = logged(
        &stopped.stderr,
        "running Agent blocks recorded as interrupted",
    );
    assert_eq!(
        fields,
        vec![json!({"agent_blocks": 1})],
        "{}",
        stopped.stderr
    );
    let fields = logged(&stopped.stderr, "MCP configurations of ended turns removed");
    assert_eq!(fields, vec![json!({"files": 1})], "{}", stopped.stderr);

    // A second restart, with no Claude Code configured, finds nothing to
    // interrupt and records nothing.
    let daemon = Daemon::start(&state_dir);
    assert_eq!(recorded(&state_dir, &workspace_id), after_restart);
    let mut client = daemon.client();
    interrupted(
        &mut client,
        &block.id,
        AgentStateReason::DaemonRestart,
        SESSION,
        2,
    );
    assert_eq!(transcript(&mut client, &block.id, 3), before);
    drop(client);
    drop(daemon);
    assert_eq!(fake.invocations().len(), 1);

    // Only an explicit resume starts Claude Code again, resuming the
    // recorded session, and its turn continues the same transcript.
    let daemon = Daemon::start_with(&state_dir, |command| fake.configure(command));
    let daemon_pid = pid_of(&daemon);
    assert_eq!(fake.invocations().len(), 1);
    let mut client = daemon.client();
    let after = latest(&mut client, &workspace_id);
    let mut events = Events::local(&daemon, &workspace_id, after);
    let resumed = resume(&mut client, &block.id, &json!({}));
    assert_eq!(resumed.id, block.id);
    let turn_events = events.until_turn_ends(&block.id);
    let ended = turn_events.last().unwrap();
    assert_eq!(ended.event_type, EventType::AgentTurnEnded);
    let invocations = fake.invocations();
    assert_eq!(invocations.len(), 2);
    assert!(resumes(&invocations[1], SESSION), "{:?}", invocations[1]);
    let read: Vec<Value> = fake
        .stdin()
        .into_iter()
        .filter(|line| line["invocation"] == 2)
        .map(|line| line["line"].clone())
        .collect();
    assert_eq!(read.len(), 1, "{read:?}");
    let sent: Value = serde_json::from_str(read[0].as_str().unwrap()).unwrap();
    assert_eq!(
        sent["message"]["content"][0]["text"],
        DEFAULT_RESUME_MESSAGE
    );
    let after = transcript(&mut client, &block.id, 2);
    assert_eq!(after[..before.len()], before[..]);
    assert!(
        after[before.len()..]
            .iter()
            .any(|item| says(&item.entry, "Picking up again.")),
        "{after:?}"
    );
    let shown = show(&mut client, &block.id);
    assert_eq!(shown.state, AgentState::Idle);
    assert_eq!(shown.claude_code_session_id.as_deref(), Some(SESSION));
    process_support::wait_gone(fake_pid(&invocations[1]));
    drop(events);
    drop(client);

    // A later turn leaves no process and no descriptor of the daemon open.
    let baseline = process_support::settled_descriptors(daemon_pid);
    let mut client = daemon.client();
    let after = latest(&mut client, &workspace_id);
    let mut events = Events::local(&daemon, &workspace_id, after);
    message(&mut client, &block.id, "Finish up.");
    events.until_turn_ends(&block.id);
    let invocations = fake.invocations();
    assert_eq!(invocations.len(), 3);
    assert!(resumes(&invocations[2], SESSION), "{:?}", invocations[2]);
    process_support::wait_gone(fake_pid(&invocations[2]));
    assert_eq!(process_support::children(daemon_pid), Vec::<u32>::new());
    assert_eq!(run_files(&state_dir), 0);
    drop(events);
    drop(client);
    process_support::wait_descriptors_at_most(daemon_pid, baseline, "after a resumed turn");
}

/// Cross-device case: graceful stop.
/// Section 9 label: state recovery.
///
/// A graceful stop of the daemon (SIGTERM) while one Agent block's turn runs
/// and another's has ended records the running one `interrupted` with the
/// reason `daemon_shutdown` and one `agent.interrupted` event, which the
/// attached event stream receives before it closes, and leaves the ended
/// one `idle`; the daemon killed and reaped the fake before it exited, so
/// no process of the adapter is left, not even a zombie, its MCP
/// configuration is removed, and the shutdown reports the one live turn.
/// The next start records nothing more and starts nothing, and only a
/// message to the interrupted block starts the fake again, resuming its
/// session.
#[test]
fn a_graceful_stop_interrupts_a_running_agent_block_and_leaves_no_claude_code_process() {
    let dir = scratch("graceful");
    let state_dir = dir.join("state");
    let bin = dir.join("bin");
    let turns = [
        turn(vec![
            init(SESSION),
            text(SESSION, "Started."),
            wait("go"),
            text(SESSION, "Finished."),
            result(SESSION, "Finished."),
        ]),
        turn(vec![
            init(OTHER_SESSION),
            text(OTHER_SESSION, "Working."),
            wait("never"),
        ]),
        turn(vec![
            init(OTHER_SESSION),
            text(OTHER_SESSION, "Carried on."),
            result(OTHER_SESSION, "Carried on."),
        ]),
    ];
    let Some(fake) = FakeClaude::install(&bin, &turns) else {
        return;
    };
    let daemon = Daemon::start_with(&state_dir, |command| {
        fake.configure(command);
        command.env("NOETAXIS_LOG_LEVEL", "info");
    });
    let mut client = daemon.client();
    let (workspace_id, session_id) = desk(&mut client);
    let mut events = Events::local(&daemon, &workspace_id, 0);
    let done = create(&mut client, &session_id, "Start, then finish.");
    until_item(&mut events, &done.id, |entry| says(entry, "Started."));
    let running = create(&mut client, &session_id, "Keep working.");
    until_item(&mut events, &running.id, |entry| says(entry, "Working."));
    // Told to go on, the first turn ends with its result while the second
    // still runs.
    tell(&bin, "go");
    events.until_turn_ends(&done.id);
    assert_eq!(show(&mut client, &done.id).state, AgentState::Idle);
    assert_eq!(show(&mut client, &running.id).state, AgentState::Running);
    let invocations = fake.invocations();
    assert_eq!(invocations.len(), 2);
    process_support::wait_gone(fake_pid(&invocations[0]));
    let pid = fake_pid(&invocations[1]);
    assert_eq!(process_support::parent(pid), pid_of(&daemon));
    let config = mcp_config(&invocations[1]);
    assert!(config.is_file());
    let before = transcript(&mut client, &running.id, 500);
    drop(client);

    signal_support::send(&daemon, "TERM");
    // The attached stream receives the interruption before it closes.
    let ending = events.until_turn_ends(&running.id);
    let interruption = ending.last().unwrap();
    assert_eq!(interruption.event_type, EventType::AgentInterrupted);
    assert_eq!(interruption.payload["state_reason"], "daemon_shutdown");
    drop(events);
    let stopped = signal_support::exit(daemon);
    assert_eq!(stopped.status.code(), Some(0), "{}", stopped.stderr);
    // The daemon killed and reaped the fake itself before it exited.
    assert_eq!(process_support::state(pid), None);
    assert!(!config.exists());
    assert_eq!(run_files(&state_dir), 0);
    let fields = logged(&stopped.stderr, "service shut down");
    assert_eq!(fields.len(), 1, "{}", stopped.stderr);
    // Only the running turn counts: the first block's turn recorded its
    // result before the stop, whatever its driver still had to do.
    assert_eq!(fields[0]["agent_turns"], 1, "{}", stopped.stderr);
    assert_eq!(fields[0]["work_ended"], true, "{}", stopped.stderr);
    let stopped_events = recorded(&state_dir, &workspace_id);
    assert_eq!(
        interruptions(&stopped_events, &running.id),
        1,
        "{stopped_events:?}"
    );
    assert_eq!(
        interruptions(&stopped_events, &done.id),
        0,
        "{stopped_events:?}"
    );

    let daemon = Daemon::start_with(&state_dir, |command| fake.configure(command));
    assert_eq!(
        process_support::children(pid_of(&daemon)),
        Vec::<u32>::new()
    );
    assert_eq!(recorded(&state_dir, &workspace_id), stopped_events);
    assert_eq!(fake.invocations().len(), 2);
    let mut client = daemon.client();
    interrupted(
        &mut client,
        &running.id,
        AgentStateReason::DaemonShutdown,
        OTHER_SESSION,
        2,
    );
    assert_eq!(transcript(&mut client, &running.id, 1), before);
    let idle = show(&mut client, &done.id);
    assert_eq!(idle.state, AgentState::Idle);
    assert_eq!(idle.state_reason, Some(AgentStateReason::TurnCompleted));

    // A message to the interrupted block resumes its session.
    let after = latest(&mut client, &workspace_id);
    let mut events = Events::local(&daemon, &workspace_id, after);
    message(&mut client, &running.id, "Carry on.");
    let ending = events.until_turn_ends(&running.id);
    assert_eq!(ending.last().unwrap().event_type, EventType::AgentTurnEnded);
    let invocations = fake.invocations();
    assert_eq!(invocations.len(), 3);
    assert!(
        resumes(&invocations[2], OTHER_SESSION),
        "{:?}",
        invocations[2]
    );
    assert!(!resumes(&invocations[2], SESSION));
    assert_eq!(show(&mut client, &running.id).state, AgentState::Idle);
}
