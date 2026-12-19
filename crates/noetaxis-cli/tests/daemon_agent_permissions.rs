//! Claude Code tool permissions and query provenance of Agent blocks end to
//! end: a real `noetaxisd run` runs the fake Claude Code
//! (crates/noetaxis-daemon/examples/fake_claude.rs) for each turn, the fake
//! launches the real `noetaxis mcp` its run-local MCP configuration names,
//! as Claude Code does, and calls the permission tool that the turn's
//! `--permission-prompt-tool` argument names, or `execute_query`.
//! No test calls a permission or approval route itself to make a request:
//! every request travels from the fake through that MCP server to the
//! daemon, and the tests decide approvals as people would, through `noetaxis
//! daemon approval`.
//!
//! - A permission request that needs an approval is approved by an enrolled
//!   device over the remote listener, a client other than the local one that
//!   created the block: the requester receives allow, the decider recorded is
//!   the device, the request and its outcome are in the block's transcript
//!   and events, and no graph changed.
//! - A request nobody answers is denied by the workspace's approval timeout,
//!   set short with `noetaxisd workspace approvals set`, which the test waits
//!   for as the `approval.denied` event: the requester receives deny.
//! - A tool on the workspace's Claude Code allow list is answered allow with
//!   no approval and no `approval.requested` event, while another tool of the
//!   same turn needs one.
//! - An artifact of a query the block's MCP server ran names the block in
//!   its show operation and its `artifact.created` event, while one of a
//!   query outside any Agent block names none; a server bound to a block of
//!   another session refuses to start.
//!
//! The events are read over the local listener's event stream with a
//! WebSocket client of this file's own ([`Events`]), so their payloads are
//! compared with the transcript.
//! Every wait is for an event, an answer, a recorded call or an exit with
//! the deadline of the support module, never for a fixed time.
//! The support modules (tests/mcp_support/mod.rs and agents.rs) start the
//! daemon and the fake; see them for the skip rule without the sibling
//! `noetaxisd` or the built fake.

mod mcp_support;

#[path = "mcp_support/agents.rs"]
mod agent_support;

use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use agent_support::{FakeClaude, create_agent, request};
use mcp_support::{
    DEADLINE, Daemon, Mcp, Scratch, csv_dir, failure, mcp_output, noetaxis, noetaxisd, scratch,
    sqlite_file, success,
};
use noetaxis_protocol::local;
use noetaxis_protocol::remote::REMOTE_ADDRESS_FILE;
use noetaxis_protocol::{
    AgentBlock, AgentPermissionOutcome, AgentState, AgentTranscriptEntry, AgentTranscriptItem,
    AgentTranscriptResponse, Approval, ApprovalAction, ApprovalDecider, ApprovalState,
    EnrollmentPayload, Event, EventType, Principal, ServerMessage, ShowAgentBlockResponse,
};
use serde_json::{Value, json};

/// The tests' name in a skip notice.
const SUITE: &str = "Agent block permission";

/// Their scratch group.
const GROUP: &str = "noetaxis-cli-daemon-agent-permissions";

/// The Claude Code session ID the fake reports.
const SESSION: &str = "4b1d7c2e-0a9f-4e3b-8c6d-5f7a8b9c0d1e";

/// The permission prompt tool every turn's arguments name.
const PERMISSION_PROMPT_TOOL: &str = "mcp__noetaxis__permission_prompt";

/// A read of the SQLite fixture with four rows.
const ORDERS: &str = "SELECT id, region FROM Orders ORDER BY id";

/// The step of the fake that writes Claude Code's `system` line of subtype
/// `init`.
fn init() -> Value {
    json!({ "emit": {
        "type": "system",
        "subtype": "init",
        "session_id": SESSION,
        "tools": ["Bash", "Read", "mcp__noetaxis__execute_query"],
        "mcp_servers": [{"name": "noetaxis", "status": "connected"}],
    }})
}

/// The step of the fake that asks the permission prompt tool whether it may
/// use `tool` with `input` as the call `id`.
fn permission(tool: &str, input: &Value, id: &str) -> Value {
    json!({ "permission": { "tool_name": tool, "input": input, "tool_use_id": id } })
}

