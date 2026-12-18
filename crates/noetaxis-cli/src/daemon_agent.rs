//! `noetaxis daemon agent`: the client commands of Agent blocks, over the
//! Agent block operations of session protocol version 1
//! (`docs/protocol/v1.md`, "Agent blocks").
//!
//! An Agent block is a Claude Code session `noetaxisd` runs headless in a
//! session; its ID is the `blk_` ID of its block.
//! `create`, `send`, `resume` and `show` are one request each on the
//! connection of [`crate::daemon_client`]; `transcript` reads the block's
//! transcript by pages of at most [`MAX_TRANSCRIPT_PAGE_ITEMS`] items, and
//! with `--follow` keeps reading while a turn runs.
//!
//! Lines on stdout:
//!
//! - `create`, `send` and `resume` print [`started_line`], `ok <ID>
//!   seq=<N> state=<STATE>`, the sequence number being that of the
//!   `block.created` or `agent.turn_started` event of the request, after the
//!   `idempotency-key <KEY>` line of a generated key;
//! - an Agent block is [`agent_line`]: `agent <ID> state=<STATE>
//!   reason=<REASON|-> claude_code_session=<ID|-> transcript_len=<N>
//!   session=<SESSION_ID> last_turn=<OUTCOME|->`, then, when a turn ended
//!   with a result, ` duration_ms=<N|-> truncated=<true|false>
//!   result=<TEXT>`, the result's text last as it may hold spaces;
//! - a transcript item is [`item_line`], `item <INDEX> <KIND>` and the
//!   fields of its kind, a text that may hold spaces always last:
//!   - `user_message sender=<PRINCIPAL> truncated=<B> text=<TEXT>`;
//!   - `assistant_message truncated=<B> text=<TEXT>`;
//!   - `tool_call tool_use=<ID> tool=<TOOL> truncated=<B> input=<INPUT>`;
//!   - `tool_result tool_use=<ID> is_error=<B> truncated=<B>
//!     content=<TEXT>`;
//!   - `progress truncated=<B> text=<TEXT>`;
//!   - `permission_request tool_use=<ID> tool=<TOOL> approval=<ID|->
//!     truncated=<B> input=<INPUT>`;
//!   - `permission_outcome tool_use=<ID> outcome=<OUTCOME> approval=<ID|->
//!     decided_by=<DECIDER|->`;
//!   - `turn_result outcome=<OUTCOME> duration_ms=<N|-> truncated=<B>
//!     text=<TEXT>`;
//!   - `invalid_line reason=<REASON> truncated=<B> excerpt=<TEXT>`;
//!
//!   `truncated` is the daemon's flag that it cut the text to its cap, a
//!   principal is `local_owner` or `device:<DEVICE_ID>` and a decider also
//!   `timeout`; an item of a kind this client does not know is skipped with
//!   a `note:` line on stderr;
//! - an event line of `follow` and `approval watch` of an Agent block event
//!   adds [`event_fields`]: `from=<STATE> state=<STATE>` for
//!   `agent.turn_started`, `item=<INDEX> kind=<KIND>` for
//!   `agent.item_appended`, `claude_code_session=<ID>` for
//!   `agent.session_recorded`, `from=<STATE> state=<STATE> reason=<REASON>
//!   last_turn=<OUTCOME|->` for `agent.turn_ended` and `from=<STATE>
//!   state=<STATE> reason=<REASON>` for `agent.interrupted`.
//!
//! Every text is escaped as [`escape`] does, so an item is one line.
//!
//! `transcript --follow` waits on the event stream of the block's
//! workspace, never on a timer: it reads the workspace's last sequence
//! number, subscribes after it, and then, until the block is not `running`,
//! prints the pages after the last item it printed, reads the block's state
//! and, while it runs, waits for the next event whose subject is the block.
//! A change of the block after the subscription's start is always an event
//! of the stream, so no change is missed between a read and the wait.
//! Once the block left `running`, it prints the items recorded by then and
//! ends; an item appended later, such as the outcome of a permission request
//! settled after the turn ended, is read by the next `transcript`.

use std::io::{self, Write};

