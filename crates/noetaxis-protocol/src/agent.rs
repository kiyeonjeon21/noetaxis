//! Agent blocks: a Claude Code session the daemon runs headless in a
//! session, whose transcript and status every attached client reads.
//!
//! A client creates an Agent block in a session with
//! [`CreateAgentBlockRequest`], the first user message; the block's ID is a
//! `blk_` ID of a block of type `agent`.
//! Its [`AgentBlock`] record holds its [`AgentState`] with the
//! [`AgentStateReason`] it moved there for, the Claude Code session ID the
//! daemon recorded from Claude Code's output, the [`AgentTurnResult`] of its
//! last turn and the length of its transcript.
//!
//! The transcript is append-only: every [`AgentTranscriptItem`] has an index
//! of its own in the block, from 1, and once recorded never changes.
//! An item is one [`AgentTranscriptEntry`]: a user message with the
//! principal that sent it, an assistant message, a tool call, a tool result,
//! a progress note, a permission request and its outcome, a turn result, or
//! an output line the daemon could not read, flagged.
//! A client reads it by pages ([`AgentTranscriptResponse`]) after the index
//! it has, at most [`MAX_TRANSCRIPT_PAGE_ITEMS`] at a time.
//!
//! Every text that comes from Claude Code is bounded by a cap of this module
//! and kept as a [`BoundedText`], whose `truncated` flag tells whether the
//! daemon cut it: [`MAX_AGENT_MESSAGE_BYTES`] for a message and a turn's
//! result text, [`MAX_AGENT_TOOL_INPUT_BYTES`] for a tool's input,
//! [`MAX_AGENT_TOOL_RESULT_BYTES`] for a tool's result and
//! [`MAX_AGENT_EXCERPT_BYTES`] for a progress note and the excerpt of an
//! unreadable line; an output line longer than [`MAX_AGENT_LINE_BYTES`] is
//! not read and is recorded as flagged instead.
//!
//! Claude Code asks the daemon before it uses a tool, through the permission
//! tool of the MCP server the daemon gave the block
//! ([`AgentPermissionRequest`]); the daemon answers allow, deny or, while an
//! approval waits for a person, pending ([`AgentPermissionResponse`]).
//!
//! Compatibility: a state, state reason, turn outcome, permission outcome or
//! invalid line reason this crate does not know keeps its text as `Unknown`,
//! and a transcript entry of a kind it does not know reads as
//! [`AgentTranscriptEntry::Unknown`], which a client skips.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::message::{Approval, ApprovalDecider, Principal};

/// The most bytes of one user message, and of the text the daemon keeps of
/// an assistant message or of a turn's result.
pub const MAX_AGENT_MESSAGE_BYTES: usize = 65_536;

/// The most bytes the daemon keeps of a tool's input, as JSON text, in a
/// tool call, a permission request and an approval.
pub const MAX_AGENT_TOOL_INPUT_BYTES: usize = 16_384;

/// The most bytes the daemon keeps of a tool's result.
pub const MAX_AGENT_TOOL_RESULT_BYTES: usize = 32_768;

/// The most bytes the daemon keeps of a progress note or of the excerpt of
/// an output line it could not read.
pub const MAX_AGENT_EXCERPT_BYTES: usize = 1024;

/// The most bytes of one line of Claude Code's output the daemon reads; a
/// longer line is recorded as an [`AgentTranscriptEntry::InvalidLine`] with
/// the reason [`InvalidLineReason::TooLong`].
pub const MAX_AGENT_LINE_BYTES: usize = 4_194_304;

/// The most items of a transcript page whose request has no
/// [`TRANSCRIPT_LIMIT_PARAM`](crate::local::TRANSCRIPT_LIMIT_PARAM).
pub const DEFAULT_TRANSCRIPT_PAGE_ITEMS: u64 = 100;

/// The most items of one transcript page; a greater
/// [`TRANSCRIPT_LIMIT_PARAM`](crate::local::TRANSCRIPT_LIMIT_PARAM) is
/// lowered to it.
pub const MAX_TRANSCRIPT_PAGE_ITEMS: u64 = 500;

