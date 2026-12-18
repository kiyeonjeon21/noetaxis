//! Claude Code's stream-json lines: the user message the daemon writes, the
//! line reader of its output, and the parser that maps an output line to
//! transcript entries.
//!
//! See "Reading the output" in the [module documentation](super) for what
//! each line records.

use noetaxis_protocol::{
    AgentTranscriptEntry, AgentTurnOutcome, AgentTurnResult, BoundedText, InvalidLineReason,
    MAX_AGENT_EXCERPT_BYTES, MAX_AGENT_MESSAGE_BYTES, MAX_AGENT_TOOL_INPUT_BYTES,
    MAX_AGENT_TOOL_RESULT_BYTES,
};
use serde_json::{Map, Value, json};
use tokio::io::{self, AsyncBufReadExt, AsyncRead, BufReader};

use crate::store::MAX_AGENT_NAME_BYTES;

/// The progress note of a session's start.
pub const SESSION_STARTED: &str = "session started";

/// The stream-json line, with its newline, that gives Claude Code the user
/// message `text` on its standard input.
pub fn user_message_line(text: &str) -> String {
    let message = json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{"type": "text", "text": text}],
        },
    });
    format!("{message}\n")
}

/// One line of output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    /// The line's bytes, without its newline, at most the reader's cap.
    Text(Vec<u8>),
    /// A line longer than the reader's cap; its bytes were dropped as they
    /// were read.
    TooLong,
}

/// Reads lines of at most `cap` bytes, never buffering more than `cap`
/// bytes of a line; see "Reading the output" in the module documentation.
///
/// Reading a line is cancel-safe: a read dropped before it answered loses
/// nothing, and the next one continues the line.
#[derive(Debug)]
pub struct LineReader<R> {
    reader: BufReader<R>,
    cap: usize,
    line: Vec<u8>,
    overflowed: bool,
}

impl<R: AsyncRead + Unpin> LineReader<R> {
    /// A reader of `reader` whose lines are at most `cap` bytes.
    pub fn new(reader: R, cap: usize) -> Self {
        Self {
            reader: BufReader::new(reader),
            cap,
            line: Vec::new(),
            overflowed: false,
        }
    }

    /// The next line, or `None` at the end of the output; a last line
    /// without a newline is a line.
    pub async fn next_line(&mut self) -> io::Result<Option<Line>> {
        loop {
            let available = self.reader.fill_buf().await?;
            if available.is_empty() {
                if self.overflowed || !self.line.is_empty() {
                    return Ok(Some(self.take()));
                }
                return Ok(None);
            }
            let (chunk, ends) = match available.iter().position(|byte| *byte == b'\n') {
                Some(end) => (&available[..end], true),
                None => (available, false),
            };
            if !self.overflowed {
                if self.line.len().saturating_add(chunk.len()) > self.cap {
                    self.overflowed = true;
                    self.line = Vec::new();
                } else {
                    self.line.extend_from_slice(chunk);
                }
            }
            let consumed = chunk.len() + usize::from(ends);
            self.reader.consume(consumed);
            if ends {
                return Ok(Some(self.take()));
            }
        }
    }

    /// How many bytes the underlying reader holds.
    #[cfg(test)]
    fn buffered(&self) -> usize {
        self.reader.buffer().len()
    }

    /// The line read so far, and a fresh start for the next one.
    fn take(&mut self) -> Line {
        let line = if self.overflowed {
            Line::TooLong
        } else {
            Line::Text(std::mem::take(&mut self.line))
        };
        self.overflowed = false;
        self.line = Vec::new();
        line
    }
}

/// What one line of output records.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Parsed {
    /// The Claude Code session ID the line carries.
    pub session_id: Option<String>,
    /// The transcript entries of the line, all of kinds Claude Code's
    /// output makes.
    pub entries: Vec<AgentTranscriptEntry>,
    /// The turn's result, for a `result` line.
    pub result: Option<AgentTurnResult>,
}

