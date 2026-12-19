//! Checks that `docs/protocol/v1.md` names every wire spelling of version 1,
//! so a new error code, event type, close reason, stream message or path
//! cannot ship without its documentation.
//!
//! Every list comes from the crate itself, never from a copy kept here:
//!
//! - the error codes are [`ErrorCode::KNOWN`], each with its
//!   [`ErrorCode::http_status`];
//! - the event types are [`EventType::KNOWN`];
//! - the close reasons are [`DisconnectReason::ALL`], each with its
//!   [`DisconnectReason::close_code`];
//! - the stream message types are the serde `type` of one value of every
//!   variant but `Unknown` of the event stream's [`ClientMessage`] and
//!   [`ServerMessage`] and of a terminal output stream's
//!   [`TerminalClientMessage`] and [`TerminalServerMessage`], whose variant
//!   lists [`client_messages`], [`server_messages`],
//!   [`terminal_client_messages`] and [`terminal_server_messages`] are
//!   guarded by exhaustive matches without a wildcard arm;
//! - the paths are the string of every `pub const <NAME>_PATH: &str = "...";`
//!   declaration of `src/local.rs` and `src/remote.rs` ([`declared_paths`]);
//! - the Agent block states, state reasons, turn outcomes, permission
//!   outcomes and invalid line reasons are the `KNOWN` lists of
//!   [`AgentState`], [`AgentStateReason`], [`AgentTurnOutcome`],
//!   [`AgentPermissionOutcome`] and [`InvalidLineReason`];
//! - the transcript entry kinds are the serde `kind` of one value of every
//!   variant but `Unknown` of [`AgentTranscriptEntry`], whose list
//!   [`transcript_entries`] is guarded by an exhaustive match without a
//!   wildcard arm;
//! - the caps of an Agent block are [`AGENT_CAPS`], each a constant of the
//!   crate with its value.
//!
//! A spelling counts as named only as a whole backticked span or a whole JSON
//! string ([`spellings`]), so `internal` cannot hide inside another word.
//! A path also counts in a backticked span after an HTTP method and before a
//! query string, such as `` `GET /v1/workspaces` `` or
//! `` `/v1/artifacts/{artifact_id}/page?offset=N&limit=M` `` ([`names_path`]).
//! A status or close code, and a cap's value, counts only in a table row whose
//! cells hold the backticked code, reason or constant name and the number
//! ([`has_row`]).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use noetaxis_protocol::{
    AgentPermissionOutcome, AgentState, AgentStateReason, AgentTranscriptEntry, AgentTurnOutcome,
    AgentTurnResult, BoundedText, ClientMessage, DEFAULT_TRANSCRIPT_PAGE_ITEMS, DisconnectReason,
    ErrorBody, ErrorCode, Event, EventFrame, EventType, Follow, Following, InvalidLineReason,
    MAX_AGENT_EXCERPT_BYTES, MAX_AGENT_LINE_BYTES, MAX_AGENT_MESSAGE_BYTES,
    MAX_AGENT_TOOL_INPUT_BYTES, MAX_AGENT_TOOL_RESULT_BYTES, MAX_TRANSCRIPT_PAGE_ITEMS,
    PROTOCOL_VERSION, Principal, ResnapshotRequired, ServerMessage, Subscribe, Subscribed,
    TerminalClientMessage, TerminalEnded, TerminalExitReason, TerminalExitStatus,
    TerminalResnapshotRequired, TerminalServerMessage, TerminalState, local, remote,
};
use serde::Serialize;
use serde_json::Value;

/// The root of the protocol crate.
fn crate_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
}

/// The value of every `pub const <NAME>_PATH: &str = "...";` declaration of
/// `source`, by name.
fn declared_paths(source: &str) -> Vec<(String, String)> {
    source
        .lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix("pub const ")?;
            let (name, rest) = rest.split_once(": &str = \"")?;
            let value = rest.strip_suffix("\";")?;
            name.ends_with("_PATH")
                .then(|| (name.to_owned(), value.to_owned()))
        })
        .collect()
}

/// The text of every backticked span outside code blocks and of every JSON
/// string of `text`, each whole.
fn spellings(text: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut in_block = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            in_block = !in_block;
            continue;
        }
        if !in_block {
            let segments: Vec<&str> = line.split('`').collect();
            // An odd count of segments closes every span the line opens.
            if segments.len() % 2 == 1 {
                found.extend(
                    segments
                        .iter()
                        .skip(1)
                        .step_by(2)
                        .map(|span| (*span).to_owned()),
                );
            }
        }
        found.extend(json_strings(line));
    }
    found
}

