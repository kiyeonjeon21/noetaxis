//! Agent blocks of a real `noetaxisd run` whose Claude Code is the fake
//! executable `examples/fake_claude.rs`, for the tests of Agent blocks.
//!
//! [`FakeClaude::install`] links the built fake as `claude` in a directory
//! of the test's own and writes its scenario beside it, the turns the fake
//! plays one per start; [`FakeClaude::configure`] gives a daemon that
//! executable with `--claude-code`, and [`FakeClaude::invocations`] and
//! [`FakeClaude::stdin`] read back how the daemon started it and what it
//! wrote on its standard input.
//! The fake is built by `cargo test`, as an example of the crate, at
//! `target/<profile>/examples/fake_claude`, in the directory of the
//! `noetaxisd` under test; when it is absent, as when a test binary was
//! built alone,
//! [`FakeClaude::install`] prints a notice and answers `None`, so the test
//! returns, unless `CI` is set, where it fails.
//!
//! The scenario lines are made with [`init`], [`text`], [`tool_use`],
//! [`tool_result`] and [`result`], in the shapes of Claude Code's
//! stream-json output, and a turn with [`turn`].
//! [`desk`] opens a workspace and a session through any client that sends
//! requests ([`Requests`]); [`create`], [`message`], [`resume`], [`show`]
//! and [`transcript`] drive an Agent block; [`Events`] follows the event
//! stream of a workspace over the local listener and waits for a block's
//! turn to end, so a test waits for what the daemon records, never for a
//! fixed time.
//!
//! It is not part of `daemon_support/mod.rs`, which every daemon protocol
//! test includes and uses whole: a test binary of Agent blocks includes it
//! with `#[path = "daemon_support/agents.rs"] mod agent_support;` beside
//! `mod daemon_support;` at its root, and uses all of it.

use std::fs;
use std::net::TcpStream;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use noetaxis_protocol::local::{self, AUTHORIZATION_HEADER, bearer};
use noetaxis_protocol::{
    AgentBlock, AgentState, AgentTranscriptItem, AgentTranscriptResponse, CreateAgentBlockResponse,
    CreateSessionResponse, CreateWorkspaceResponse, Event, EventType, ResumeAgentBlockResponse,
    SendAgentMessageResponse, ServerMessage, ShowAgentBlockResponse,
};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{self, Message, WebSocket};

use crate::daemon_support::{Client, DEADLINE, Daemon, Reply};

/// The idempotency keys this process made so far.
static KEYS: AtomicU64 = AtomicU64::new(0);

/// A fresh idempotency key that names what it is for.
pub fn key(purpose: &str) -> String {
    format!("{purpose}-{}", KEYS.fetch_add(1, Ordering::Relaxed))
}

/// A client that sends requests to a daemon.
pub trait Requests {
    /// `GET path`.
    fn get(&mut self, path: &str) -> Reply;
    /// `POST path` with the JSON body `body` and, when given, the
    /// idempotency key `key`.
    fn post(&mut self, path: &str, key: Option<&str>, body: &str) -> Reply;
}

impl Requests for Client {
    fn get(&mut self, path: &str) -> Reply {
        Client::get(self, path)
    }

    fn post(&mut self, path: &str, key: Option<&str>, body: &str) -> Reply {
        Client::post(self, path, key, body)
    }
}

/// The fake Claude Code of one test.
pub struct FakeClaude {
    /// The path the daemon starts: a symbolic link to the built fake.
    path: PathBuf,
}

impl FakeClaude {
    /// Links the built fake as `<dir>/claude`, creating `dir`, with the
    /// turns `turns`; `None`, after a notice, when the fake is not built.
    pub fn install(dir: &Path, turns: &[Value]) -> Option<Self> {
        let built = Path::new(env!("CARGO_BIN_EXE_noetaxisd"))
            .with_file_name("examples")
            .join("fake_claude");
        if !built.is_file() {
            let notice = format!(
                "skipped: the fake Claude Code {} is not built; `cargo test --workspace` builds it",
                built.display()
            );
            assert!(std::env::var_os("CI").is_none(), "{notice}");
            eprintln!("{notice}");
            return None;
        }
        fs::create_dir_all(dir).unwrap();
        let path = dir.join("claude");
        symlink(&built, &path).unwrap();
        let fake = Self { path };
        fs::write(
            fake.file(".scenario"),
            json!({ "turns": turns }).to_string(),
        )
        .unwrap();
        Some(fake)
    }

    fn file(&self, suffix: &str) -> PathBuf {
        let mut name = self.path.clone().into_os_string();
        name.push(suffix);
        PathBuf::from(name)
    }

    /// Gives the daemon `command` starts the fake as its Claude Code.
    pub fn configure(&self, command: &mut Command) {
        command.arg("--claude-code").arg(&self.path);
    }