impl Parsed {
    /// A line that could not be read for `reason`, starting with `line`.
    fn invalid(reason: InvalidLineReason, line: &[u8]) -> Self {
        let excerpt = String::from_utf8_lossy(line);
        Self {
            entries: vec![AgentTranscriptEntry::InvalidLine {
                reason,
                excerpt: BoundedText::new(&excerpt, MAX_AGENT_EXCERPT_BYTES),
            }],
            ..Self::default()
        }
    }
}

/// What a line of `line` records; see "Reading the output" in the module
/// documentation.
pub fn parse(line: &Line) -> Parsed {
    match line {
        Line::Text(bytes) => parse_line(bytes),
        Line::TooLong => Parsed {
            entries: vec![AgentTranscriptEntry::InvalidLine {
                reason: InvalidLineReason::TooLong,
                excerpt: BoundedText {
                    text: String::new(),
                    truncated: true,
                },
            }],
            ..Parsed::default()
        },
    }
}

/// What the line `line`, without its newline, records; see "Reading the
/// output" in the module documentation.
pub fn parse_line(line: &[u8]) -> Parsed {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    if line.iter().all(u8::is_ascii_whitespace) {
        return Parsed::default();
    }
    let Ok(Value::Object(object)) = serde_json::from_slice::<Value>(line) else {
        return Parsed::invalid(InvalidLineReason::NotJson, line);
    };
    let session_id = object
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|id| is_name(id))
        .map(str::to_owned);
    let shaped = match object.get("type").and_then(Value::as_str) {
        Some("system") => Some(system(&object)),
        Some("assistant") => assistant(&object).map(|entries| (entries, None)),
        Some("user") => user(&object).map(|entries| (entries, None)),
        Some("result") => Some((Vec::new(), Some(result(&object)))),
        Some(_) => Some((Vec::new(), None)),
        None => None,
    };
    match shaped {
        Some((entries, result)) => Parsed {
            session_id,
            entries,
            result,
        },
        None => Parsed {
            session_id,
            ..Parsed::invalid(InvalidLineReason::UnexpectedShape, line)
        },
    }
}

/// Whether `text` can be a tool's name, a tool call's ID or a session ID.
fn is_name(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_AGENT_NAME_BYTES
}

type Shaped = (Vec<AgentTranscriptEntry>, Option<AgentTurnResult>);

/// A `system` line: the start of the session, or another note.
fn system(object: &Map<String, Value>) -> Shaped {
    let subtype = object
        .get("subtype")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let note = match subtype {
        "init" => SESSION_STARTED,
        "" => "system",
        other => other,
    };
    (
        vec![AgentTranscriptEntry::Progress {
            text: BoundedText::new(note, MAX_AGENT_EXCERPT_BYTES),
        }],
        None,
    )
}

/// The `message.content` blocks of a line, or `None` when it has none.
fn content(object: &Map<String, Value>) -> Option<&Value> {
    object.get("message")?.as_object()?.get("content")
}

/// An `assistant` line: its text and tool use blocks.
fn assistant(object: &Map<String, Value>) -> Option<Vec<AgentTranscriptEntry>> {
    let mut entries = Vec::new();
    for block in content(object)?.as_array()? {
        let block = block.as_object()?;
        match block.get("type").and_then(Value::as_str) {
            Some("text") => entries.push(AgentTranscriptEntry::AssistantMessage {
                text: BoundedText::new(block.get("text")?.as_str()?, MAX_AGENT_MESSAGE_BYTES),
            }),
            Some("tool_use") => {
                let id = block.get("id")?.as_str().filter(|id| is_name(id))?;
                let name = block.get("name")?.as_str().filter(|name| is_name(name))?;
                let input = block.get("input").cloned().unwrap_or(Value::Null);
                entries.push(AgentTranscriptEntry::ToolCall {
                    tool_use_id: id.to_owned(),
                    tool: name.to_owned(),
                    input: BoundedText::new(&input.to_string(), MAX_AGENT_TOOL_INPUT_BYTES),
                });
            }
            _ => {}
        }
    }
    Some(entries)
}