/// The content of every double-quoted string of `line`, with `\"` kept in
/// the string it escapes.
fn json_strings(line: &str) -> Vec<String> {
    let mut strings = Vec::new();
    let mut current: Option<String> = None;
    let mut escaped = false;
    for c in line.chars() {
        match current.as_mut() {
            None if c == '"' => current = Some(String::new()),
            None => {}
            Some(string) if escaped => {
                string.push(c);
                escaped = false;
            }
            Some(_) if c == '\\' => escaped = true,
            Some(_) if c == '"' => strings.extend(current.take()),
            Some(string) => string.push(c),
        }
    }
    strings
}

/// Whether one of `spellings` names `path`: the whole span, after an
/// optional HTTP method, is the path or the path with a query string.
fn names_path(spellings: &BTreeSet<String>, path: &str) -> bool {
    spellings.iter().any(|span| {
        let target = match span.split_once(' ') {
            Some((method, rest))
                if !method.is_empty() && method.chars().all(|c| c.is_ascii_uppercase()) =>
            {
                rest
            }
            _ => span.as_str(),
        };
        target == path
            || target
                .strip_prefix(path)
                .is_some_and(|rest| rest.starts_with('?'))
    })
}

/// Whether a table row of `text` has a cell that is `name` in backticks and
/// a cell that is `number`.
fn has_row(text: &str, name: &str, number: u64) -> bool {
    let name = format!("`{name}`");
    let number = number.to_string();
    text.lines()
        .filter(|line| line.trim_start().starts_with('|'))
        .any(|line| {
            let cells: Vec<&str> = line.split('|').map(str::trim).collect();
            cells.contains(&name.as_str()) && cells.contains(&number.as_str())
        })
}

/// Every cap of an Agent block, by the name of its constant, with its value.
const AGENT_CAPS: [(&str, u64); 7] = [
    ("MAX_AGENT_MESSAGE_BYTES", MAX_AGENT_MESSAGE_BYTES as u64),
    (
        "MAX_AGENT_TOOL_INPUT_BYTES",
        MAX_AGENT_TOOL_INPUT_BYTES as u64,
    ),
    (
        "MAX_AGENT_TOOL_RESULT_BYTES",
        MAX_AGENT_TOOL_RESULT_BYTES as u64,
    ),
    ("MAX_AGENT_EXCERPT_BYTES", MAX_AGENT_EXCERPT_BYTES as u64),
    ("MAX_AGENT_LINE_BYTES", MAX_AGENT_LINE_BYTES as u64),
    (
        "DEFAULT_TRANSCRIPT_PAGE_ITEMS",
        DEFAULT_TRANSCRIPT_PAGE_ITEMS,
    ),
    ("MAX_TRANSCRIPT_PAGE_ITEMS", MAX_TRANSCRIPT_PAGE_ITEMS),
];

/// One value of every [`AgentTranscriptEntry`] variant but `Unknown`; each
/// passes [`listed_transcript_entry`].
fn transcript_entries() -> Vec<AgentTranscriptEntry> {
    let text = || BoundedText::new("x", 1);
    vec![
        AgentTranscriptEntry::UserMessage {
            sender: Principal::LocalOwner,
            text: text(),
        },
        AgentTranscriptEntry::AssistantMessage { text: text() },
        AgentTranscriptEntry::ToolCall {
            tool_use_id: "toolu_a".to_owned(),
            tool: "Read".to_owned(),
            input: text(),
        },
        AgentTranscriptEntry::ToolResult {
            tool_use_id: "toolu_a".to_owned(),
            is_error: false,
            content: text(),
        },
        AgentTranscriptEntry::Progress { text: text() },
        AgentTranscriptEntry::PermissionRequest {
            tool_use_id: "toolu_a".to_owned(),
            tool: "Read".to_owned(),
            input: text(),
            approval_id: None,
        },
        AgentTranscriptEntry::PermissionOutcome {
            tool_use_id: "toolu_a".to_owned(),
            outcome: AgentPermissionOutcome::Allow,
            approval_id: None,
            decided_by: None,
        },
        AgentTranscriptEntry::TurnResult(AgentTurnResult {
            outcome: AgentTurnOutcome::Success,
            text: text(),
            duration_ms: None,
        }),
        AgentTranscriptEntry::InvalidLine {
            reason: InvalidLineReason::NotJson,
            excerpt: text(),
        },
    ]
}

