//! The Claude Code transcript captured once from the installed Claude Code
//! (tests/fixtures/claude-code/transcript.jsonl, whose README records the
//! capture and its scrub), replayed line for line by the fake Claude Code
//! of `examples/fake_claude.rs` against a real `noetaxisd run`.
//!
//! An Agent block created through the protocol records, in its event stream
//! and in its state read through the protocol, the capture's assistant
//! messages, its tool calls with their inputs and their results, its Claude
//! Code session ID and its final status; every expected value is read from
//! the capture itself, with `serde_json`, not from the daemon's parser.
//! A later message and a resume start Claude Code again with the resume
//! option and the capture's session ID, a turn whose output stops before
//! the capture's result fails, and the replay writes nothing on the daemon's
//! log at its default level.
//! The scenario lines the other tests of Agent blocks write by hand
//! (`daemon_support/agents.rs`) are checked to use only fields the capture
//! has, so they keep the shapes of real Claude Code output.
//!
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, on a port the operating system chose, with a fake
//! of its own; every wait is for an event or a response, never for a fixed
//! time.

mod daemon_support;

#[path = "daemon_support/agents.rs"]
mod agent_support;

mod scratch_support;

use std::fs;
use std::path::Path;

use noetaxis_protocol::local;
use noetaxis_protocol::{
    AgentState, AgentStateReason, AgentTranscriptEntry, AgentTranscriptItem, AgentTurnOutcome,
    AgentTurnResult, BoundedText, DEFAULT_RESUME_MESSAGE, ErrorCode, Event, EventType, Principal,
};
use serde_json::{Value, json};

use agent_support::{
    Events, FakeClaude, appended, create, desk, init, message, result, resume, show, text,
    tool_result, tool_use, transcript, turn,
};
use daemon_support::{Client, Daemon, websocket_handshake};
use scratch_support::Scratch;

/// The user message of the replayed turns: the one of the capture.
const PROMPT: &str = "Run the shell command `echo noetaxis-capture` with the Bash tool, then \
                      answer in one short sentence with what it printed.";

/// The captured transcript: its lines as Claude Code wrote them, after the
/// scrub, and each parsed.
struct Capture {
    lines: Vec<(String, Value)>,
}

impl Capture {
    /// The committed fixture.
    fn read() -> Self {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/claude-code/transcript.jsonl");
        let text = fs::read_to_string(path).unwrap();
        let lines: Vec<(String, Value)> = text
            .lines()
            .map(|line| (line.to_owned(), serde_json::from_str(line).unwrap()))
            .collect();
        assert!(!lines.is_empty());
        Self { lines }
    }

    /// The lines of the type `kind`.
    fn of_type(&self, kind: &str) -> Vec<&Value> {
        self.lines
            .iter()
            .map(|(_, value)| value)
            .filter(|value| value["type"] == kind)
            .collect()
    }

    /// The Claude Code session ID of its `system` line of subtype `init`.
    fn session_id(&self) -> String {
        let init = self
            .of_type("system")
            .into_iter()
            .find(|line| line["subtype"] == "init")
            .expect("the capture has an init line");
        init["session_id"].as_str().unwrap().to_owned()
    }

    /// The result of the turn, from its `result` line.
    fn result(&self) -> AgentTurnResult {
        let results = self.of_type("result");
        let [line] = results.as_slice() else {
            panic!("the capture has {} result lines", results.len());
        };
        let success = line["subtype"] == "success" && line["is_error"] != json!(true);
        AgentTurnResult {
            outcome: if success {
                AgentTurnOutcome::Success
            } else {
                AgentTurnOutcome::Error
            },
            text: whole(line["result"].as_str().unwrap()),
            duration_ms: line["duration_ms"].as_u64(),
        }
    }