use clap::Subcommand;
use futures_util::{SinkExt, StreamExt};
use noetaxis_protocol::local;
use noetaxis_protocol::{
    AgentBlock, AgentTranscriptEntry, AgentTranscriptItem, AgentTurnResult, BoundedText,
    ClientMessage, CreateAgentBlockRequest, DisconnectReason, Event, EventFrame, EventType,
    MAX_TRANSCRIPT_PAGE_ITEMS, ResumeAgentBlockRequest, SUPPORTED_VERSIONS,
    SendAgentMessageRequest, ServerMessage, Subscribe,
};
use serde_json::Value;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

use crate::Failure;
use crate::daemon_client::{
    Client, ClientError, Endpoint, KeyArg, decider_name, escape, ok_line, principal_name,
};
use crate::daemon_remote::DaemonStream;

#[derive(Debug, Subcommand)]
pub(crate) enum AgentCommand {
    /// Creates an Agent block in an open session with its first user
    /// message, which starts its first turn, and prints `ok <ID> seq=<N>
    /// state=running`.
    ///
    /// The daemon runs Claude Code headless for the turn, on its own
    /// machine, with an MCP server of its own for the block; the message is
    /// recorded with this client as its sender, the local owner or the
    /// device of --device. A Claude Code the daemon cannot start is refused
    /// with agent_spawn_failed, and nothing is recorded.
    Create {
        /// The session ID.
        session_id: String,
        /// The first user message, not blank and at most 65536 bytes.
        #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
        message: String,
        #[command(flatten)]
        key: KeyArg,
    },
    /// Sends a user message to an Agent block that runs no turn, which
    /// starts a turn that resumes its Claude Code session, and prints `ok
    /// <ID> seq=<N> state=running`.
    ///
    /// A block whose turn still runs is refused with agent_block_busy.
    Send {
        /// The Agent block ID.
        block_id: String,
        /// The user message, not blank and at most 65536 bytes.
        #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
        message: String,
        #[command(flatten)]
        key: KeyArg,
    },
    /// Resumes an interrupted or failed Agent block, which starts a turn
    /// that resumes its Claude Code session, and prints `ok <ID> seq=<N>
    /// state=running`.
    ///
    /// Nothing resumes a block by itself, not even a restart of the daemon.
    /// A block in another state is refused with agent_block_not_resumable,
    /// one whose turn runs with agent_block_busy.
    Resume {
        /// The Agent block ID.
        block_id: String,
        /// The user message the resumed turn starts with; without it, the
        /// daemon sends "Continue from where you stopped.".
        #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
        message: Option<String>,
        #[command(flatten)]
        key: KeyArg,
    },
    /// Prints the agent line of an Agent block: its state, the reason it
    /// left running, the Claude Code session ID the daemon recorded, the
    /// length of its transcript and the result of its last turn.
    Show {
        /// The Agent block ID.
        block_id: String,
    },
    /// Prints the transcript of an Agent block, one item line per item, in
    /// order.
    ///
    /// Each line is `item <INDEX> <KIND>` and the fields of its kind, a text
    /// that may hold spaces last: user_message, assistant_message,
    /// tool_call, tool_result, progress, permission_request,
    /// permission_outcome, turn_result or invalid_line. Every text from
    /// Claude Code is the one the daemon kept, cut to its cap when
    /// truncated=true.
    Transcript {
        /// The Agent block ID.
        block_id: String,
        /// The index of the last item already read; the items after it are
        /// printed. 0 prints the whole transcript.
        #[arg(long, value_name = "N", default_value_t = 0)]
        after: u64,
        /// Keeps printing new items while a turn runs, waiting on the
        /// workspace's event stream, and ends once the block is idle,
        /// failed or interrupted.
        #[arg(long)]
        follow: bool,
    },
}