/// Whether [`transcript_entries`] lists the variant of `entry`; `Unknown`
/// has no wire `kind` of its own.
/// The match has no wildcard arm, so a new variant does not compile until it
/// is added here and a value of it to [`transcript_entries`].
fn listed_transcript_entry(entry: &AgentTranscriptEntry) -> bool {
    match entry {
        AgentTranscriptEntry::UserMessage { .. }
        | AgentTranscriptEntry::AssistantMessage { .. }
        | AgentTranscriptEntry::ToolCall { .. }
        | AgentTranscriptEntry::ToolResult { .. }
        | AgentTranscriptEntry::Progress { .. }
        | AgentTranscriptEntry::PermissionRequest { .. }
        | AgentTranscriptEntry::PermissionOutcome { .. }
        | AgentTranscriptEntry::TurnResult(_)
        | AgentTranscriptEntry::InvalidLine { .. } => true,
        AgentTranscriptEntry::Unknown => false,
    }
}

/// The serde `kind` of every transcript entry, each of which a variant
/// lists once.
fn transcript_entry_kinds() -> Vec<String> {
    let kinds: Vec<String> = transcript_entries()
        .iter()
        .map(|entry| {
            assert!(listed_transcript_entry(entry), "{entry:?} is not listed");
            match serde_json::to_value(entry).unwrap().get("kind") {
                Some(Value::String(kind)) => kind.clone(),
                other => panic!("a transcript entry has no string `kind`: {other:?}"),
            }
        })
        .collect();
    let distinct: BTreeSet<&String> = kinds.iter().collect();
    assert_eq!(
        distinct.len(),
        kinds.len(),
        "a transcript entry variant is listed twice: {kinds:?}"
    );
    kinds
}

/// Every Agent block state, state reason, turn outcome, permission outcome
/// and invalid line reason, as its wire text.
fn agent_wire_texts() -> Vec<String> {
    let mut texts = Vec::new();
    texts.extend(AgentState::KNOWN.iter().map(ToString::to_string));
    texts.extend(AgentStateReason::KNOWN.iter().map(ToString::to_string));
    texts.extend(AgentTurnOutcome::KNOWN.iter().map(ToString::to_string));
    texts.extend(
        AgentPermissionOutcome::KNOWN
            .iter()
            .map(ToString::to_string),
    );
    texts.extend(InvalidLineReason::KNOWN.iter().map(ToString::to_string));
    texts
}

/// One value of every [`ClientMessage`] variant but `Unknown`; each passes
/// [`listed_client_message`].
fn client_messages() -> Vec<ClientMessage> {
    vec![ClientMessage::Subscribe(Subscribe {
        versions: vec![PROTOCOL_VERSION],
        after: 0,
    })]
}

/// Whether [`client_messages`] lists the variant of `message`; `Unknown` has
/// no wire `type` of its own.
/// The match has no wildcard arm, so a new variant does not compile until it
/// is added here and a value of it to [`client_messages`].
fn listed_client_message(message: &ClientMessage) -> bool {
    match message {
        ClientMessage::Subscribe(_) => true,
        ClientMessage::Unknown => false,
    }
}

/// One value of every [`ServerMessage`] variant but `Unknown`; each passes
/// [`listed_server_message`].
fn server_messages() -> Vec<ServerMessage> {
    vec![
        ServerMessage::Subscribed(Subscribed {
            version: PROTOCOL_VERSION,
            after: 0,
            latest_seq: 1,
        }),
        ServerMessage::Event(EventFrame {
            event: Event {
                seq: 1,
                id: "evt_01jfz8m7r1n5c2h3k4p5q6r7s9".to_owned(),
                event_type: EventType::WorkspaceCreated,
                subject_id: "ws_01jfz8m7r1n5c2h3k4p5q6r7s8".to_owned(),
                payload: serde_json::json!({"name": "sales"}),
                recorded_at: 1_797_498_000_000,
            },
        }),
        ServerMessage::ResnapshotRequired(ResnapshotRequired {
            first_available_seq: 41,
            latest_seq: 90,
        }),
        ServerMessage::Error(ErrorBody::new(ErrorCode::Internal, "m")),
    ]
}

/// Whether [`server_messages`] lists the variant of `message`; `Unknown` has
/// no wire `type` of its own.
/// The match has no wildcard arm, so a new variant does not compile until it
/// is added here and a value of it to [`server_messages`].
fn listed_server_message(message: &ServerMessage) -> bool {
    match message {
        ServerMessage::Subscribed(_)
        | ServerMessage::Event(_)
        | ServerMessage::ResnapshotRequired(_)
        | ServerMessage::Error(_) => true,
        ServerMessage::Unknown => false,
    }
}