    /// In the order of the capture: an assistant message per `text` block
    /// and a tool call per `tool_use` block of its `assistant` lines, a tool
    /// result per `tool_result` block of its `user` lines, and the turn's
    /// result.
    fn expected(&self) -> Vec<AgentTranscriptEntry> {
        let mut entries = Vec::new();
        for (_, line) in &self.lines {
            let blocks = line["message"]["content"].as_array();
            match line["type"].as_str() {
                Some("assistant") => {
                    for block in blocks.unwrap() {
                        match block["type"].as_str() {
                            Some("text") => entries.push(AgentTranscriptEntry::AssistantMessage {
                                text: whole(block["text"].as_str().unwrap()),
                            }),
                            Some("tool_use") => entries.push(AgentTranscriptEntry::ToolCall {
                                tool_use_id: block["id"].as_str().unwrap().to_owned(),
                                tool: block["name"].as_str().unwrap().to_owned(),
                                input: whole(&block["input"].to_string()),
                            }),
                            _ => {}
                        }
                    }
                }
                Some("user") => {
                    for block in blocks.unwrap() {
                        if block["type"] == "tool_result" {
                            entries.push(AgentTranscriptEntry::ToolResult {
                                tool_use_id: block["tool_use_id"].as_str().unwrap().to_owned(),
                                is_error: block["is_error"] == json!(true),
                                content: whole(
                                    block["content"]
                                        .as_str()
                                        .expect("the capture's tool result is a text"),
                                ),
                            });
                        }
                    }
                }
                Some("result") => entries.push(AgentTranscriptEntry::TurnResult(self.result())),
                _ => {}
            }
        }
        entries
    }

    /// The fake's steps that write every line for which `keep` is true, as
    /// it is.
    fn steps(&self, keep: impl Fn(&Value) -> bool) -> Vec<Value> {
        self.lines
            .iter()
            .filter(|(_, value)| keep(value))
            .map(|(line, _)| json!({ "raw": line }))
            .collect()
    }

    /// The captured line that a scenario line `made` stands for: the line
    /// of its type, of its subtype when it has one, and of the type of its
    /// first content block when it has one.
    fn line_like(&self, made: &Value) -> &Value {
        let first_block = |line: &Value| line["message"]["content"][0]["type"].clone();
        self.of_type(made["type"].as_str().unwrap())
            .into_iter()
            .find(|line| {
                (made.get("subtype").is_none() || line["subtype"] == made["subtype"])
                    && (made["message"]["content"].is_null()
                        || first_block(line) == first_block(made))
            })
            .unwrap_or_else(|| panic!("the capture has no line like {made}"))
    }
}

fn whole(text: &str) -> BoundedText {
    BoundedText {
        text: text.to_owned(),
        truncated: false,
    }
}