/// The user message a resume sends when its request names none.
pub const DEFAULT_RESUME_MESSAGE: &str = "Continue from where you stopped.";

/// Whether `message` can be a user message: not blank, and at most
/// [`MAX_AGENT_MESSAGE_BYTES`] bytes.
pub fn is_valid_agent_message(message: &str) -> bool {
    !message.trim().is_empty() && message.len() <= MAX_AGENT_MESSAGE_BYTES
}

/// Defines an enum written on the wire as one of a closed set of texts, with
/// an `Unknown` variant that keeps a text this crate does not know.
macro_rules! wire_text_enum {
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $( $(#[$variant_meta:meta])* $variant:ident => $text:literal, )+
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(from = "String", into = "String")]
        pub enum $name {
            $( $(#[$variant_meta])* $variant, )+
            /// A text this crate does not know, kept as it was sent.
            Unknown(String),
        }

        impl $name {
            /// Every value this crate knows, in declaration order.
            pub const KNOWN: &'static [Self] = &[$(Self::$variant),+];

            /// The value as it is written on the wire.
            pub fn as_str(&self) -> &str {
                match self {
                    $( Self::$variant => $text, )+
                    Self::Unknown(text) => text,
                }
            }

            /// The value written on the wire as `text`, or `Unknown`.
            pub fn parse(text: &str) -> Self {
                Self::KNOWN
                    .iter()
                    .find(|known| known.as_str() == text)
                    .cloned()
                    .unwrap_or_else(|| Self::Unknown(text.to_owned()))
            }

            /// Whether this crate knows the value.
            pub fn is_known(&self) -> bool {
                !matches!(self, Self::Unknown(_))
            }
        }

        impl From<String> for $name {
            fn from(text: String) -> Self {
                Self::parse(&text)
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                match value {
                    $name::Unknown(text) => text,
                    known => known.as_str().to_owned(),
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

wire_text_enum! {
    /// Where an Agent block stands; the same text is the `lifecycle` of its
    /// block.
    ///
    /// A block is created `running`; a turn ends in `idle` or `failed`, a
    /// stop of the daemon moves a running block to `interrupted`, and only a
    /// message or a resume a client sends moves it back to `running`.
    pub enum AgentState {
        /// A turn runs: a Claude Code process of the block runs.
        Running => "running",
        /// The last turn ended with its result; the block waits for a
        /// message.
        Idle => "idle",
        /// The last turn's process ended without a result, or could not be
        /// started.
        Failed => "failed",
        /// A stop of the daemon ended the turn; nothing starts it again but
        /// a message or a resume.
        Interrupted => "interrupted",
    }
}

impl AgentState {
    /// Whether a turn runs, so the block takes no message or resume.
    pub fn is_running(&self) -> bool {
        matches!(self, Self::Running)
    }
}

wire_text_enum! {
    /// Why an Agent block left `running`.
    pub enum AgentStateReason {
        /// The turn ended with Claude Code's result; the block is `idle`.
        TurnCompleted => "turn_completed",
        /// The turn's process ended without a result, or its output could
        /// not be read as Claude Code's; the block is `failed`.
        ProcessFailed => "process_failed",
        /// A graceful stop of the daemon ended the turn's process; the block
        /// is `interrupted`.
        DaemonShutdown => "daemon_shutdown",
        /// The daemon found the block still recorded `running` when it
        /// started, after a stop that could not record it, such as
        /// `kill -9`; the block is `interrupted`.
        DaemonRestart => "daemon_restart",
    }
}

wire_text_enum! {
    /// How a turn ended, as Claude Code's result reported it.
    pub enum AgentTurnOutcome {
        /// Claude Code reported success.
        Success => "success",
        /// Claude Code reported an error, such as running out of turns.
        Error => "error",
    }
}

wire_text_enum! {
    /// What a permission request was answered, or that it waits.
    pub enum AgentPermissionOutcome {
        /// Claude Code may use the tool.
        Allow => "allow",
        /// Claude Code may not use the tool.
        Deny => "deny",
        /// An approval waits for a person's decision; the answer is allow
        /// when it is approved, deny when it is denied or its timeout denies
        /// it.
        Pending => "pending",
    }
}

wire_text_enum! {
    /// Why the daemon could not read a line of Claude Code's output.
    pub enum InvalidLineReason {
        /// The line is not a JSON object.
        NotJson => "not_json",
        /// The line is longer than [`MAX_AGENT_LINE_BYTES`]; it was not
        /// read.
        TooLong => "too_long",
        /// The line is a JSON object without the fields its type needs.
        UnexpectedShape => "unexpected_shape",
    }
}

/// A text from Claude Code, cut to a cap of this module.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BoundedText {
    /// The text, at most the cap's bytes, cut at a character boundary.
    pub text: String,
    /// Whether the text was longer than the cap and was cut.
    pub truncated: bool,
}

impl BoundedText {
    /// `text` cut to at most `cap` bytes, at the last character boundary
    /// that fits, with `truncated` set when it was cut.
    pub fn new(text: &str, cap: usize) -> Self {
        if text.len() <= cap {
            return Self {
                text: text.to_owned(),
                truncated: false,
            };
        }
        let end = text.floor_char_boundary(cap);
        Self {
            text: text.get(..end).unwrap_or_default().to_owned(),
            truncated: true,
        }
    }

    /// Whether the text fits `cap` bytes.
    pub fn fits(&self, cap: usize) -> bool {
        self.text.len() <= cap
    }
}

/// The result of an Agent block's turn, as Claude Code reported it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTurnResult {
    /// Whether the turn succeeded.
    pub outcome: AgentTurnOutcome,
    /// The result's text, or its error, bounded by
    /// [`MAX_AGENT_MESSAGE_BYTES`].
    pub text: BoundedText,
    /// How long the turn took, in milliseconds, as Claude Code reported it;
    /// null when it reported none.
    #[serde(default)]
    pub duration_ms: Option<u64>,
}

/// An Agent block: a Claude Code session the daemon runs headless.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentBlock {
    /// Its ID, the `blk_` ID of its block.
    pub id: String,
    /// The workspace it belongs to.
    pub workspace_id: String,
    /// The session it was created in.
    pub session_id: String,
    /// Where it stands.
    pub state: AgentState,
    /// Why it left `running`; null while it runs.
    #[serde(default)]
    pub state_reason: Option<AgentStateReason>,
    /// The Claude Code session ID the daemon recorded from Claude Code's
    /// output; null until Claude Code reported one.
    #[serde(default)]
    pub claude_code_session_id: Option<String>,
    /// The result of its last turn that ended with one; null before the
    /// first.
    #[serde(default)]
    pub last_turn: Option<AgentTurnResult>,
    /// How many items its transcript holds: the index of the last one.
    pub transcript_len: u64,
    /// When it was created.
    pub created_at: i64,
    /// When its record last changed.
    pub updated_at: i64,
}

/// One entry of an Agent block's transcript, tagged by `kind`.
///
/// A kind this crate does not know, sent by a newer daemon, deserializes to
/// [`AgentTranscriptEntry::Unknown`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentTranscriptEntry {
    /// A message a client sent to Claude Code.
    UserMessage {
        /// The principal the daemon authenticated for the request that sent
        /// it.
        sender: Principal,
        /// The message, at most [`MAX_AGENT_MESSAGE_BYTES`].
        text: BoundedText,
    },
    /// Text Claude Code answered.
    AssistantMessage {
        /// The text, bounded by [`MAX_AGENT_MESSAGE_BYTES`].
        text: BoundedText,
    },
    /// A tool Claude Code called.
    ToolCall {
        /// The ID Claude Code gave the call.
        tool_use_id: String,
        /// The tool's name.
        tool: String,
        /// The tool's input as JSON text, bounded by
        /// [`MAX_AGENT_TOOL_INPUT_BYTES`].
        input: BoundedText,
    },
    /// The result of a tool call.
    ToolResult {
        /// The ID of the call it answers.
        tool_use_id: String,
        /// Whether the tool reported an error.
        is_error: bool,
        /// The result's text, bounded by [`MAX_AGENT_TOOL_RESULT_BYTES`].
        content: BoundedText,
    },
    /// A note on the turn's progress from Claude Code's system messages,
    /// such as the start of its session.
    Progress {
        /// The note, bounded by [`MAX_AGENT_EXCERPT_BYTES`].
        text: BoundedText,
    },
    /// Claude Code asked to use a tool.
    PermissionRequest {
        /// The ID of the tool call it asks for.
        tool_use_id: String,
        /// The tool's name.
        tool: String,
        /// The tool's input as JSON text, bounded by
        /// [`MAX_AGENT_TOOL_INPUT_BYTES`].
        input: BoundedText,
        /// The approval that waits for a decision; null when the workspace's
        /// approval policy allowed the tool without one.
        #[serde(default)]
        approval_id: Option<String>,
    },
    /// The answer to a permission request.
    PermissionOutcome {
        /// The ID of the tool call it answers.
        tool_use_id: String,
        /// The answer, `allow` or `deny`.
        outcome: AgentPermissionOutcome,
        /// The approval that decided it; null when the workspace's approval
        /// policy allowed the tool without one.
        #[serde(default)]
        approval_id: Option<String>,
        /// Who or what decided the approval; null without an approval.
        #[serde(default)]
        decided_by: Option<ApprovalDecider>,
    },
    /// The end of a turn, with Claude Code's result.
    TurnResult(AgentTurnResult),
    /// A line of Claude Code's output the daemon could not read.
    InvalidLine {
        /// Why.
        reason: InvalidLineReason,
        /// The start of the line, bounded by [`MAX_AGENT_EXCERPT_BYTES`];
        /// empty for a line longer than [`MAX_AGENT_LINE_BYTES`].
        excerpt: BoundedText,
    },
    /// A kind this crate does not know.
    #[serde(other)]
    Unknown,
}

/// One item of an Agent block's transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTranscriptItem {
    /// Its index in the block's transcript: 1 for the first item, one more
    /// for each next item, with no gap.
    pub index: u64,
    /// When it was recorded.
    pub recorded_at: i64,
    /// What it holds.
    pub entry: AgentTranscriptEntry,
}

/// The body of creating an Agent block in a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateAgentBlockRequest {
    /// The first user message, as [`is_valid_agent_message`] takes it.
    pub message: String,
}

/// The answer to creating an Agent block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateAgentBlockResponse {
    /// The new Agent block, `running`, whose transcript holds the first
    /// message.
    pub agent: AgentBlock,
    /// The sequence number of its block's `block.created` event.
    pub seq: u64,
}