/// One value of every [`TerminalClientMessage`] variant but `Unknown`; each
/// passes [`listed_terminal_client_message`].
fn terminal_client_messages() -> Vec<TerminalClientMessage> {
    vec![TerminalClientMessage::Follow(Follow {
        versions: vec![PROTOCOL_VERSION],
        from: 0,
    })]
}

/// Whether [`terminal_client_messages`] lists the variant of `message`;
/// `Unknown` has no wire `type` of its own.
/// The match has no wildcard arm, so a new variant does not compile until it
/// is added here and a value of it to [`terminal_client_messages`].
fn listed_terminal_client_message(message: &TerminalClientMessage) -> bool {
    match message {
        TerminalClientMessage::Follow(_) => true,
        TerminalClientMessage::Unknown => false,
    }
}

/// One value of every [`TerminalServerMessage`] variant but `Unknown`; each
/// passes [`listed_terminal_server_message`].
fn terminal_server_messages() -> Vec<TerminalServerMessage> {
    vec![
        TerminalServerMessage::Following(Following {
            version: PROTOCOL_VERSION,
            from: 0,
            output_offset: 12,
        }),
        TerminalServerMessage::ResnapshotRequired(TerminalResnapshotRequired {
            first_available_offset: 900,
            output_offset: 1500,
        }),
        TerminalServerMessage::Ended(TerminalEnded {
            state: TerminalState::Exited,
            exit_status: Some(TerminalExitStatus::Code { code: 0 }),
            exit_reason: Some(TerminalExitReason::ProcessExited),
            output_offset: 1500,
        }),
        TerminalServerMessage::Error(ErrorBody::new(ErrorCode::UnknownTerminal, "m")),
    ]
}

/// Whether [`terminal_server_messages`] lists the variant of `message`;
/// `Unknown` has no wire `type` of its own.
/// The match has no wildcard arm, so a new variant does not compile until it
/// is added here and a value of it to [`terminal_server_messages`].
fn listed_terminal_server_message(message: &TerminalServerMessage) -> bool {
    match message {
        TerminalServerMessage::Following(_)
        | TerminalServerMessage::ResnapshotRequired(_)
        | TerminalServerMessage::Ended(_)
        | TerminalServerMessage::Error(_) => true,
        TerminalServerMessage::Unknown => false,
    }
}

/// The serde `type` of `message`.
fn wire_type(message: &impl Serialize) -> String {
    match serde_json::to_value(message).unwrap() {
        Value::Object(object) => match object.get("type") {
            Some(Value::String(text)) => text.clone(),
            other => panic!("a stream message has no string `type`: {other:?}"),
        },
        other => panic!("a stream message is not an object: {other}"),
    }
}

/// The wire `type` of every message of one stream, client and server, each
/// of which a variant lists once.
fn distinct_types(stream: &str, types: Vec<String>) -> Vec<String> {
    let distinct: BTreeSet<&String> = types.iter().collect();
    assert_eq!(
        distinct.len(),
        types.len(),
        "a variant of the {stream} is listed twice: {types:?}"
    );
    types
}

/// The wire `type` of every stream message, client and server, of the event
/// stream and of a terminal's output stream; the two streams share the
/// `type` of their `resnapshot_required` and `error` messages.
fn stream_message_types() -> Vec<String> {
    let clients = client_messages();
    let servers = server_messages();
    for message in &clients {
        assert!(listed_client_message(message), "{message:?} is not listed");
    }
    for message in &servers {
        assert!(listed_server_message(message), "{message:?} is not listed");
    }
    let terminal_clients = terminal_client_messages();
    let terminal_servers = terminal_server_messages();
    for message in &terminal_clients {
        assert!(
            listed_terminal_client_message(message),
            "{message:?} is not listed"
        );
    }
    for message in &terminal_servers {
        assert!(
            listed_terminal_server_message(message),
            "{message:?} is not listed"
        );
    }
    let mut types = distinct_types(
        "event stream",
        clients
            .iter()
            .map(wire_type)
            .chain(servers.iter().map(wire_type))
            .collect(),
    );
    types.extend(distinct_types(
        "terminal output stream",
        terminal_clients
            .iter()
            .map(wire_type)
            .chain(terminal_servers.iter().map(wire_type))
            .collect(),
    ));
    types
}

/// Every path of version 1, from the declarations of the crate's sources.
fn version_1_paths() -> Vec<(String, String)> {
    let mut paths = Vec::new();
    for file in ["src/local.rs", "src/remote.rs"] {
        paths.extend(declared_paths(&read(&crate_root().join(file))));
    }
    let values: Vec<&str> = paths.iter().map(|(_, value)| value.as_str()).collect();
    assert!(
        values.contains(&local::NEGOTIATE_PATH) && values.contains(&remote::ENROLL_PATH),
        "the path scan missed NEGOTIATE_PATH or ENROLL_PATH; it found {values:?}"
    );
    paths
}