    /// Every start of the fake, in order: the JSON object it recorded.
    pub fn invocations(&self) -> Vec<Value> {
        read_lines(&self.file(".invocations"))
    }

    /// Every line the fake read on its standard input, in order, with the
    /// number of the start that read it.
    pub fn stdin(&self) -> Vec<Value> {
        read_lines(&self.file(".stdin"))
    }
}

/// The JSON lines of `path`, none when it does not exist.
fn read_lines(path: &Path) -> Vec<Value> {
    match fs::read_to_string(path) {
        Ok(text) => text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("cannot read {}: {error}", path.display()),
    }
}

/// A turn of the fake that reads its standard input and plays `steps`.
pub fn turn(steps: Vec<Value>) -> Value {
    json!({ "steps": steps })
}

/// The step that writes Claude Code's `system` line of subtype `init` for
/// the session `session`.
pub fn init(session: &str) -> Value {
    json!({ "emit": {
        "type": "system",
        "subtype": "init",
        "session_id": session,
        "cwd": "/placeholder",
        "tools": ["Bash", "Read", "mcp__noetaxis__execute_query"],
        "mcp_servers": [{"name": "noetaxis", "status": "connected"}],
        "model": "placeholder-model",
        "permissionMode": "default",
    }})
}

/// The step that writes an `assistant` line with the text `text`.
pub fn text(session: &str, text: &str) -> Value {
    json!({ "emit": {
        "type": "assistant",
        "session_id": session,
        "parent_tool_use_id": null,
        "message": {
            "id": "msg_placeholder",
            "role": "assistant",
            "model": "placeholder-model",
            "content": [{"type": "text", "text": text}],
            "usage": {"input_tokens": 1, "output_tokens": 1},
        },
    }})
}

/// The step that writes an `assistant` line that calls the tool `tool` with
/// `input` as the call `id`.
pub fn tool_use(session: &str, id: &str, tool: &str, input: &Value) -> Value {
    json!({ "emit": {
        "type": "assistant",
        "session_id": session,
        "parent_tool_use_id": null,
        "message": {
            "role": "assistant",
            "content": [{"type": "tool_use", "id": id, "name": tool, "input": input}],
        },
    }})
}

/// The step that writes a `user` line with the result `content` of the
/// call `id`.
pub fn tool_result(session: &str, id: &str, content: &str) -> Value {
    json!({ "emit": {
        "type": "user",
        "session_id": session,
        "parent_tool_use_id": null,
        "message": {
            "role": "user",
            "content": [{"type": "tool_result", "tool_use_id": id, "content": content}],
        },
    }})
}

/// The step that writes a successful `result` line with the text `text`.
pub fn result(session: &str, text: &str) -> Value {
    json!({ "emit": {
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "duration_ms": 1234,
        "num_turns": 1,
        "result": text,
        "session_id": session,
        "total_cost_usd": 0,
    }})
}

/// A new workspace with an open session, made by `client`: the workspace's
/// ID and the session's ID.
pub fn desk(client: &mut impl Requests) -> (String, String) {
    let workspace: CreateWorkspaceResponse = client
        .post(
            local::WORKSPACES_PATH,
            Some(&key("workspace")),
            &json!({ "name": "agents" }).to_string(),
        )
        .json();
    let workspace_id = workspace.workspace.id;
    let session: CreateSessionResponse = client
        .post(
            &local::sessions_path(&workspace_id),
            Some(&key("session")),
            "{}",
        )
        .json();
    (workspace_id, session.session.id)
}

/// Creates an Agent block in the session `session_id` with the first
/// message `message` under the key `key`; the reply, unchecked.
pub fn create_with(
    client: &mut impl Requests,
    session_id: &str,
    key: &str,
    message: &str,
) -> Reply {
    client.post(
        &local::agent_blocks_path(session_id),
        Some(key),
        &json!({ "message": message }).to_string(),
    )
}

/// Creates an Agent block in the session `session_id` with the first
/// message `message`, which must succeed, and answers it.
pub fn create(client: &mut impl Requests, session_id: &str, message: &str) -> AgentBlock {
    let created: CreateAgentBlockResponse =
        create_with(client, session_id, &key("agent"), message).json();
    assert!(created.agent.id.starts_with("blk_"), "{created:?}");
    assert_eq!(created.agent.state, AgentState::Running);
    assert_eq!(created.agent.transcript_len, 1);
    created.agent
}

/// Sends the message `message` to the Agent block `id`; the reply,
/// unchecked.
pub fn message_with(client: &mut impl Requests, id: &str, message: &str) -> Reply {
    client.post(
        &local::agent_messages_path(id),
        Some(&key("message")),
        &json!({ "message": message }).to_string(),
    )
}

/// Sends the message `message` to the Agent block `id`, which must start
/// its next turn, and answers the block.
pub fn message(client: &mut impl Requests, id: &str, message: &str) -> AgentBlock {
    let sent: SendAgentMessageResponse = message_with(client, id, message).json();
    assert_eq!(sent.agent.state, AgentState::Running);
    sent.agent
}