/// The answer to showing an Agent block: its status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShowAgentBlockResponse {
    /// The Agent block as it stands.
    pub agent: AgentBlock,
}

/// The body of sending a message to an Agent block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendAgentMessageRequest {
    /// The user message, as [`is_valid_agent_message`] takes it.
    pub message: String,
}

/// The answer to sending a message to an Agent block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendAgentMessageResponse {
    /// The Agent block, `running` the turn the message started.
    pub agent: AgentBlock,
    /// The sequence number of its `agent.turn_started` event.
    pub seq: u64,
}

/// The body of resuming an interrupted or failed Agent block.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeAgentBlockRequest {
    /// The user message the resumed turn starts with, as
    /// [`is_valid_agent_message`] takes it; absent,
    /// [`DEFAULT_RESUME_MESSAGE`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// The answer to resuming an Agent block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeAgentBlockResponse {
    /// The Agent block, `running` the resumed turn.
    pub agent: AgentBlock,
    /// The sequence number of its `agent.turn_started` event.
    pub seq: u64,
}

/// The answer to reading a page of an Agent block's transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTranscriptResponse {
    /// The Agent block.
    pub block_id: String,
    /// The index the page starts after, as asked.
    pub after: u64,
    /// The items whose index is greater than `after`, in order, at most as
    /// many as the page's limit.
    pub items: Vec<AgentTranscriptItem>,
    /// How many items the transcript held when the page was read; a client
    /// reads the next page after the last item's index while it is lower.
    pub transcript_len: u64,
}