/// The step of the fake that writes a successful `result` line.
fn result(text: &str) -> Value {
    json!({ "emit": {
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "duration_ms": 10,
        "result": text,
        "session_id": SESSION,
    }})
}

/// A turn of the fake that plays `steps`.
fn turn(steps: Vec<Value>) -> Value {
    json!({ "steps": steps })
}

/// One running daemon whose Claude Code is the fake, with the workspace
/// `agents` and its open session.
struct Fixture {
    daemon: Daemon,
    fake: FakeClaude,
    /// The local listener's address.
    address: String,
    workspace_id: String,
    session_id: String,
    // Dropped last, so the daemon stops before its directory goes.
    dir: Scratch,
}

impl Fixture {
    /// The fixture of `test`, with a remote listener too when `remote`, or
    /// `None` when the tests skip.
    fn start(test: &str, remote: bool) -> Option<Self> {
        let binary = noetaxisd(SUITE)?;
        let dir = scratch(GROUP, test);
        let fake = FakeClaude::install(&dir.join("fake"), SUITE)?;
        let mut extra = vec!["--claude-code", fake.path()];
        if remote {
            extra.extend(["--remote-listen", "127.0.0.1:0"]);
        }
        let daemon = Daemon::start(&binary, &dir.join("state"), &extra);
        let address = daemon
            .readiness
            .split(' ')
            .find_map(|field| field.strip_prefix("listen="))
            .unwrap()
            .to_owned();
        let (workspace_id, session_id) = daemon.workspace("agents");
        Some(Self {
            daemon,
            fake,
            address,
            workspace_id,
            session_id,
            dir,
        })
    }

    /// `GET path` on the local listener, which must succeed.
    fn get(&self, path: &str) -> Value {
        let (status, body) = request(&self.address, &self.daemon.token(), "GET", path, None, None);
        assert_eq!(status, 200, "{path}: {body}");
        body
    }

    /// Creates an Agent block in the session as the local owner, over a
    /// connection of its own, and answers its ID.
    fn create(&self, message: &str) -> String {
        create_agent(
            &self.address,
            &self.daemon.token(),
            &self.session_id,
            message,
        )
    }

    /// The Agent block `id` as it stands.
    fn show(&self, id: &str) -> AgentBlock {
        let shown: ShowAgentBlockResponse =
            serde_json::from_value(self.get(&local::agent_block_path(id))).unwrap();
        shown.agent
    }

    /// The whole transcript of the Agent block `id`.
    fn transcript(&self, id: &str) -> Vec<AgentTranscriptItem> {
        let page: AgentTranscriptResponse =
            serde_json::from_value(self.get(&local::agent_transcript_uri(id, 0, 500))).unwrap();
        assert_eq!(page.items.len() as u64, page.transcript_len);
        page.items
    }

    /// Every approval of the workspace.
    fn approvals(&self) -> Vec<Approval> {
        serde_json::from_value(
            self.get(&local::approvals_path(&self.workspace_id))["approvals"].clone(),
        )
        .unwrap()
    }

    /// `noetaxisd workspace approvals set <workspace> <args>`, which must
    /// succeed.
    fn set_approvals(&self, args: &[&str]) {
        let mut command = vec!["workspace", "approvals", "set", &self.workspace_id];
        command.extend(args);
        let output = self.daemon.admin(&command);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
    }