/// The entries of `items` of the kinds the capture's lines make beside the
/// progress notes: assistant messages, tool calls, tool results and turn
/// results.
fn replayed(items: &[AgentTranscriptItem]) -> Vec<AgentTranscriptEntry> {
    items
        .iter()
        .map(|item| item.entry.clone())
        .filter(|entry| {
            matches!(
                entry,
                AgentTranscriptEntry::AssistantMessage { .. }
                    | AgentTranscriptEntry::ToolCall { .. }
                    | AgentTranscriptEntry::ToolResult { .. }
                    | AgentTranscriptEntry::TurnResult(_)
            )
        })
        .collect()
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

/// The user message of the stream-json line the fake read.
fn stdin_message(line: &Value) -> String {
    let parsed: Value = serde_json::from_str(line["line"].as_str().unwrap()).unwrap();
    parsed["message"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// The last event of `events`, which ends the turn of `id`, with its state.
fn turn_end<'a>(events: &'a [Event], id: &str) -> &'a Event {
    let last = events.last().unwrap();
    assert_eq!(
        (&last.event_type, last.subject_id.as_str()),
        (&EventType::AgentTurnEnded, id),
        "{last:?}"
    );
    last
}

/// Checks that `left` is part of `right`: every field of an object is in the
/// other with a value of the same shape, and every element of an array is
/// like the element of the other of its `type`, or its first.
fn assert_shape(left: &Value, right: &Value, path: &str) {
    match (left, right) {
        (Value::Object(left), Value::Object(right)) => {
            for (name, value) in left {
                let other = right
                    .get(name)
                    .unwrap_or_else(|| panic!("the capture has no field {path}.{name}"));
                assert_shape(value, other, &format!("{path}.{name}"));
            }
        }
        (Value::Array(left), Value::Array(right)) => {
            for item in left {
                let other = right
                    .iter()
                    .find(|other| item.get("type").is_some() && other["type"] == item["type"])
                    .or(right.first());
                if let Some(other) = other {
                    assert_shape(item, other, &format!("{path}[]"));
                }
            }
        }
        (Value::String(_), Value::String(_))
        | (Value::Number(_), Value::Number(_))
        | (Value::Bool(_), Value::Bool(_))
        | (Value::Null, Value::Null) => {}
        _ => panic!("{path} is {left} in the scenario but {right} in the capture"),
    }
}

#[test]
fn a_replayed_capture_reaches_the_event_stream_and_the_block_state() {
    let capture = Capture::read();
    let session = capture.session_id();
    let expected = capture.expected();
    let final_result = capture.result();
    // The capture holds each of the four things the block must record.
    assert!(
        expected
            .iter()
            .any(|entry| matches!(entry, AgentTranscriptEntry::AssistantMessage { .. }))
    );
    assert!(
        expected
            .iter()
            .any(|entry| matches!(entry, AgentTranscriptEntry::ToolCall { .. }))
    );
    assert!(
        expected
            .iter()
            .any(|entry| matches!(entry, AgentTranscriptEntry::ToolResult { .. }))
    );
    assert_eq!(final_result.outcome, AgentTurnOutcome::Success);

    // The first turn replays the capture; the second stops before its
    // result and fails; the resume replays it again.
    let turns = [
        turn(capture.steps(|_| true)),
        json!({
            "steps": capture.steps(|line| line["type"] != "result"),
            "exit_code": 1,
        }),
        turn(capture.steps(|_| true)),
    ];
    let dir: Scratch = scratch_support::scratch("noetaxis-daemon-agent-replay", "replay");
    fs::create_dir_all(&dir).unwrap();
    let Some(fake) = FakeClaude::install(&dir.join("bin"), &turns) else {
        return;
    };
    let daemon = Daemon::start_with(&dir.join("state"), |command| fake.configure(command));
    let mut client = daemon.client();
    let (workspace_id, session_id) = desk(&mut client);
    let mut events = Events::local(&daemon, &workspace_id, 0);

    let block = create(&mut client, &session_id, PROMPT);
    let id = block.id.clone();
    let first = events.until_turn_ends(&id);

    // The event stream: the capture's items, its session ID and its final
    // status.
    let from_events = appended(&first, &id);
    assert_eq!(replayed(&from_events), expected);
    assert_eq!(
        from_events[0].entry,
        AgentTranscriptEntry::UserMessage {
            sender: Principal::LocalOwner,
            text: whole(PROMPT),
        }
    );
    assert!(
        from_events
            .iter()
            .all(|item| !matches!(item.entry, AgentTranscriptEntry::InvalidLine { .. })),
        "{from_events:?}"
    );
    let recorded: Vec<&Event> = first
        .iter()
        .filter(|event| event.event_type == EventType::AgentSessionRecorded)
        .collect();
    assert_eq!(recorded.len(), 1, "{first:?}");
    assert_eq!(recorded[0].subject_id, id);
    assert_eq!(
        recorded[0].payload["claude_code_session_id"],
        session.as_str()
    );
    let ended = turn_end(&first, &id);
    assert_eq!(ended.payload["state"], "idle");
    assert_eq!(ended.payload["state_reason"], "turn_completed");
    assert_eq!(
        ended.payload["result"],
        serde_json::to_value(&final_result).unwrap()
    );

    // The block's state through the protocol: the same items, read by
    // pages, the session ID and the final status.
    let shown = show(&mut client, &id);
    assert_eq!(shown.state, AgentState::Idle);
    assert_eq!(shown.state_reason, Some(AgentStateReason::TurnCompleted));
    assert_eq!(
        shown.claude_code_session_id.as_deref(),
        Some(session.as_str())
    );
    assert_eq!(shown.last_turn.as_ref(), Some(&final_result));
    let items = transcript(&mut client, &id, 2);
    assert_eq!(items, from_events);
    assert_eq!(shown.transcript_len, items.len() as u64);
    assert_eq!(replayed(&items), expected);

    // The fake was started once, as a new session, and read the message.
    let invocations = fake.invocations();
    assert_eq!(invocations.len(), 1);
    assert!(!arguments(&invocations[0]).contains(&"--resume".to_owned()));

    // A message starts Claude Code again on the capture's session; the
    // turn whose output stops before the result fails.
    message(&mut client, &id, "Say it once more.");
    let second = events.until_turn_ends(&id);
    let ended = turn_end(&second, &id);
    assert_eq!(ended.payload["state"], "failed");
    assert_eq!(ended.payload["result"], Value::Null);
    let without_result: Vec<AgentTranscriptEntry> = expected
        .iter()
        .filter(|entry| !matches!(entry, AgentTranscriptEntry::TurnResult(_)))
        .cloned()
        .collect();
    assert_eq!(replayed(&appended(&second, &id)), without_result);
    let shown = show(&mut client, &id);
    assert_eq!(
        (shown.state, shown.state_reason),
        (AgentState::Failed, Some(AgentStateReason::ProcessFailed))
    );
    assert_eq!(shown.last_turn.as_ref(), Some(&final_result));

    // A resume replays it whole on the same session.
    resume(&mut client, &id, &json!({}));
    let third = events.until_turn_ends(&id);
    assert_eq!(turn_end(&third, &id).payload["state"], "idle");
    assert_eq!(replayed(&appended(&third, &id)), expected);
    let invocations = fake.invocations();
    assert_eq!(invocations.len(), 3);
    for invocation in &invocations[1..] {
        let args = arguments(invocation);
        assert_eq!(args[args.len() - 2..], ["--resume", session.as_str()]);
    }
    let read: Vec<(u64, String)> = fake
        .stdin()
        .iter()
        .map(|line| (line["invocation"].as_u64().unwrap(), stdin_message(line)))
        .collect();
    assert_eq!(
        read,
        [
            (1, PROMPT.to_owned()),
            (2, "Say it once more.".to_owned()),
            (3, DEFAULT_RESUME_MESSAGE.to_owned()),
        ]
    );
    let all = transcript(&mut client, &id, 500);
    assert_eq!(all[..items.len()], items);
    assert_eq!(show(&mut client, &id).transcript_len, all.len() as u64);

    // Nothing of it is served without the local token.
    let mut stranger = Client::connect(daemon.address(), None);
    assert_eq!(
        stranger
            .get(&local::agent_transcript_uri(&id, 0, 10))
            .error(401)
            .code,
        ErrorCode::Unauthenticated
    );
    assert_eq!(
        stranger
            .upgrade(&local::events_path(&workspace_id))
            .error(401)
            .code,
        ErrorCode::Unauthenticated
    );
    assert_eq!(
        websocket_handshake(daemon.address(), &local::events_path(&workspace_id), None).status,
        401
    );
    drop(stranger);
    drop(client);

    // The replay of a real capture, its unknown line types and fields
    // included, writes nothing on the log at the default level.
    let readiness = daemon.readiness().to_owned();
    let stopped = daemon.stop();
    assert_eq!(stopped.stdout, format!("{readiness}\n"));
    assert_eq!(stopped.stderr, "");

    // The block is store state: a daemon started again on the state
    // directory, with no Claude Code of its own, serves it unchanged and
    // starts nothing.
    let daemon = Daemon::start(&dir.join("state"));
    let mut client = daemon.client();
    assert_eq!(transcript(&mut client, &id, 500), all);
    let again = show(&mut client, &id);
    assert_eq!(
        (again.state, again.claude_code_session_id.as_deref()),
        (AgentState::Idle, Some(session.as_str()))
    );
    assert_eq!(again.last_turn, Some(final_result));
    assert_eq!(fake.invocations().len(), 3);
}

#[test]
fn the_scenario_lines_of_the_agent_tests_have_the_shape_of_the_capture() {
    let capture = Capture::read();
    let session = capture.session_id();
    for step in [
        init(&session),
        text(&session, "Three regions."),
        tool_use(&session, "toolu_x", "Bash", &json!({"command": "ls"})),
        tool_result(&session, "toolu_x", "a\nb"),
        result(&session, "Three regions."),
    ] {
        let made = &step["emit"];
        assert_shape(
            made,
            capture.line_like(made),
            made["type"].as_str().unwrap(),
        );
    }
}