/// The body of a permission request: Claude Code asks, through the
/// permission tool of the MCP server the daemon gave the Agent block, to use
/// a tool; the block is the one in the path.
///
/// Its fields are those Claude Code passes to the permission tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentPermissionRequest {
    /// The tool's name, such as `Bash` or `mcp__noetaxis__execute_query`.
    pub tool_name: String,
    /// The tool's input, as Claude Code gave it.
    pub input: Value,
    /// The ID of the tool call.
    pub tool_use_id: String,
}

/// The answer to a permission request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentPermissionResponse {
    /// The Agent block.
    pub block_id: String,
    /// The ID of the tool call it answers.
    pub tool_use_id: String,
    /// The answer: `allow`, `deny`, or `pending` while its approval waits.
    pub outcome: AgentPermissionOutcome,
    /// The approval that decides it; null when the workspace's approval
    /// policy allowed the tool without one.
    #[serde(default)]
    pub approval: Option<Approval>,
    /// Why the tool may not be used, for Claude Code; null unless the
    /// answer is `deny`.
    #[serde(default)]
    pub message: Option<String>,
}

#[cfg(test)]
mod tests {
    use serde::de::DeserializeOwned;
    use serde_json::json;

    use super::*;

    fn bounded(text: &str) -> Value {
        json!({"text": text, "truncated": false})
    }