#[test]
fn version_1_document_names_every_error_code_event_type_close_code_stream_message_and_path() {
    let text = read(&crate_root().join("../../docs/protocol/v1.md"));
    let named = spellings(&text);
    let mut missing = Vec::new();

    for code in ErrorCode::KNOWN {
        let status = code.http_status();
        if !named.contains(code.as_str()) {
            missing.push(format!("error code `{code}`"));
        } else if !has_row(&text, code.as_str(), u64::from(status)) {
            missing.push(format!(
                "a table row of error code `{code}` with status {status}"
            ));
        }
    }
    for event_type in EventType::KNOWN {
        if !named.contains(event_type.as_str()) {
            missing.push(format!("event type `{event_type}`"));
        }
    }
    for reason in DisconnectReason::ALL {
        let close_code = reason.close_code();
        if !named.contains(reason.as_str()) {
            missing.push(format!("close reason `{reason}`"));
        } else if !has_row(&text, reason.as_str(), u64::from(close_code)) {
            missing.push(format!(
                "a table row of close reason `{reason}` with close code {close_code}"
            ));
        }
    }
    for message_type in stream_message_types() {
        if !named.contains(&message_type) {
            missing.push(format!("stream message type `{message_type}`"));
        }
    }
    for (name, path) in version_1_paths() {
        if !names_path(&named, &path) {
            missing.push(format!("path `{path}` ({name})"));
        }
    }

    assert!(
        missing.is_empty(),
        "docs/protocol/v1.md does not name:\n{}",
        missing.join("\n")
    );
}

#[test]
fn version_1_document_names_every_agent_block_state_reason_outcome_entry_kind_and_cap() {
    let text = read(&crate_root().join("../../docs/protocol/v1.md"));
    let named = spellings(&text);
    let mut missing = Vec::new();

    for wire in agent_wire_texts() {
        if !named.contains(&wire) {
            missing.push(format!("Agent block value `{wire}`"));
        }
    }
    for kind in transcript_entry_kinds() {
        if !named.contains(&kind) {
            missing.push(format!("transcript entry kind `{kind}`"));
        }
    }
    for (name, value) in AGENT_CAPS {
        if !has_row(&text, name, value) {
            missing.push(format!("a table row of cap `{name}` with value {value}"));
        }
    }

    assert!(
        missing.is_empty(),
        "docs/protocol/v1.md does not name:\n{}",
        missing.join("\n")
    );
}

#[test]
fn the_spelling_matchers_take_only_whole_spans_strings_and_rows() {
    let text = "\
The daemon failed internally, see `internal_error` and `/v1/devices/enroll`.
A `GET /v1/devices` and `/v1/artifacts/{artifact_id}/page?offset=N` and `/v1/queries/{query_id}x`.
An unclosed `span here.

```json
{\"code\": \"row_limit\", \"message\": \"a \\\"quoted\\\" word\"}
```

```text
`inside_a_block`
```

| `slow_consumer` | 4000 | text |
| `going_away` | text 1001 |
";
    let named = spellings(text);
    assert!(!named.contains("internal"));
    assert!(named.contains("internal_error"));
    assert!(named.contains("row_limit"));
    assert!(named.contains("a \"quoted\" word"));
    assert!(!named.contains("span here."));
    assert!(!named.contains("inside_a_block"));

    assert!(names_path(&named, "/v1/devices/enroll"));
    assert!(names_path(&named, "/v1/devices"));
    assert!(names_path(&named, "/v1/artifacts/{artifact_id}/page"));
    assert!(!names_path(&named, "/v1/artifacts/{artifact_id}"));
    assert!(!names_path(&named, "/v1/queries/{query_id}"));
    assert!(!names_path(&named, "/v1/workspaces"));

    assert!(has_row(text, "slow_consumer", 4000));
    assert!(!has_row(text, "slow_consumer", 400));
    assert!(!has_row(text, "going_away", 1001));

    assert_eq!(
        declared_paths(
            "pub const A_PATH: &str = \"/a\";\n    pub const B_PATH: &str = \"/b\";\n\
             pub const A_FILE: &str = \"f\";\npub const N: u64 = 1;\n"
        ),
        [
            ("A_PATH".to_owned(), "/a".to_owned()),
            ("B_PATH".to_owned(), "/b".to_owned())
        ]
    );
}