/// Runs the `agent` command `command` on `client`, or, for `transcript
/// --follow`, on `client` and the event stream of the daemon of `endpoint`.
pub(crate) async fn run(
    endpoint: &Endpoint,
    client: &mut Client,
    command: AgentCommand,
    out: &mut impl Write,
) -> Result<(), Failure> {
    match command {
        AgentCommand::Create {
            session_id,
            message,
            key,
        } => {
            let key = key.resolve(out)?;
            let created = client
                .create_agent(&session_id, &key, &CreateAgentBlockRequest { message })
                .await?;
            writeln!(out, "{}", started_line(&created.agent, created.seq))?;
        }
        AgentCommand::Send {
            block_id,
            message,
            key,
        } => {
            let key = key.resolve(out)?;
            let sent = client
                .send_agent_message(&block_id, &key, &SendAgentMessageRequest { message })
                .await?;
            writeln!(out, "{}", started_line(&sent.agent, sent.seq))?;
        }
        AgentCommand::Resume {
            block_id,
            message,
            key,
        } => {
            let key = key.resolve(out)?;
            let resumed = client
                .resume_agent(&block_id, &key, &ResumeAgentBlockRequest { message })
                .await?;
            writeln!(out, "{}", started_line(&resumed.agent, resumed.seq))?;
        }
        AgentCommand::Show { block_id } => {
            let shown = client.show_agent(&block_id).await?;
            writeln!(out, "{}", agent_line(&shown.agent))?;
        }
        AgentCommand::Transcript {
            block_id,
            after,
            follow: false,
        } => {
            write_pages(client, &block_id, after, out, &mut io::stderr()).await?;
        }
        AgentCommand::Transcript {
            block_id,
            after,
            follow: true,
        } => follow(endpoint, client, &block_id, after, out).await?,
    }
    Ok(())
}