    /// The stdout of `noetaxis daemon <args>` as the local owner, which must
    /// succeed.
    fn local_client(&self, args: &[&str]) -> String {
        let output = self.daemon.client(args);
        assert_eq!(output.status.code(), Some(0), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    /// The event stream of the workspace from its first event.
    fn events(&self) -> Events {
        Events::open(&self.address, &self.daemon.token(), &self.workspace_id)
    }

    /// Every start of the fake: the JSON object it recorded.
    fn invocations(&self) -> Vec<Value> {
        lines(&self.fake.file(".invocations"))
    }

    /// The MCP tool calls the fake recorded once their answer came, waiting
    /// until there are `count` of them.
    fn mcp_calls(&self, count: usize) -> Vec<Value> {
        let start = Instant::now();
        loop {
            let calls = lines(&self.fake.file(".mcp"));
            if calls.len() >= count {
                return calls;
            }
            assert!(
                start.elapsed() < DEADLINE,
                "{} of {count} MCP calls within {DEADLINE:?}; the server said: {}",
                calls.len(),
                fs::read_to_string(self.fake.file(".mcp-stderr")).unwrap_or_default()
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// The arguments of `noetaxis mcp` bound to the session and to the Agent
    /// block `block_id`.
    fn bound_args(&self, block_id: &str) -> Vec<OsString> {
        let mut args = self.daemon.mcp_args(&self.workspace_id, &self.session_id);
        args.extend(["--agent-block".into(), block_id.into()]);
        args
    }
}

/// The JSON lines of `path`, none when it does not exist.
fn lines(path: &std::path::Path) -> Vec<Value> {
    match fs::read_to_string(path) {
        Ok(text) => text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("cannot read {}: {error}", path.display()),
    }
}

/// An enrolled device: its credential file and its ID.
struct Device {
    path: PathBuf,
    id: String,
}

impl Device {
    /// Enrolls the device `name` of the daemon of `fixture`, which listens
    /// remotely, with a payload of `noetaxisd device token`.
    fn enroll(fixture: &Fixture, name: &str) -> Self {
        let remote_address =
            fs::read_to_string(fixture.daemon.state_dir.join(REMOTE_ADDRESS_FILE)).unwrap();
        let output = fixture.daemon.admin(&["device", "token", "--ttl", "10m"]);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let payload = String::from_utf8(output.stdout).unwrap().trim().to_owned();
        let parsed = EnrollmentPayload::parse(&payload).unwrap();
        assert_eq!(parsed.address(), Some(remote_address.trim_end()));
        let path = fixture.dir.join(format!("{name}.json"));
        let output = Command::new(noetaxis())
            .arg("daemon")
            .arg("--device")
            .arg(&path)
            .args(["enroll", &payload, "--name", name])
            .env_remove("NOETAXIS_STATE_DIR")
            .env_remove("NOETAXIS_DEVICE")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let id = String::from_utf8(output.stdout)
            .unwrap()
            .trim_end()
            .strip_prefix("ok ")
            .unwrap()
            .to_owned();
        assert!(id.starts_with("dev_"), "{id}");
        Self { path, id }
    }

    /// The stdout of `noetaxis daemon --device <FILE> <args>`, the device's
    /// own client over the remote listener, which must succeed.
    fn client(&self, args: &[&str]) -> String {
        let output = Command::new(noetaxis())
            .arg("daemon")
            .arg("--device")
            .arg(&self.path)
            .args(args)
            .env_remove("NOETAXIS_STATE_DIR")
            .env_remove("NOETAXIS_DEVICE")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }
}

/// The event stream of a workspace over the local listener, read with a
/// minimal WebSocket client: unfragmented text frames from the daemon, a
/// pong for each ping, and masked text frames to it.
struct Events {
    stream: TcpStream,
}

impl Events {
    /// Subscribes to the events of `workspace_id` after the cursor 0, so
    /// every retained event is replayed first.
    fn open(address: &str, token: &str, workspace_id: &str) -> Self {
        let mut stream = TcpStream::connect(address).unwrap();
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        write!(
            stream,
            "GET {} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\n\
             Upgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
            local::events_path(workspace_id)
        )
        .unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut byte = [0_u8];
            stream.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        let head = String::from_utf8(head).unwrap();
        assert!(head.starts_with("HTTP/1.1 101"), "{head}");
        let mut events = Self { stream };
        events.send(
            0x1,
            json!({ "type": "subscribe", "versions": [1], "after": 0 })
                .to_string()
                .as_bytes(),
        );
        match events.message() {
            ServerMessage::Subscribed(_) => events,
            other => panic!("expected subscribed, got {other:?}"),
        }
    }

    /// Sends one masked frame of `opcode` with `payload`.
    fn send(&mut self, opcode: u8, payload: &[u8]) {
        let mask = [0x5a, 0x17, 0xc3, 0x09];
        let mut frame = vec![0x80 | opcode];
        match payload.len() {
            short @ 0..=125 => frame.push(0x80 | u8::try_from(short).unwrap()),
            medium @ 126..=0xffff => {
                frame.push(0x80 | 126);
                frame.extend(u16::try_from(medium).unwrap().to_be_bytes());
            }
            long => {
                frame.push(0x80 | 127);
                frame.extend(u64::try_from(long).unwrap().to_be_bytes());
            }
        }
        frame.extend(mask);
        frame.extend(
            payload
                .iter()
                .enumerate()
                .map(|(index, byte)| byte ^ mask[index % 4]),
        );
        self.stream.write_all(&frame).unwrap();
    }

    /// The next message of the daemon.
    fn message(&mut self) -> ServerMessage {
        loop {
            let mut header = [0_u8; 2];
            self.stream.read_exact(&mut header).unwrap();
            assert!(header[0] & 0x80 != 0, "a fragmented frame");
            let opcode = header[0] & 0x0f;
            let mut length = u64::from(header[1] & 0x7f);
            if length == 126 {
                let mut bytes = [0_u8; 2];
                self.stream.read_exact(&mut bytes).unwrap();
                length = u64::from(u16::from_be_bytes(bytes));
            } else if length == 127 {
                let mut bytes = [0_u8; 8];
                self.stream.read_exact(&mut bytes).unwrap();
                length = u64::from_be_bytes(bytes);
            }
            assert!(header[1] & 0x80 == 0, "the daemon masked a frame");
            let mut payload = vec![0_u8; usize::try_from(length).unwrap()];
            self.stream.read_exact(&mut payload).unwrap();
            match opcode {
                0x1 => return serde_json::from_slice(&payload).unwrap(),
                0x9 => self.send(0xa, &payload),
                0x8 => panic!("the daemon closed the stream: {payload:?}"),
                _ => {}
            }
        }
    }

    /// The next event.
    fn next(&mut self) -> Event {
        match self.message() {
            ServerMessage::Event(frame) => frame.event,
            other => panic!("expected an event, got {other:?}"),
        }
    }

    /// Every next event until each of `wanted` took one, in whatever order
    /// they come.
    fn until_each(&mut self, wanted: &[&dyn Fn(&Event) -> bool]) -> Vec<Event> {
        let mut found = vec![false; wanted.len()];
        self.until(|event| {
            for (seen, wanted) in found.iter_mut().zip(wanted) {
                *seen |= wanted(event);
            }
            found.iter().all(|seen| *seen)
        })
    }

    /// Every next event up to the first one `wanted` takes, which is the
    /// last.
    fn until(&mut self, mut wanted: impl FnMut(&Event) -> bool) -> Vec<Event> {
        let mut events = Vec::new();
        loop {
            let event = self.next();
            let found = wanted(&event);
            events.push(event);
            if found {
                return events;
            }
        }
    }
}

/// Whether `event` ends the running turn of the Agent block `block_id`.
fn ends_turn(event: &Event, block_id: &str) -> bool {
    event.subject_id == block_id
        && matches!(
            event.event_type,
            EventType::AgentTurnEnded | EventType::AgentInterrupted
        )
}

/// Whether `event` appends `entry` to the transcript of the Agent block
/// `block_id`.
fn appends(event: &Event, block_id: &str, entry: &AgentTranscriptEntry) -> bool {
    event.subject_id == block_id
        && event.event_type == EventType::AgentItemAppended
        && event.payload["item"]["entry"] == serde_json::to_value(entry).unwrap()
}

/// The approval an approval event carries.
fn carried(event: &Event) -> Approval {
    serde_json::from_value(event.payload["approval"].clone()).unwrap()
}

/// The transcript items the `agent.item_appended` events of `events` carry
/// for the Agent block `block_id`, with the sequence number of each.
fn appended(events: &[Event], block_id: &str) -> Vec<(u64, AgentTranscriptItem)> {
    events
        .iter()
        .filter(|event| {
            event.subject_id == block_id && event.event_type == EventType::AgentItemAppended
        })
        .map(|event| {
            (
                event.seq,
                serde_json::from_value(event.payload["item"].clone()).unwrap(),
            )
        })
        .collect()
}

/// The entries of `items` that are permission requests or outcomes.
fn permissions(items: &[AgentTranscriptItem]) -> Vec<&AgentTranscriptEntry> {
    items
        .iter()
        .map(|item| &item.entry)
        .filter(|entry| {
            matches!(
                entry,
                AgentTranscriptEntry::PermissionRequest { .. }
                    | AgentTranscriptEntry::PermissionOutcome { .. }
            )
        })
        .collect()
}

#[test]
fn a_permission_request_through_the_blocks_mcp_server_is_approved_by_a_second_client() {
    let Some(fixture) = Fixture::start("approved", true) else {
        return;
    };
    let phone = Device::enroll(&fixture, "phone");
    // The graph of a discovered source, which approving a tool permission
    // leaves as it is.
    let shop = fixture
        .daemon
        .register(&fixture.workspace_id, "shop", "sqlite", &sqlite_file());
    fixture.daemon.discover(&shop);
    let graph = fs::read(fixture.daemon.graph(&shop)).unwrap();

    let input = json!({"command": "ls data", "description": "List the data files"});
    fixture.fake.play(&[turn(vec![
        init(),
        permission("Bash", &input, "toolu_bash_1"),
        result("Listed the data files."),
    ])]);
    let mut events = fixture.events();
    let block_id = fixture.create("List the data files.");

    // The request is a pending approval that names the block and the tool.
    let requested = events.until(|event| event.event_type == EventType::ApprovalRequested);
    let approval = carried(requested.last().unwrap());
    assert_eq!(approval.state, ApprovalState::Pending);
    assert_eq!(approval.block_id.as_deref(), Some(block_id.as_str()));
    assert_eq!(approval.session_id, fixture.session_id);
    assert_eq!(approval.requester.principal, Principal::LocalOwner);
    let ApprovalAction::ClaudeCodeTool {
        tool,
        input: asked,
        block_id: of,
    } = &approval.action
    else {
        panic!("not a tool permission: {approval:?}");
    };
    assert_eq!((tool.as_str(), of.as_str()), ("Bash", block_id.as_str()));
    assert_eq!(serde_json::from_str::<Value>(&asked.text).unwrap(), input);
    assert!(!asked.truncated);
    // The local client lists it with the block and the tool.
    let listed = fixture.local_client(&["approval", "list", &fixture.workspace_id, "--pending"]);
    assert!(
        listed.contains(&format!(
            "approval {} state=pending action=claude_code_tool block={block_id} tool=Bash \
             input_truncated=false",
            approval.id
        )),
        "{listed}"
    );
    // Nothing answered the requester yet.
    assert_eq!(lines(&fixture.fake.file(".mcp")), Vec::<Value>::new());

    // A second client, the enrolled device over the remote listener, approves.
    let approved = phone.client(&["approval", "approve", &approval.id]);
    assert!(
        approved.contains(&format!("decided_by=device:{}", phone.id)),
        "{approved}"
    );
    let decider = ApprovalDecider::Device {
        device_id: phone.id.clone(),
    };
    let outcome = AgentTranscriptEntry::PermissionOutcome {
        tool_use_id: "toolu_bash_1".to_owned(),
        outcome: AgentPermissionOutcome::Allow,
        approval_id: Some(approval.id.clone()),
        decided_by: Some(decider.clone()),
    };
    // The outcome is appended once the approval settled, which may come
    // after the turn ended.
    let rest = events.until_each(&[&|event| ends_turn(event, &block_id), &|event| {
        appends(event, &block_id, &outcome)
    }]);
    assert_eq!(fixture.show(&block_id).state, AgentState::Idle);

    // The requester, Claude Code, received allow with its input whole.
    let calls = fixture.mcp_calls(1);
    let [call] = calls.as_slice() else {
        panic!("one permission call: {calls:?}");
    };
    assert_eq!(call["tool"], "permission_prompt");
    assert_eq!(call["arguments"]["tool_name"], "Bash");
    assert_eq!(
        call["answer"],
        json!({"behavior": "allow", "updatedInput": input})
    );
    // It went through the server the turn's own MCP configuration names, as
    // the turn's --permission-prompt-tool argument names its tool.
    let invocations = fixture.invocations();
    let [started] = invocations.as_slice() else {
        panic!("one start: {invocations:?}");
    };
    let args: Vec<&str> = started["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|arg| arg.as_str().unwrap())
        .collect();
    let named = args
        .iter()
        .position(|arg| *arg == "--permission-prompt-tool")
        .map(|index| args[index + 1]);
    assert_eq!(named, Some(PERMISSION_PROMPT_TOOL));
    let server = &started["mcp_config"]["mcpServers"]["noetaxis"];
    assert_eq!(server["args"][0], "mcp");
    let server_args: Vec<&str> = server["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|arg| arg.as_str().unwrap())
        .collect();
    assert!(
        server_args
            .windows(2)
            .any(|pair| pair == ["--agent-block", block_id.as_str()]),
        "{server_args:?}"
    );

    // The decider recorded is the device, in the approval and its event.
    let decided = rest
        .iter()
        .find(|event| {
            event.subject_id == approval.id && event.event_type == EventType::ApprovalApproved
        })
        .cloned()
        .unwrap();
    assert_eq!(carried(&decided).decided_by, Some(decider.clone()));
    let shown = fixture.local_client(&["approval", "show", &approval.id]);
    assert!(
        shown.contains("state=approved") && shown.contains(&phone.id),
        "{shown}"
    );

    // The request and its outcome are in the transcript and in the events,
    // the outcome after the decision.
    let transcript = fixture.transcript(&block_id);
    let request = AgentTranscriptEntry::PermissionRequest {
        tool_use_id: "toolu_bash_1".to_owned(),
        tool: "Bash".to_owned(),
        input: asked.clone(),
        approval_id: Some(approval.id.clone()),
    };
    assert_eq!(permissions(&transcript), [&request, &outcome]);
    let mut all = requested;
    all.extend(rest);
    let items = appended(&all, &block_id);
    let in_events: Vec<AgentTranscriptItem> = items.iter().map(|(_, item)| item.clone()).collect();
    assert_eq!(in_events, transcript);
    let outcome_seq = items
        .iter()
        .find(|(_, item)| item.entry == outcome)
        .map(|(seq, _)| *seq)
        .unwrap();
    assert!(decided.seq < outcome_seq);

    // Approving a tool permission wrote nothing to any graph.
    assert_eq!(fs::read(fixture.daemon.graph(&shop)).unwrap(), graph);
}

#[test]
fn a_permission_request_nobody_answers_is_denied_by_the_approval_timeout() {
    let Some(fixture) = Fixture::start("timeout", false) else {
        return;
    };
    fixture.set_approvals(&["--timeout-ms", "500"]);
    let input = json!({"command": "rm -r data"});
    fixture.fake.play(&[turn(vec![
        init(),
        permission("Bash", &input, "toolu_bash_2"),
        result("Could not remove the data."),
    ])]);
    let mut events = fixture.events();
    let block_id = fixture.create("Remove the data.");

    let requested = events.until(|event| event.event_type == EventType::ApprovalRequested);
    let pending = carried(requested.last().unwrap());
    assert_eq!(pending.expires_at - pending.requested_at, 500);
    // No one decides: the timeout denies it, which the test waits for.
    let denial = events.until(|event| {
        event.subject_id == pending.id && event.event_type == EventType::ApprovalDenied
    });
    let denied = carried(denial.last().unwrap());
    assert_eq!(denied.state, ApprovalState::Denied);
    assert_eq!(denied.decided_by, Some(ApprovalDecider::Timeout));
    let outcome = AgentTranscriptEntry::PermissionOutcome {
        tool_use_id: "toolu_bash_2".to_owned(),
        outcome: AgentPermissionOutcome::Deny,
        approval_id: Some(pending.id.clone()),
        decided_by: Some(ApprovalDecider::Timeout),
    };
    let rest = events.until_each(&[&|event| ends_turn(event, &block_id), &|event| {
        appends(event, &block_id, &outcome)
    }]);

    // The requester received deny, never allow.
    let calls = fixture.mcp_calls(1);
    let answer = &calls[0]["answer"];
    assert_eq!(answer["behavior"], "deny", "{answer}");
    assert_eq!(answer.get("updatedInput"), None);
    let message = answer["message"].as_str().unwrap();
    assert!(
        message.contains(&pending.id) && message.contains("timeout"),
        "{message}"
    );

    // The denial is in the block's events and transcript.
    let mut after = denial;
    after.extend(rest);
    assert!(
        appended(&after, &block_id)
            .iter()
            .any(|(_, item)| item.entry == outcome),
        "{after:?}"
    );
    let transcript = fixture.transcript(&block_id);
    assert_eq!(permissions(&transcript).last(), Some(&&outcome));
    assert!(
        fixture
            .approvals()
            .iter()
            .all(|approval| approval.state == ApprovalState::Denied)
    );
}

#[test]
fn an_allowed_tool_is_not_prompted_while_a_tool_off_the_list_needs_an_approval() {
    let Some(fixture) = Fixture::start("allowed", false) else {
        return;
    };
    fixture.set_approvals(&["--allow-tool", "Read"]);
    let read = json!({"file_path": "README.md"});
    let bash = json!({"command": "ls"});
    fixture.fake.play(&[turn(vec![
        init(),
        permission("Read", &read, "toolu_read_1"),
        json!({"wait": "checked"}),
        permission("Bash", &bash, "toolu_bash_3"),
        result("Read the README."),
    ])]);
    let mut events = fixture.events();
    let block_id = fixture.create("Read the README.");

    // The allowed tool is answered allow...
    let allowed = AgentTranscriptEntry::PermissionOutcome {
        tool_use_id: "toolu_read_1".to_owned(),
        outcome: AgentPermissionOutcome::Allow,
        approval_id: None,
        decided_by: None,
    };
    let before = events.until(|event| appends(event, &block_id, &allowed));
    let calls = fixture.mcp_calls(1);
    assert_eq!(
        calls[0]["answer"],
        json!({"behavior": "allow", "updatedInput": read})
    );
    // ...with no approval record and no approval.requested event.
    assert_eq!(fixture.approvals(), Vec::<Approval>::new());
    assert!(
        before
            .iter()
            .all(|event| event.event_type != EventType::ApprovalRequested),
        "{before:?}"
    );
    let transcript = fixture.transcript(&block_id);
    assert_eq!(
        permissions(&transcript),
        [
            &AgentTranscriptEntry::PermissionRequest {
                tool_use_id: "toolu_read_1".to_owned(),
                tool: "Read".to_owned(),
                input: noetaxis_protocol::BoundedText::new(&read.to_string(), 16_384),
                approval_id: None,
            },
            &allowed,
        ]
    );

    // The tool off the list, in the same turn, needs an approval.
    fixture.fake.tell("checked");
    let requested = events.until(|event| event.event_type == EventType::ApprovalRequested);
    let approval = carried(requested.last().unwrap());
    assert!(
        matches!(&approval.action, ApprovalAction::ClaudeCodeTool { tool, .. } if tool == "Bash"),
        "{approval:?}"
    );
    let denied = fixture.local_client(&["approval", "deny", &approval.id]);
    assert!(denied.contains("decided_by=local_owner"), "{denied}");
    let mut all = before;
    all.extend(requested);
    all.extend(events.until(|event| ends_turn(event, &block_id)));
    let calls = fixture.mcp_calls(2);
    assert_eq!(calls[1]["answer"]["behavior"], "deny");
    assert_eq!(
        calls[1]["answer"]["message"],
        format!("approval {} was denied", approval.id)
    );
    // One approval and one approval.requested event in all, both of Bash.
    let approvals = fixture.approvals();
    assert_eq!(approvals.len(), 1);
    assert_eq!(approvals[0].id, approval.id);
    let requests: Vec<&Event> = all
        .iter()
        .filter(|event| event.event_type == EventType::ApprovalRequested)
        .collect();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].subject_id, approval.id);
}

#[test]
fn an_artifact_of_a_query_through_the_blocks_mcp_server_names_the_block_and_others_none() {
    let Some(fixture) = Fixture::start("provenance", false) else {
        return;
    };
    let daemon = &fixture.daemon;
    let shop = daemon.register(&fixture.workspace_id, "shop", "sqlite", &sqlite_file());
    daemon.discover(&shop);
    let activity = daemon.register(&fixture.workspace_id, "activity", "csv", &csv_dir());
    daemon.discover(&activity);
    fixture.fake.play(&[turn(vec![
        init(),
        json!({ "mcp_call": {
            "name": "execute_query",
            "arguments": {"source_id": shop, "statement": ORDERS, "idempotency_key": "orders"},
        }}),
        json!({"wait": "queried"}),
        result("There are four orders."),
    ])]);
    let mut events = fixture.events();
    let block_id = fixture.create("How many orders are there?");

    // The query of the block's own MCP server.
    let calls = fixture.mcp_calls(1);
    let answer = &calls[0]["response"]["structuredContent"];
    assert_eq!(answer["row_count"], 4, "{calls:?}");
    let artifact_id = answer["artifact_id"].as_str().unwrap().to_owned();

    // A server bound to the block declares the permission tool last and
    // checks arguments as every server does; an unbound one declares none
    // and runs a query outside any Agent block.
    let bound = Mcp::start(&fixture.bound_args(&block_id));
    let (name, _, tools_capability, _) = bound.server();
    assert_eq!(name, "noetaxis");
    assert!(tools_capability);
    let tools: Vec<String> = bound
        .tools()
        .iter()
        .map(|tool| tool.name.to_string())
        .collect();
    assert_eq!(tools.last().map(String::as_str), Some("permission_prompt"));
    let (code, _) = failure(&bound.call("execute_query", json!({"source_id": shop})));
    assert_eq!(code, "invalid_arguments");
    for line in bound.stdout().lines() {
        let message: Value = serde_json::from_str(line).unwrap();
        assert_eq!(message["jsonrpc"], "2.0", "{line}");
    }
    assert_eq!(bound.stderr(), "");
    assert_eq!(bound.close().code(), Some(0));
    let outside = Mcp::start(&daemon.mcp_args(&fixture.workspace_id, &fixture.session_id));
    assert!(
        outside
            .tools()
            .iter()
            .all(|tool| tool.name != "permission_prompt")
    );
    // An unbound server answers the permission tool as an unknown tool.
    let unknown_tool = outside.call_raw(
        "permission_prompt",
        json!({"tool_name": "Bash", "input": {}, "tool_use_id": "toolu_x"}),
    );
    assert!(unknown_tool.is_err(), "{unknown_tool:?}");
    let other = success(&outside.call(
        "execute_query",
        json!({"source_id": activity, "statement": "SELECT * FROM users", "idempotency_key": "users"}),
    ));
    let other_id = other["artifact_id"].as_str().unwrap().to_owned();
    assert_eq!(outside.close().code(), Some(0));
    fixture.fake.tell("queried");
    let seen = events.until(|event| ends_turn(event, &block_id));

    // The show operation names the block, or none.
    let provenance =
        |id: &str| fixture.get(&local::artifact_path(id))["artifact"]["provenance"].clone();
    assert_eq!(
        provenance(&artifact_id)["origin_block_id"],
        block_id.as_str()
    );
    assert_eq!(provenance(&other_id)["origin_block_id"], Value::Null);
    let shown = fixture.local_client(&["artifact", "show", &artifact_id]);
    assert!(
        shown.contains(&format!("origin_block={block_id}")),
        "{shown}"
    );
    let shown = fixture.local_client(&["artifact", "show", &other_id]);
    assert!(shown.contains("origin_block=none"), "{shown}");

    // So does the artifact.created event.
    let created = |id: &str| {
        seen.iter()
            .find(|event| event.subject_id == id && event.event_type == EventType::ArtifactCreated)
            .unwrap_or_else(|| panic!("no artifact.created of {id}"))
            .payload
            .clone()
    };
    assert_eq!(created(&artifact_id)["origin_block_id"], block_id.as_str());
    let outside_payload = created(&other_id);
    assert!(
        outside_payload
            .get("origin_block_id")
            .is_none_or(Value::is_null),
        "{outside_payload}"
    );

    // A server bound to a block of another session, or to no Agent block,
    // refuses to start.
    let other_session = daemon.create(&["session", "create", &fixture.workspace_id]);
    let mut elsewhere = daemon.mcp_args(&fixture.workspace_id, &other_session);
    elsewhere.extend(["--agent-block".into(), block_id.clone().into()]);
    let mut unknown = daemon.mcp_args(&fixture.workspace_id, &fixture.session_id);
    unknown.extend([
        "--agent-block".into(),
        "blk_01jfz8m7r1n5c2h3k4p5q6r7sa".into(),
    ]);
    for args in [elsewhere, unknown] {
        let refused = mcp_output(&args);
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        let stderr = String::from_utf8(refused.stderr).unwrap();
        assert!(
            stderr.starts_with("error: ") && stderr.contains("has no Agent block"),
            "{stderr}"
        );
        assert!(refused.stdout.is_empty());
    }
}