/// Resumes the Agent block `id` with the body `body`; the reply, unchecked.
pub fn resume_with(client: &mut impl Requests, id: &str, body: &Value) -> Reply {
    client.post(
        &local::agent_resume_path(id),
        Some(&key("resume")),
        &body.to_string(),
    )
}

/// Resumes the Agent block `id` with the body `body`, which must start its
/// next turn, and answers the block.
pub fn resume(client: &mut impl Requests, id: &str, body: &Value) -> AgentBlock {
    let resumed: ResumeAgentBlockResponse = resume_with(client, id, body).json();
    assert_eq!(resumed.agent.state, AgentState::Running);
    resumed.agent
}

/// The Agent block `id` as it stands.
pub fn show(client: &mut impl Requests, id: &str) -> AgentBlock {
    let shown: ShowAgentBlockResponse = client.get(&local::agent_block_path(id)).json();
    shown.agent
}

/// The whole transcript of the Agent block `id`, read by pages of at most
/// `limit` items, each page checked to follow the one before.
pub fn transcript(client: &mut impl Requests, id: &str, limit: u64) -> Vec<AgentTranscriptItem> {
    let mut items: Vec<AgentTranscriptItem> = Vec::new();
    loop {
        let after = items.last().map_or(0, |item| item.index);
        let page: AgentTranscriptResponse = client
            .get(&local::agent_transcript_uri(id, after, limit))
            .json();
        assert_eq!((page.block_id.as_str(), page.after), (id, after));
        assert!(page.items.len() as u64 <= limit, "{page:?}");
        for (offset, item) in page.items.iter().enumerate() {
            assert_eq!(item.index, after + offset as u64 + 1, "{page:?}");
        }
        let done = page.items.is_empty()
            || page.items.last().map(|item| item.index) == Some(page.transcript_len);
        items.extend(page.items);
        if done {
            return items;
        }
    }
}

/// One event stream of a workspace over the local listener.
pub struct Events {
    socket: WebSocket<TcpStream>,
}

impl Events {
    /// Subscribes to the event stream of `workspace_id` of `daemon` after
    /// the cursor `after`.
    pub fn local(daemon: &Daemon, workspace_id: &str, after: u64) -> Self {
        let stream = TcpStream::connect(daemon.address()).unwrap();
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        stream.set_write_timeout(Some(DEADLINE)).unwrap();
        let mut request = format!(
            "ws://{}{}",
            daemon.address(),
            local::events_path(workspace_id)
        )
        .into_client_request()
        .unwrap();
        request.headers_mut().insert(
            AUTHORIZATION_HEADER,
            HeaderValue::from_str(&bearer(daemon.token())).unwrap(),
        );
        let (socket, response) = tungstenite::client(request, stream).unwrap();
        assert_eq!(response.status().as_u16(), 101);
        let mut events = Self { socket };
        events
            .socket
            .send(Message::text(
                json!({ "type": "subscribe", "versions": [1], "after": after }).to_string(),
            ))
            .unwrap();
        match events.message() {
            ServerMessage::Subscribed(_) => events,
            other => panic!("expected subscribed, got {other:?}"),
        }
    }

    fn message(&mut self) -> ServerMessage {
        loop {
            match self.socket.read() {
                Ok(Message::Text(text)) => {
                    return serde_json::from_str(text.as_str())
                        .unwrap_or_else(|error| panic!("{error}: {}", text.as_str()));
                }
                Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => {}
                Ok(other) => panic!("expected a text message, got {other:?}"),
                Err(error) => panic!("no message within {DEADLINE:?}: {error}"),
            }
        }
    }

    /// The next event.
    pub fn next(&mut self) -> Event {
        match self.message() {
            ServerMessage::Event(frame) => frame.event,
            other => panic!("expected an event, got {other:?}"),
        }
    }

    /// Every event up to the one that ends the running turn of the Agent
    /// block `block_id`, `agent.turn_ended` or `agent.interrupted`, which
    /// is the last.
    pub fn until_turn_ends(&mut self, block_id: &str) -> Vec<Event> {
        let mut events = Vec::new();
        loop {
            let event = self.next();
            let ends = event.subject_id == block_id
                && matches!(
                    event.event_type,
                    EventType::AgentTurnEnded | EventType::AgentInterrupted
                );
            events.push(event);
            if ends {
                return events;
            }
        }
    }
}

/// The transcript items the `agent.item_appended` events of `events`
/// carry, for the Agent block `block_id`.
pub fn appended(events: &[Event], block_id: &str) -> Vec<AgentTranscriptItem> {
    events
        .iter()
        .filter(|event| {
            event.subject_id == block_id && event.event_type == EventType::AgentItemAppended
        })
        .map(|event| serde_json::from_value(event.payload["item"].clone()).unwrap())
        .collect()
}