    fn agent(state: &str) -> Value {
        let running = state == "running";
        json!({
            "id": "blk_01jfz8m7r1n5c2h3k4p5q6r7sa",
            "workspace_id": "ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
            "session_id": "ses_01jfz8m7r1n5c2h3k4p5q6r7s9",
            "state": state,
            "state_reason": if running { Value::Null } else { json!("turn_completed") },
            "claude_code_session_id": "3f2a9c1e-0b7d-4e5f-8a6b-1c2d3e4f5a6b",
            "last_turn": if running { Value::Null } else { json!({
                "outcome": "success",
                "text": bounded("There are 3 regions."),
                "duration_ms": 5120,
            }) },
            "transcript_len": 7,
            "created_at": 1,
            "updated_at": 2,
        })
    }

    fn approval() -> Value {
        json!({
            "id": "apr_01jfz8m7r1n5c2h3k4p5q6r7sh",
            "workspace_id": "ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
            "session_id": "ses_01jfz8m7r1n5c2h3k4p5q6r7s9",
            "requester": {
                "kind": "agent",
                "principal": {"type": "local_owner"},
                "workspace_id": "ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
                "session_id": "ses_01jfz8m7r1n5c2h3k4p5q6r7s9",
                "client": null,
            },
            "block_id": "blk_01jfz8m7r1n5c2h3k4p5q6r7sa",
            "action": {
                "kind": "claude_code_tool",
                "tool": "Bash",
                "input": bounded("{\"command\":\"ls\"}"),
                "block_id": "blk_01jfz8m7r1n5c2h3k4p5q6r7sa",
            },
            "state": "pending",
            "decided_by": null,
            "requested_at": 10,
            "expires_at": 300_010,
            "decided_at": null,
        })
    }

    fn entries() -> Vec<Value> {
        vec![
            json!({"kind": "user_message", "sender": {"type": "local_owner"}, "text": bounded("How many regions?")}),
            json!({
                "kind": "user_message",
                "sender": {"type": "device", "device_id": "dev_01jfz8m7r1n5c2h3k4p5q6r7sf"},
                "text": bounded("And by month?"),
            }),
            json!({"kind": "assistant_message", "text": {"text": "There are", "truncated": true}}),
            json!({
                "kind": "tool_call",
                "tool_use_id": "toolu_01",
                "tool": "mcp__noetaxis__execute_query",
                "input": bounded("{\"statement\":\"SELECT 1\"}"),
            }),
            json!({"kind": "tool_result", "tool_use_id": "toolu_01", "is_error": false, "content": bounded("1 row")}),
            json!({"kind": "progress", "text": bounded("session started")}),
            json!({
                "kind": "permission_request",
                "tool_use_id": "toolu_02",
                "tool": "Bash",
                "input": bounded("{\"command\":\"ls\"}"),
                "approval_id": "apr_01jfz8m7r1n5c2h3k4p5q6r7sh",
            }),
            json!({
                "kind": "permission_request",
                "tool_use_id": "toolu_03",
                "tool": "Read",
                "input": bounded("{}"),
                "approval_id": null,
            }),
            json!({
                "kind": "permission_outcome",
                "tool_use_id": "toolu_02",
                "outcome": "deny",
                "approval_id": "apr_01jfz8m7r1n5c2h3k4p5q6r7sh",
                "decided_by": {"kind": "timeout"},
            }),
            json!({
                "kind": "permission_outcome",
                "tool_use_id": "toolu_03",
                "outcome": "allow",
                "approval_id": null,
                "decided_by": null,
            }),
            json!({"kind": "turn_result", "outcome": "error", "text": bounded("max turns"), "duration_ms": null}),
            json!({"kind": "invalid_line", "reason": "too_long", "excerpt": {"text": "", "truncated": true}}),
        ]
    }