/// Prints every item of the Agent block `block_id`'s transcript after the
/// index `after`, page by page, until a page reaches the length the
/// transcript had when it was read; notes each item of an unknown kind on
/// `err`. Answers the index of the last item read.
async fn write_pages(
    client: &mut Client,
    block_id: &str,
    mut after: u64,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<u64, Failure> {
    loop {
        let page = client
            .agent_transcript(block_id, after, MAX_TRANSCRIPT_PAGE_ITEMS)
            .await?;
        write_items(out, err, &page.items)?;
        out.flush()?;
        match page.items.last() {
            Some(last) if last.index < page.transcript_len => after = last.index,
            Some(last) => return Ok(last.index),
            None => return Ok(after),
        }
    }
}

/// Prints the item line of each item of `items` this client knows, and a
/// `note:` line on `err` for each other one.
fn write_items(
    out: &mut impl Write,
    err: &mut impl Write,
    items: &[AgentTranscriptItem],
) -> io::Result<()> {
    for item in items {
        match item_line(item) {
            Some(line) => writeln!(out, "{line}")?,
            None => {
                // A note that cannot be written loses nothing the transcript
                // needs.
                let _ = writeln!(err, "note: skipped item {} of an unknown kind", item.index);
            }
        }
    }
    Ok(())
}

/// Prints the transcript of the Agent block `block_id` after the index
/// `after` and keeps printing it until the block is not `running`, waiting
/// on the event stream of its workspace; see the module documentation.
async fn follow(
    endpoint: &Endpoint,
    client: &mut Client,
    block_id: &str,
    mut after: u64,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let mut err = io::stderr();
    let agent = client.show_agent(block_id).await?.agent;
    if !agent.state.is_running() {
        write_pages(client, block_id, after, out, &mut err).await?;
        return Ok(());
    }
    let latest = client
        .show_workspace(&agent.workspace_id)
        .await?
        .workspace
        .last_seq;
    let mut events = BlockEvents::subscribe(endpoint, &agent.workspace_id, latest).await?;
    loop {
        after = write_pages(client, block_id, after, out, &mut err).await?;
        if !client.show_agent(block_id).await?.agent.state.is_running() {
            write_pages(client, block_id, after, out, &mut err).await?;
            return Ok(());
        }
        events.next_of(block_id, after).await?;
    }
}

/// The event stream of a workspace, read for the events of one Agent block.
struct BlockEvents {
    socket: WebSocketStream<DaemonStream>,
}

impl BlockEvents {
    /// Subscribes to the events of `workspace_id` after the sequence number
    /// `after`.
    async fn subscribe(
        endpoint: &Endpoint,
        workspace_id: &str,
        after: u64,
    ) -> Result<Self, ClientError> {
        let mut socket = endpoint
            .open_socket(&local::events_path(workspace_id), "event stream")
            .await?;
        let subscribe = ClientMessage::Subscribe(Subscribe {
            versions: SUPPORTED_VERSIONS.to_vec(),
            after,
        });
        let subscribe = serde_json::to_string(&subscribe).map_err(|error| {
            ClientError::Local(format!("cannot write the subscription: {error}"))
        })?;
        socket
            .send(Message::text(subscribe))
            .await
            .map_err(|error| ClientError::Local(format!("cannot subscribe: {error}")))?;
        Ok(Self { socket })
    }

    /// Waits for the next event whose subject is the Agent block
    /// `block_id`; `after`, the index of the last item printed, names where
    /// to follow again from when the stream ends first.
    async fn next_of(&mut self, block_id: &str, after: u64) -> Result<(), ClientError> {
        let ended = |reason: Option<DisconnectReason>| {
            let reason = reason
                .map(|reason| format!("{reason}: "))
                .unwrap_or_default();
            ClientError::Local(format!(
                "{reason}the daemon closed the event stream while following the Agent block \
                 {block_id} after item {after}; follow again with --after {after}"
            ))
        };
        loop {
            let message = match self.socket.next().await {
                None => return Err(ended(None)),
                Some(Err(error)) => {
                    return Err(ClientError::Local(format!(
                        "the event stream failed while following the Agent block {block_id} \
                         after item {after}: {error}; follow again with --after {after}"
                    )));
                }
                Some(Ok(message)) => message,
            };
            match message {
                Message::Text(text) => {
                    let message: ServerMessage =
                        serde_json::from_str(text.as_str()).map_err(|error| {
                            ClientError::Local(format!(
                                "the daemon sent a stream message that is not protocol JSON: \
                                 {error}"
                            ))
                        })?;
                    match message {
                        ServerMessage::Event(EventFrame { event })
                            if event.subject_id == block_id =>
                        {
                            return Ok(());
                        }
                        ServerMessage::ResnapshotRequired(answer) => {
                            return Err(ClientError::Refused(answer.to_error_body()));
                        }
                        ServerMessage::Error(body) => return Err(ClientError::Refused(body)),
                        ServerMessage::Subscribed(_)
                        | ServerMessage::Event(_)
                        | ServerMessage::Unknown => {}
                    }
                }
                Message::Close(frame) => {
                    return Err(ended(frame.as_ref().and_then(|frame| {
                        DisconnectReason::from_close_code(frame.code.into())
                    })));
                }
                Message::Binary(_) => {
                    return Err(ClientError::Local(
                        "the daemon sent a binary message on the event stream".to_owned(),
                    ));
                }
                // tungstenite answers pings itself.
                Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
            }
        }
    }
}

/// `ok <ID> seq=<N> state=<STATE>`: the answer to a request that started a
/// turn of `agent`, whose first event has the sequence number `seq`.
pub(crate) fn started_line(agent: &AgentBlock, seq: u64) -> String {
    format!(
        "{} state={}",
        ok_line(&agent.id, Some(seq)),
        escape(agent.state.as_str())
    )
}

/// `agent <ID> state=<STATE> reason=<REASON|-> claude_code_session=<ID|->
/// transcript_len=<N> session=<SESSION_ID> last_turn=<OUTCOME|->`, then `
/// duration_ms=<N|-> truncated=<true|false> result=<TEXT>` when a turn ended
/// with a result, its text last as it may hold spaces.
pub(crate) fn agent_line(agent: &AgentBlock) -> String {
    let mut line = format!(
        "agent {} state={} reason={} claude_code_session={} transcript_len={} session={} \
         last_turn={}",
        agent.id,
        escape(agent.state.as_str()),
        agent
            .state_reason
            .as_ref()
            .map_or_else(|| "-".to_owned(), |reason| escape(reason.as_str())),
        agent
            .claude_code_session_id
            .as_deref()
            .map_or_else(|| "-".to_owned(), escape),
        agent.transcript_len,
        escape(&agent.session_id),
        agent
            .last_turn
            .as_ref()
            .map_or_else(|| "-".to_owned(), |turn| escape(turn.outcome.as_str()))
    );
    if let Some(turn) = &agent.last_turn {
        line.push_str(&format!(
            " duration_ms={} truncated={} result={}",
            duration_text(turn),
            turn.text.truncated,
            escape(&turn.text.text)
        ));
    }
    line
}

/// The duration of `turn` in milliseconds, or `-` when Claude Code
/// reported none.
fn duration_text(turn: &AgentTurnResult) -> String {
    turn.duration_ms
        .map_or_else(|| "-".to_owned(), |duration| duration.to_string())
}

/// `truncated=<true|false> <FIELD>=<TEXT>`: the end of an item line with the
/// bounded text `text`.
fn bounded(field: &str, text: &BoundedText) -> String {
    format!(
        "truncated={} {field}={}",
        text.truncated,
        escape(&text.text)
    )
}

/// `-` for none, else the escaped `id`.
fn optional(id: Option<&str>) -> String {
    id.map_or_else(|| "-".to_owned(), escape)
}

/// `item <INDEX> <KIND>` and the fields of the kind of `item`, as the module
/// documentation lists them; `None` for an item of a kind this client does
/// not know.
pub(crate) fn item_line(item: &AgentTranscriptItem) -> Option<String> {
    let fields = match &item.entry {
        AgentTranscriptEntry::UserMessage { sender, text } => format!(
            "user_message sender={} {}",
            principal_name(sender),
            bounded("text", text)
        ),
        AgentTranscriptEntry::AssistantMessage { text } => {
            format!("assistant_message {}", bounded("text", text))
        }
        AgentTranscriptEntry::ToolCall {
            tool_use_id,
            tool,
            input,
        } => format!(
            "tool_call tool_use={} tool={} {}",
            escape(tool_use_id),
            escape(tool),
            bounded("input", input)
        ),
        AgentTranscriptEntry::ToolResult {
            tool_use_id,
            is_error,
            content,
        } => format!(
            "tool_result tool_use={} is_error={is_error} {}",
            escape(tool_use_id),
            bounded("content", content)
        ),
        AgentTranscriptEntry::Progress { text } => format!("progress {}", bounded("text", text)),
        AgentTranscriptEntry::PermissionRequest {
            tool_use_id,
            tool,
            input,
            approval_id,
        } => format!(
            "permission_request tool_use={} tool={} approval={} {}",
            escape(tool_use_id),
            escape(tool),
            optional(approval_id.as_deref()),
            bounded("input", input)
        ),
        AgentTranscriptEntry::PermissionOutcome {
            tool_use_id,
            outcome,
            approval_id,
            decided_by,
        } => format!(
            "permission_outcome tool_use={} outcome={} approval={} decided_by={}",
            escape(tool_use_id),
            escape(outcome.as_str()),
            optional(approval_id.as_deref()),
            decider_name(decided_by.as_ref())
        ),
        AgentTranscriptEntry::TurnResult(turn) => format!(
            "turn_result outcome={} duration_ms={} {}",
            escape(turn.outcome.as_str()),
            duration_text(turn),
            bounded("text", &turn.text)
        ),
        AgentTranscriptEntry::InvalidLine { reason, excerpt } => format!(
            "invalid_line reason={} {}",
            escape(reason.as_str()),
            bounded("excerpt", excerpt)
        ),
        AgentTranscriptEntry::Unknown => return None,
    };
    Some(format!("item {} {fields}", item.index))
}

/// The fields an Agent block event adds to its event line, as the module
/// documentation lists them, and nothing for any other event. A field the
/// payload does not hold readably is `unknown`.
pub(crate) fn event_fields(event: &Event) -> Option<String> {
    let payload = &event.payload;
    let text = |value: Option<&Value>| match value {
        None | Some(Value::Null) => "-".to_owned(),
        Some(value) => value.as_str().map_or_else(|| "unknown".to_owned(), escape),
    };
    let field = |name: &str| text(payload.get(name));
    let states = || format!("from={} state={}", field("from"), field("state"));
    match event.event_type {
        EventType::AgentTurnStarted => Some(states()),
        EventType::AgentItemAppended => {
            let item = payload.get("item");
            let index = item
                .and_then(|item| item.get("index"))
                .and_then(Value::as_u64)
                .map_or_else(|| "unknown".to_owned(), |index| index.to_string());
            let kind = text(
                item.and_then(|item| item.get("entry"))
                    .and_then(|entry| entry.get("kind")),
            );
            Some(format!("item={index} kind={kind}"))
        }
        EventType::AgentSessionRecorded => Some(format!(
            "claude_code_session={}",
            field("claude_code_session_id")
        )),
        EventType::AgentTurnEnded => Some(format!(
            "{} reason={} last_turn={}",
            states(),
            field("state_reason"),
            text(payload.get("result").and_then(|result| {
                if result.is_null() {
                    Some(result)
                } else {
                    result.get("outcome")
                }
            }))
        )),
        EventType::AgentInterrupted => {
            Some(format!("{} reason={}", states(), field("state_reason")))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn agent(state: &str) -> AgentBlock {
        let running = state == "running";
        serde_json::from_value(json!({
            "id": "blk_a",
            "workspace_id": "ws_a",
            "session_id": "ses_a",
            "state": state,
            "state_reason": if running { Value::Null } else { json!("turn_completed") },
            "claude_code_session_id": if running { Value::Null } else { json!("3f2a-9c1e") },
            "last_turn": if running { Value::Null } else { json!({
                "outcome": "success",
                "text": {"text": "There are\n3 regions.", "truncated": true},
                "duration_ms": 5120,
            }) },
            "transcript_len": 7,
            "created_at": 1,
            "updated_at": 2,
        }))
        .unwrap()
    }

    #[test]
    fn an_agent_block_prints_its_state_session_and_last_result_last() {
        assert_eq!(
            agent_line(&agent("running")),
            "agent blk_a state=running reason=- claude_code_session=- transcript_len=7 \
             session=ses_a last_turn=-"
        );
        assert_eq!(
            agent_line(&agent("idle")),
            "agent blk_a state=idle reason=turn_completed claude_code_session=3f2a-9c1e \
             transcript_len=7 session=ses_a last_turn=success duration_ms=5120 truncated=true \
             result=There are\\n3 regions."
        );
        let mut failed = agent("idle");
        failed.state = noetaxis_protocol::AgentState::parse("paused");
        failed.last_turn = failed.last_turn.map(|turn| AgentTurnResult {
            duration_ms: None,
            ..turn
        });
        assert!(
            agent_line(&failed).contains(" state=paused ")
                && agent_line(&failed).contains(" duration_ms=- "),
            "{}",
            agent_line(&failed)
        );
        assert_eq!(
            started_line(&agent("running"), 12),
            "ok blk_a seq=12 state=running"
        );
    }

    fn item(index: u64, entry: Value) -> AgentTranscriptItem {
        serde_json::from_value(json!({"index": index, "recorded_at": 5, "entry": entry})).unwrap()
    }

    fn whole(text: &str) -> Value {
        json!({"text": text, "truncated": false})
    }

    #[test]
    fn every_transcript_item_prints_as_one_line_with_its_text_last() {
        let lines: Vec<Option<String>> = [
            json!({"kind": "user_message", "sender": {"type": "local_owner"}, "text": whole("How many\nregions?")}),
            json!({
                "kind": "user_message",
                "sender": {"type": "device", "device_id": "dev_a"},
                "text": whole("And by month?"),
            }),
            json!({"kind": "assistant_message", "text": {"text": "There are", "truncated": true}}),
            json!({
                "kind": "tool_call",
                "tool_use_id": "toolu_01",
                "tool": "mcp__noetaxis__execute_query",
                "input": whole("{\"statement\":\"SELECT 1\"}"),
            }),
            json!({"kind": "tool_result", "tool_use_id": "toolu_01", "is_error": true, "content": whole("no\\such")}),
            json!({"kind": "progress", "text": whole("session started")}),
            json!({
                "kind": "permission_request",
                "tool_use_id": "toolu_02",
                "tool": "Bash",
                "input": whole("{\"command\":\"ls\"}"),
                "approval_id": "apr_a",
            }),
            json!({
                "kind": "permission_request",
                "tool_use_id": "toolu_03",
                "tool": "Read",
                "input": whole("{}"),
                "approval_id": null,
            }),
            json!({
                "kind": "permission_outcome",
                "tool_use_id": "toolu_02",
                "outcome": "deny",
                "approval_id": "apr_a",
                "decided_by": {"kind": "timeout"},
            }),
            json!({
                "kind": "permission_outcome",
                "tool_use_id": "toolu_03",
                "outcome": "allow",
                "approval_id": null,
                "decided_by": null,
            }),
            json!({"kind": "turn_result", "outcome": "error", "text": whole("max turns"), "duration_ms": null}),
            json!({"kind": "invalid_line", "reason": "too_long", "excerpt": {"text": "", "truncated": true}}),
            json!({"kind": "thinking", "text": "hmm"}),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, entry)| item(index as u64 + 1, entry))
        .map(|item| item_line(&item))
        .collect();
        assert_eq!(
            lines,
            [
                Some("item 1 user_message sender=local_owner truncated=false text=How many\\nregions?"),
                Some("item 2 user_message sender=device:dev_a truncated=false text=And by month?"),
                Some("item 3 assistant_message truncated=true text=There are"),
                Some(
                    "item 4 tool_call tool_use=toolu_01 tool=mcp__noetaxis__execute_query \
                     truncated=false input={\"statement\":\"SELECT 1\"}"
                ),
                Some(
                    "item 5 tool_result tool_use=toolu_01 is_error=true truncated=false \
                     content=no\\\\such"
                ),
                Some("item 6 progress truncated=false text=session started"),
                Some(
                    "item 7 permission_request tool_use=toolu_02 tool=Bash approval=apr_a \
                     truncated=false input={\"command\":\"ls\"}"
                ),
                Some(
                    "item 8 permission_request tool_use=toolu_03 tool=Read approval=- \
                     truncated=false input={}"
                ),
                Some(
                    "item 9 permission_outcome tool_use=toolu_02 outcome=deny approval=apr_a \
                     decided_by=timeout"
                ),
                Some(
                    "item 10 permission_outcome tool_use=toolu_03 outcome=allow approval=- \
                     decided_by=-"
                ),
                Some("item 11 turn_result outcome=error duration_ms=- truncated=false text=max turns"),
                Some("item 12 invalid_line reason=too_long truncated=true excerpt="),
                None,
            ]
            .map(|line| line.map(str::to_owned))
        );
    }

    #[test]
    fn an_item_of_an_unknown_kind_is_skipped_with_a_note() {
        let items = [
            item(1, json!({"kind": "progress", "text": whole("init")})),
            item(2, json!({"kind": "image", "media_type": "image/png"})),
            item(
                3,
                json!({"kind": "assistant_message", "text": whole("Hi.")}),
            ),
        ];
        let mut out = Vec::new();
        let mut err = Vec::new();
        write_items(&mut out, &mut err, &items).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "item 1 progress truncated=false text=init\n\
             item 3 assistant_message truncated=false text=Hi.\n"
        );
        assert_eq!(
            String::from_utf8(err).unwrap(),
            "note: skipped item 2 of an unknown kind\n"
        );
    }

    fn event(event_type: &str, payload: Value) -> Event {
        Event {
            seq: 9,
            id: "evt_9".to_owned(),
            event_type: EventType::parse(event_type),
            subject_id: "blk_a".to_owned(),
            payload,
            recorded_at: 1,
        }
    }

    #[test]
    fn agent_events_add_their_states_item_session_or_result_and_other_events_nothing() {
        let cases = [
            (
                event(
                    "agent.turn_started",
                    json!({"from": "idle", "state": "running", "block_lifecycle": "running", "block_version": 3}),
                ),
                Some("from=idle state=running"),
            ),
            (
                event(
                    "agent.item_appended",
                    json!({"item": {"index": 4, "recorded_at": 5, "entry": {"kind": "tool_call"}}}),
                ),
                Some("item=4 kind=tool_call"),
            ),
            (
                event(
                    "agent.session_recorded",
                    json!({"claude_code_session_id": "3f2a-9c1e"}),
                ),
                Some("claude_code_session=3f2a-9c1e"),
            ),
            (
                event(
                    "agent.turn_ended",
                    json!({
                        "from": "running",
                        "state": "idle",
                        "state_reason": "turn_completed",
                        "result": {"outcome": "success", "text": whole("ok"), "duration_ms": 1},
                    }),
                ),
                Some("from=running state=idle reason=turn_completed last_turn=success"),
            ),
            (
                event(
                    "agent.turn_ended",
                    json!({"from": "running", "state": "failed", "state_reason": "process_failed", "result": null}),
                ),
                Some("from=running state=failed reason=process_failed last_turn=-"),
            ),
            (
                event(
                    "agent.interrupted",
                    json!({"from": "running", "state": "interrupted", "state_reason": "daemon_restart"}),
                ),
                Some("from=running state=interrupted reason=daemon_restart"),
            ),
            (
                event("agent.item_appended", json!({"item": {"index": "x"}})),
                Some("item=unknown kind=-"),
            ),
            (
                event("agent.turn_started", json!({"from": 1})),
                Some("from=unknown state=-"),
            ),
            (event("block.created", json!({"block_type": "agent"})), None),
        ];
        for (event, fields) in cases {
            assert_eq!(event_fields(&event).as_deref(), fields, "{event:?}");
        }
    }
}