/// A `user` line: its tool result blocks; a text message, the echo of a
/// user message, records nothing.
fn user(object: &Map<String, Value>) -> Option<Vec<AgentTranscriptEntry>> {
    let blocks = match content(object)? {
        Value::String(_) => return Some(Vec::new()),
        Value::Array(blocks) => blocks,
        _ => return None,
    };
    let mut entries = Vec::new();
    for block in blocks {
        let block = block.as_object()?;
        if block.get("type").and_then(Value::as_str) != Some("tool_result") {
            continue;
        }
        let id = block
            .get("tool_use_id")?
            .as_str()
            .filter(|id| is_name(id))?;
        let is_error = match block.get("is_error") {
            None | Some(Value::Null) => false,
            Some(value) => value.as_bool()?,
        };
        entries.push(AgentTranscriptEntry::ToolResult {
            tool_use_id: id.to_owned(),
            is_error,
            content: BoundedText::new(
                &result_text(block.get("content"))?,
                MAX_AGENT_TOOL_RESULT_BYTES,
            ),
        });
    }
    Some(entries)
}

/// The text of a tool result's `content`: a string, or the texts of its
/// blocks on lines of their own, another block named by its type; none is
/// empty, and another value has no text.
fn result_text(content: Option<&Value>) -> Option<String> {
    match content {
        None | Some(Value::Null) => Some(String::new()),
        Some(Value::String(text)) => Some(text.clone()),
        Some(Value::Array(blocks)) => {
            let mut parts = Vec::with_capacity(blocks.len());
            for block in blocks {
                let block = block.as_object()?;
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => parts.push(block.get("text")?.as_str()?.to_owned()),
                    Some(other) => parts.push(format!("[{other}]")),
                    None => return None,
                }
            }
            Some(parts.join("\n"))
        }
        Some(_) => None,
    }
}