    /// Adds unknown fields to `value` and every object nested in it.
    fn with_unknown_fields(value: Value) -> Value {
        match value {
            Value::Object(object) => {
                let mut extended: serde_json::Map<String, Value> = object
                    .into_iter()
                    .map(|(key, value)| (key, with_unknown_fields(value)))
                    .collect();
                extended.insert("added_in_a_later_version".to_owned(), json!({"x": [1]}));
                Value::Object(extended)
            }
            Value::Array(items) => {
                Value::Array(items.into_iter().map(with_unknown_fields).collect())
            }
            other => other,
        }
    }

    fn parses_ignoring_unknown_fields<T>(value: Value)
    where
        T: DeserializeOwned + Serialize + PartialEq + fmt::Debug,
    {
        let plain: T = serde_json::from_value(value.clone()).unwrap();
        let extended: T = serde_json::from_value(with_unknown_fields(value.clone())).unwrap();
        assert_eq!(plain, extended);
        assert_eq!(serde_json::to_value(&plain).unwrap(), value);
    }

    #[test]
    fn every_agent_record_and_body_round_trips_and_ignores_unknown_fields() {
        for state in ["running", "idle"] {
            parses_ignoring_unknown_fields::<AgentBlock>(agent(state));
        }
        parses_ignoring_unknown_fields::<CreateAgentBlockRequest>(
            json!({"message": "How many regions?"}),
        );
        parses_ignoring_unknown_fields::<CreateAgentBlockResponse>(
            json!({"agent": agent("running"), "seq": 12}),
        );
        parses_ignoring_unknown_fields::<ShowAgentBlockResponse>(json!({"agent": agent("idle")}));
        parses_ignoring_unknown_fields::<SendAgentMessageRequest>(
            json!({"message": "And by month?"}),
        );
        parses_ignoring_unknown_fields::<SendAgentMessageResponse>(
            json!({"agent": agent("running"), "seq": 20}),
        );
        parses_ignoring_unknown_fields::<ResumeAgentBlockRequest>(json!({"message": "Go on."}));
        parses_ignoring_unknown_fields::<ResumeAgentBlockRequest>(json!({}));
        parses_ignoring_unknown_fields::<ResumeAgentBlockResponse>(
            json!({"agent": agent("running"), "seq": 30}),
        );
        for (index, entry) in entries().into_iter().enumerate() {
            parses_ignoring_unknown_fields::<AgentTranscriptEntry>(entry.clone());
            parses_ignoring_unknown_fields::<AgentTranscriptItem>(
                json!({"index": index + 1, "recorded_at": 5, "entry": entry}),
            );
        }
        let items: Vec<Value> = entries()
            .into_iter()
            .enumerate()
            .map(|(index, entry)| json!({"index": index + 4, "recorded_at": 5, "entry": entry}))
            .collect();
        parses_ignoring_unknown_fields::<AgentTranscriptResponse>(json!({
            "block_id": "blk_01jfz8m7r1n5c2h3k4p5q6r7sa",
            "after": 3,
            "items": items,
            "transcript_len": 40,
        }));
        // The tool's input is free-form JSON, kept whole, so only the
        // request's own fields are checked for unknown ones.
        let request = json!({
            "tool_name": "Bash",
            "input": {"command": "ls", "description": "List files"},
            "tool_use_id": "toolu_02",
        });
        let parsed: AgentPermissionRequest = serde_json::from_value(request.clone()).unwrap();
        assert_eq!(serde_json::to_value(&parsed).unwrap(), request);
        let mut extended = request;
        extended["permission_suggestions"] = json!([]);
        assert_eq!(
            serde_json::from_value::<AgentPermissionRequest>(extended).unwrap(),
            parsed
        );
        parses_ignoring_unknown_fields::<AgentPermissionResponse>(json!({
            "block_id": "blk_01jfz8m7r1n5c2h3k4p5q6r7sa",
            "tool_use_id": "toolu_02",
            "outcome": "pending",
            "approval": approval(),
            "message": null,
        }));
        parses_ignoring_unknown_fields::<AgentPermissionResponse>(json!({
            "block_id": "blk_01jfz8m7r1n5c2h3k4p5q6r7sa",
            "tool_use_id": "toolu_03",
            "outcome": "deny",
            "approval": null,
            "message": "denied by its approval's timeout",
        }));
    }

    #[test]
    fn a_transcript_entry_of_an_unknown_kind_is_kept_as_unknown_in_its_item() {
        let entry: AgentTranscriptEntry =
            serde_json::from_value(json!({"kind": "thinking", "text": "hmm"})).unwrap();
        assert_eq!(entry, AgentTranscriptEntry::Unknown);
        let item: AgentTranscriptItem = serde_json::from_value(json!({
            "index": 9,
            "recorded_at": 5,
            "entry": {"kind": "image", "media_type": "image/png"},
        }))
        .unwrap();
        assert_eq!(item.index, 9);
        assert_eq!(item.entry, AgentTranscriptEntry::Unknown);
        let response: AgentTranscriptResponse = serde_json::from_value(json!({
            "block_id": "blk_x",
            "after": 0,
            "items": [
                {"index": 1, "recorded_at": 5, "entry": {"kind": "image"}},
                {"index": 2, "recorded_at": 6, "entry": {"kind": "progress", "text": bounded("init")}},
            ],
            "transcript_len": 2,
        }))
        .unwrap();
        let known: Vec<u64> = response
            .items
            .iter()
            .filter(|item| item.entry != AgentTranscriptEntry::Unknown)
            .map(|item| item.index)
            .collect();
        assert_eq!(known, [2]);
    }

    #[test]
    fn states_reasons_and_outcomes_have_their_wire_names_and_keep_unknown_text() {
        let lists: [(Vec<String>, &[&str]); 5] = [
            (
                AgentState::KNOWN.iter().map(ToString::to_string).collect(),
                &["running", "idle", "failed", "interrupted"],
            ),
            (
                AgentStateReason::KNOWN
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
                &[
                    "turn_completed",
                    "process_failed",
                    "daemon_shutdown",
                    "daemon_restart",
                ],
            ),
            (
                AgentTurnOutcome::KNOWN
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
                &["success", "error"],
            ),
            (
                AgentPermissionOutcome::KNOWN
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
                &["allow", "deny", "pending"],
            ),
            (
                InvalidLineReason::KNOWN
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
                &["not_json", "too_long", "unexpected_shape"],
            ),
        ];
        for (known, names) in lists {
            assert_eq!(known, names);
        }
        for state in AgentState::KNOWN {
            assert!(state.is_known());
            assert_eq!(serde_json::to_value(state).unwrap(), json!(state.as_str()));
            assert_eq!(
                serde_json::from_value::<AgentState>(json!(state.as_str())).unwrap(),
                *state
            );
        }
        assert!(AgentState::Running.is_running());
        assert!(!AgentState::Idle.is_running() && !AgentState::Interrupted.is_running());
        let paused: AgentState = serde_json::from_value(json!("paused")).unwrap();
        assert_eq!(paused, AgentState::Unknown("paused".to_owned()));
        assert!(!paused.is_known() && !paused.is_running());
        assert_eq!(serde_json::to_value(&paused).unwrap(), json!("paused"));
        assert_eq!(
            AgentStateReason::parse("oom"),
            AgentStateReason::Unknown("oom".to_owned())
        );
        assert_eq!(
            serde_json::from_value::<AgentPermissionOutcome>(json!("ask")).unwrap(),
            AgentPermissionOutcome::Unknown("ask".to_owned())
        );
        assert_eq!(
            serde_json::to_value(InvalidLineReason::parse("binary")).unwrap(),
            json!("binary")
        );
    }