/// A `result` line: the turn's result.
fn result(object: &Map<String, Value>) -> AgentTurnResult {
    let subtype = object
        .get("subtype")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let is_error = object.get("is_error").and_then(Value::as_bool) == Some(true);
    let outcome = if subtype == "success" && !is_error {
        AgentTurnOutcome::Success
    } else {
        AgentTurnOutcome::Error
    };
    let errors = object
        .get("errors")
        .and_then(Value::as_array)
        .map(|errors| {
            errors
                .iter()
                .map(|error| match error {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                })
                .collect::<Vec<_>>()
                .join("; ")
        });
    let text = object
        .get("result")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or(errors)
        .unwrap_or_else(|| subtype.to_owned());
    AgentTurnResult {
        outcome,
        text: BoundedText::new(&text, MAX_AGENT_MESSAGE_BYTES),
        duration_ms: object.get("duration_ms").and_then(Value::as_u64),
    }
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use tokio::io::ReadBuf;

    use super::*;

    /// A reader that answers its chunks one read at a time.
    struct Chunks(Vec<Vec<u8>>);

    impl AsyncRead for Chunks {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _context: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            if let Some(chunk) = self.0.first_mut() {
                let taken = chunk.len().min(buf.remaining());
                buf.put_slice(&chunk[..taken]);
                chunk.drain(..taken);
                if chunk.is_empty() {
                    self.0.remove(0);
                }
            }
            Poll::Ready(Ok(()))
        }
    }

    async fn lines(chunks: &[&[u8]], cap: usize) -> Vec<Line> {
        let mut reader = LineReader::new(
            Chunks(chunks.iter().map(|chunk| chunk.to_vec()).collect()),
            cap,
        );
        let mut lines = Vec::new();
        while let Some(line) = reader.next_line().await.unwrap() {
            assert!(reader.line.len() <= cap && reader.buffered() <= 8192);
            lines.push(line);
        }
        lines
    }

    fn text(line: &str) -> Line {
        Line::Text(line.as_bytes().to_vec())
    }

    #[tokio::test]
    async fn lines_longer_than_the_cap_are_dropped_as_they_are_read() {
        assert_eq!(
            lines(&[b"ab\ncd", b"e\n\nfghijk", b"lmnop\nq"], 5).await,
            [text("ab"), text("cde"), text(""), Line::TooLong, text("q")]
        );
        assert_eq!(
            lines(&[b"12345\n123456\n"], 5).await,
            [text("12345"), Line::TooLong]
        );
        assert_eq!(lines(&[b"1234567"], 5).await, [Line::TooLong]);
        assert_eq!(lines(&[], 5).await, []);
        let big = vec![b'x'; 100_000];
        assert_eq!(
            lines(&[&big, &big, b"\nok\n"], 1000).await,
            [Line::TooLong, text("ok")]
        );
    }

    fn entries(line: Value) -> Parsed {
        parse_line(line.to_string().as_bytes())
    }

    fn bounded(text: &str) -> BoundedText {
        BoundedText {
            text: text.to_owned(),
            truncated: false,
        }
    }

    #[test]
    fn the_known_lines_map_to_their_entries_and_unknown_fields_are_ignored() {
        let init = entries(json!({
            "type": "system", "subtype": "init", "session_id": "s-1",
            "tools": ["Bash"], "added_later": {"x": 1},
        }));
        assert_eq!(init.session_id.as_deref(), Some("s-1"));
        assert_eq!(
            init.entries,
            [AgentTranscriptEntry::Progress {
                text: bounded("session started")
            }]
        );
        let assistant = entries(json!({
            "type": "assistant",
            "session_id": "s-1",
            "message": {"role": "assistant", "content": [
                {"type": "thinking", "thinking": "hmm"},
                {"type": "text", "text": "I will look."},
                {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "ls"}},
            ]},
        }));
        assert_eq!(
            assistant.entries,
            [
                AgentTranscriptEntry::AssistantMessage {
                    text: bounded("I will look.")
                },
                AgentTranscriptEntry::ToolCall {
                    tool_use_id: "toolu_1".to_owned(),
                    tool: "Bash".to_owned(),
                    input: bounded(r#"{"command":"ls"}"#),
                },
            ]
        );
        let user = entries(json!({
            "type": "user",
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_1", "content": "a\nb"},
                {"type": "tool_result", "tool_use_id": "toolu_2", "is_error": true,
                 "content": [{"type": "text", "text": "no"}, {"type": "image"}]},
            ]},
        }));
        assert_eq!(
            user.entries,
            [
                AgentTranscriptEntry::ToolResult {
                    tool_use_id: "toolu_1".to_owned(),
                    is_error: false,
                    content: bounded("a\nb"),
                },
                AgentTranscriptEntry::ToolResult {
                    tool_use_id: "toolu_2".to_owned(),
                    is_error: true,
                    content: bounded("no\n[image]"),
                },
            ]
        );
        let echo = entries(json!({"type": "user", "message": {"role": "user", "content": "hi"}}));
        assert_eq!(echo, Parsed::default());
        let unknown = entries(json!({"type": "stream_event", "session_id": "s-2", "event": {}}));
        assert_eq!(
            unknown,
            Parsed {
                session_id: Some("s-2".to_owned()),
                ..Parsed::default()
            }
        );
        assert_eq!(parse_line(b"  \r"), Parsed::default());
    }

    #[test]
    fn a_result_line_ends_the_turn_with_its_outcome_and_text() {
        let success = entries(json!({
            "type": "result", "subtype": "success", "is_error": false,
            "result": "Three regions.", "duration_ms": 14250, "session_id": "s-1",
        }));
        assert_eq!(
            success.result,
            Some(AgentTurnResult {
                outcome: AgentTurnOutcome::Success,
                text: bounded("Three regions."),
                duration_ms: Some(14250),
            })
        );
        assert!(success.entries.is_empty());
        let failed = entries(json!({
            "type": "result", "subtype": "error_during_execution", "is_error": true,
            "errors": ["boom", {"code": 1}],
        }));
        assert_eq!(
            failed.result,
            Some(AgentTurnResult {
                outcome: AgentTurnOutcome::Error,
                text: bounded(r#"boom; {"code":1}"#),
                duration_ms: None,
            })
        );
        let bare = entries(json!({"type": "result", "subtype": "error_max_turns"}));
        assert_eq!(
            bare.result.map(|result| (result.outcome, result.text)),
            Some((AgentTurnOutcome::Error, bounded("error_max_turns")))
        );
    }

    #[test]
    fn unreadable_lines_are_flagged_and_texts_are_cut_to_their_caps() {
        let invalid = |reason: InvalidLineReason, excerpt: &str| {
            vec![AgentTranscriptEntry::InvalidLine {
                reason,
                excerpt: bounded(excerpt),
            }]
        };
        assert_eq!(
            parse_line(b"Warning: low disk").entries,
            invalid(InvalidLineReason::NotJson, "Warning: low disk")
        );
        assert_eq!(
            parse_line(b"[1,2]").entries,
            invalid(InvalidLineReason::NotJson, "[1,2]")
        );
        for shape in [
            json!({"subtype": "init"}),
            json!({"type": "assistant"}),
            json!({"type": "assistant", "message": {"content": "text"}}),
            json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "", "name": "Bash"}]}}),
            json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t", "content": 5}]}}),
        ] {
            let parsed = entries(shape.clone());
            assert_eq!(
                parsed.entries,
                invalid(InvalidLineReason::UnexpectedShape, &shape.to_string()),
                "{shape}"
            );
        }
        let long_id = "t".repeat(MAX_AGENT_NAME_BYTES + 1);
        let parsed = entries(json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": long_id, "content": "x"},
        ]}}));
        assert!(matches!(
            parsed.entries.as_slice(),
            [AgentTranscriptEntry::InvalidLine { reason: InvalidLineReason::UnexpectedShape, excerpt }]
                if excerpt.truncated && excerpt.text.len() == MAX_AGENT_EXCERPT_BYTES
        ));
        assert_eq!(
            parse(&Line::TooLong).entries,
            [AgentTranscriptEntry::InvalidLine {
                reason: InvalidLineReason::TooLong,
                excerpt: BoundedText {
                    text: String::new(),
                    truncated: true
                },
            }]
        );

        let message = "m".repeat(MAX_AGENT_MESSAGE_BYTES + 3);
        let result = "r".repeat(MAX_AGENT_TOOL_RESULT_BYTES + 3);
        let parsed = entries(json!({"type": "assistant", "message": {"content": [
            {"type": "text", "text": message},
            {"type": "tool_use", "id": "t", "name": "Write", "input": {"content": message}},
        ]}}));
        let [
            AgentTranscriptEntry::AssistantMessage { text },
            AgentTranscriptEntry::ToolCall { input, .. },
        ] = parsed.entries.as_slice()
        else {
            panic!("{parsed:?}");
        };
        assert!(text.truncated && text.text.len() == MAX_AGENT_MESSAGE_BYTES);
        assert!(input.truncated && input.text.len() == MAX_AGENT_TOOL_INPUT_BYTES);
        let parsed = entries(json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t", "content": result},
        ]}}));
        assert!(matches!(
            parsed.entries.as_slice(),
            [AgentTranscriptEntry::ToolResult { content, .. }]
                if content.truncated && content.text.len() == MAX_AGENT_TOOL_RESULT_BYTES
        ));
    }

    #[test]
    fn the_user_message_is_one_stream_json_line() {
        let line = user_message_line("How many\nregions?");
        assert!(line.ends_with('\n') && line.matches('\n').count() == 1);
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(
            value,
            json!({"type": "user", "message": {"role": "user", "content": [
                {"type": "text", "text": "How many\nregions?"},
            ]}})
        );
    }
}