    #[test]
    fn bounded_text_cuts_at_a_character_boundary_and_flags_the_cut() {
        assert_eq!(
            BoundedText::new("abc", 3),
            BoundedText {
                text: "abc".to_owned(),
                truncated: false
            }
        );
        assert_eq!(
            BoundedText::new("abcd", 3),
            BoundedText {
                text: "abc".to_owned(),
                truncated: true
            }
        );
        // "é" is two bytes: a cap inside it keeps the characters before it.
        let cut = BoundedText::new("aé", 2);
        assert_eq!(cut.text, "a");
        assert!(cut.truncated);
        assert!(cut.fits(2));
        let empty = BoundedText::new("é", 1);
        assert_eq!((empty.text.as_str(), empty.truncated), ("", true));
        let long = "x".repeat(MAX_AGENT_TOOL_RESULT_BYTES + 10);
        let kept = BoundedText::new(&long, MAX_AGENT_TOOL_RESULT_BYTES);
        assert_eq!(kept.text.len(), MAX_AGENT_TOOL_RESULT_BYTES);
        assert!(kept.truncated && kept.fits(MAX_AGENT_TOOL_RESULT_BYTES));
        assert!(!BoundedText::new(&long, usize::MAX).truncated);
    }

    #[test]
    fn messages_are_bounded_and_not_blank_and_the_caps_hold_their_order() {
        assert!(is_valid_agent_message("hi"));
        assert!(is_valid_agent_message(&"m".repeat(MAX_AGENT_MESSAGE_BYTES)));
        assert!(!is_valid_agent_message(
            &"m".repeat(MAX_AGENT_MESSAGE_BYTES + 1)
        ));
        for blank in ["", " ", "\n\t"] {
            assert!(!is_valid_agent_message(blank));
        }
        assert!(is_valid_agent_message(DEFAULT_RESUME_MESSAGE));
        const {
            assert!(MAX_AGENT_EXCERPT_BYTES < MAX_AGENT_TOOL_INPUT_BYTES);
            assert!(MAX_AGENT_TOOL_RESULT_BYTES <= MAX_AGENT_MESSAGE_BYTES);
            assert!(MAX_AGENT_MESSAGE_BYTES < MAX_AGENT_LINE_BYTES);
            assert!(DEFAULT_TRANSCRIPT_PAGE_ITEMS <= MAX_TRANSCRIPT_PAGE_ITEMS);
        }
    }

    #[test]
    fn a_resume_without_a_message_has_an_empty_body_and_the_tagged_entries_keep_their_kind() {
        assert_eq!(
            serde_json::to_value(ResumeAgentBlockRequest::default()).unwrap(),
            json!({})
        );
        let result = AgentTranscriptEntry::TurnResult(AgentTurnResult {
            outcome: AgentTurnOutcome::Success,
            text: BoundedText::new("done", MAX_AGENT_MESSAGE_BYTES),
            duration_ms: Some(7),
        });
        assert_eq!(
            serde_json::to_value(&result).unwrap(),
            json!({"kind": "turn_result", "outcome": "success", "text": bounded("done"), "duration_ms": 7})
        );
        let older: AgentBlock = serde_json::from_value(json!({
            "id": "blk_x", "workspace_id": "ws_x", "session_id": "ses_x", "state": "running",
            "transcript_len": 1, "created_at": 1, "updated_at": 1,
        }))
        .unwrap();
        assert_eq!(
            (
                older.state_reason,
                older.claude_code_session_id,
                older.last_turn
            ),
            (None, None, None)
        );
    }
}
