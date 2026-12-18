//! The Agent block operations of the service: creating an Agent block with
//! its first message, showing it, sending it a message, resuming it and
//! reading its transcript, and the driver that runs each turn's Claude Code
//! process to its end.
//!
//! An Agent block's ID is the `blk_` ID of its block, and its record is the
//! store's [`Agent`](crate::store::Agent); how Claude Code is run and read
//! is the module [`agent`](crate::agent).
//!
//! # Principals
//!
//! The principal of a request comes from the listener, the local owner on
//! the local listener and the authenticated device on the remote one, never
//! from the body.
//! Any principal the listener authenticated may create an Agent block, send
//! it a message and resume it, the local owner and every enrolled device
//! that is not revoked; the user message is recorded with that principal as
//! its `sender`.
//! Showing a block and reading its transcript need nothing more than the
//! listener's own check.
//!
//! # Starting a turn
//!
//! Creating a block ([`Service::create_agent`]), sending it a message
//! ([`Service::send_agent_message`]) and resuming it
//! ([`Service::resume_agent`]) each start a turn, as admitted work
//! ([`Service::admit`]) refused with `shutting_down` once the daemon stops,
//! whose ticket goes to the driver of the turn (see "The driver of a turn").
//! A message must be one [`is_valid_agent_message`] takes, else the request
//! is refused with `invalid_request` before anything is read or written; a
//! resume without a message sends [`DEFAULT_RESUME_MESSAGE`].
//!
//! The turn is one keyed write of the store, with the fingerprint of the
//! operation, the path's ID, the principal and the body: the store checks
//! the key, the session or the block and its state first, so a retry
//! answers the first response and starts nothing, and a refused request
//! (`unknown_session`, `session_closed`, `unknown_agent_block`,
//! `agent_block_busy`, `agent_block_not_resumable`) starts nothing; then,
//! inside the same write, once the block's ID and its recorded Claude Code
//! session ID are known, the daemon starts the turn's process:
//!
//! 1. it resolves the Claude Code executable
//!    ([`resolve_executable`](crate::agent::process::resolve_executable));
//! 2. it creates the block's working directory and writes the run-local MCP
//!    configuration of the turn ([`McpConfigFile`]);
//! 3. it starts the process with the arguments of
//!    [`arguments`](crate::agent::args::arguments), resuming the block's
//!    recorded session when it has one, with the environment of
//!    [`environment`](crate::agent::process::environment), from which every
//!    variable a registered source names as its password's variable is left
//!    out.
//!
//! When one of these fails, the write rolls back, the MCP configuration is
//! removed, nothing is recorded and the request is refused with
//! `agent_spawn_failed`; when the write fails to commit after the process
//! started, the process is killed.
//! Only a committed write leaves a running process, whose driver then
//! starts; the response is the block, `running`, with the sequence number of
//! the write's first event, `block.created` or `agent.turn_started`.
//!
//! # The driver of a turn
//!
//! Each turn has one task, its driver ([`Driver`]), which holds the turn's
//! admission until it recorded the turn's end, so the shutdown waits for it.
//! It writes the user message to the process's standard input as one
//! stream-json line and closes it, discards its standard error, and reads
//! its standard output line by line with the line reader of
//! [`stream`](crate::agent::stream), recording each line as it comes, each
//! in its own write with its events, raising the advanced signal after each
//! commit:
//!
//! - a session ID the block has not recorded, with
//!   [`Store::record_agent_session`];
//! - the line's transcript entries, bounded and flagged by the parser, with
//!   [`Store::append_agent_items`];
//! - the turn's result with [`Store::finish_agent_turn`], which moves the
//!   block to `idle`.
//!
//! Once the result is recorded, or the process closed its output, the
//! process has [`EXIT_GRACE`] to end; it is then reaped, or killed with its
//! process group and reaped.
//! A turn whose process ended without a result is recorded `failed` with
//! [`Store::fail_agent_turn`].
//! A write the store refuses because the block runs no turn anymore ends
//! the recording; the rest of the output is read and dropped.
//! The turn's MCP configuration is removed when its driver ends.
//!
//! # Stopping and restarting
//!
//! No Claude Code process outlives the daemon that runs it, and nothing
//! starts one again but a client's message or resume.
//! Each turn is counted live from its start until its driver recorded its
//! end, its result, its failure or its interruption, or found the block
//! running no turn anymore, and the shutdown's report gives how many were
//! live when it began
//! ([`ShutDown::agent_turns`](super::ShutDown::agent_turns)): a driver that
//! recorded the result and only waits for its process to end does not count,
//! since its block is `idle`.
//! When the daemon stops gracefully ([`Service::shut_down`]), the driver of
//! each turn sees the phase move to `ShuttingDown`, kills the process with
//! its process group, reaps it and records the block `interrupted` with the
//! reason `daemon_shutdown` and one `agent.interrupted` event, before the
//! shutdown's work deadline, since it holds an admission the shutdown waits
//! for; a turn whose result was recorded already stays `idle`.
//! When the daemon starts, before it listens, [`recover`] records each block
//! still recorded `running`, which a daemon that was killed left,
//! `interrupted` with the reason `daemon_restart` and one `agent.interrupted`
//! event ([`Store::interrupt_running_agents`]), starts no process for it,
//! signals no process (no process ID is recorded), and removes every MCP
//! configuration file a killed daemon left; an approval a permission
//! request left pending is resumed with the others, after it.
//! A killed daemon's Claude Code process is not stopped by the restart: it
//! keeps running its turn and its tools until its next write to its
//! standard output, which fails as the output's reader is gone, and ends
//! then.
//!
//! # Tool permissions
//!
//! Claude Code asks before it uses a tool through the permission tool of the
//! block's MCP server, which sends the request to
//! [`Service::request_agent_permission`] with an idempotency key drawn from
//! the tool call's ID.
//! The request is refused with `invalid_request` before anything is read
//! when its tool name or tool call ID is empty; then it is one keyed write
//! of the store ([`Store::request_agent_permission_keyed`]), whose
//! fingerprint holds the operation, the block, the principal and the body,
//! so a retry answers the first response, `pending` included, and requests
//! no second approval.
//!
//! The request is decided by the approval policy of the block's workspace,
//! read from the store at each request, so a change applies to the next one
//! without a restart: [`ApprovalPolicy::decide`] for
//! [`ActionKind::ClaudeCodeTool`] with the tool's name only, and nothing
//! else of the request, its input or any message, changes the outcome.
//!
//! - A tool the policy allows is answered `allow` at once: the write records
//!   the `permission_request` and its `permission_outcome`, both without an
//!   approval, and no approval and no `approval.requested` event exist for
//!   it.
//! - A tool that needs an approval is answered `pending` with the approval
//!   the write requested, of the action `claude_code_tool` with the tool,
//!   its input bounded by [`MAX_AGENT_TOOL_INPUT_BYTES`] and the block, whose
//!   requester is an agent attribution of the principal the transport
//!   authenticated in the block's workspace and session; it expires the
//!   policy's `timeout_ms` after it was requested, and its timeout is armed
//!   as every approval's is.
//!   The settle paths of the `approvals` module, a decision or the timeout,
//!   append its `permission_outcome` once it settled; approving it touches
//!   no graph, and only an approving decision answers allow.
//! - A tool the policy denies would be answered `deny` with a message,
//!   recorded the same way as an allowed one; the policy of version 1 denies
//!   no tool.
//!
//! The block must be an Agent block that runs a turn: an unknown block is
//! refused with `unknown_agent_block`, and a block that runs none with
//! `agent_block_not_running`, both writing nothing.
//! The tool's input is never logged; the log names the block, the tool and
//! the outcome.
//!
//! [`ApprovalPolicy::decide`]: crate::policy::ApprovalPolicy::decide
//! [`Store::request_agent_permission_keyed`]: crate::store::Store::request_agent_permission_keyed
//! [`Store::record_agent_session`]: crate::store::Store::record_agent_session
//! [`Store::append_agent_items`]: crate::store::Store::append_agent_items
//! [`Store::finish_agent_turn`]: crate::store::Store::finish_agent_turn
//! [`Store::fail_agent_turn`]: crate::store::Store::fail_agent_turn
//! [`Store::interrupt_running_agents`]: crate::store::Store::interrupt_running_agents

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use noetaxis_protocol::{
    AGENT_ATTRIBUTION, AgentPermissionOutcome, AgentPermissionRequest, AgentPermissionResponse,
    AgentTranscriptResponse, Attribution, BoundedText, CreateAgentBlockRequest,
    CreateAgentBlockResponse, DEFAULT_RESUME_MESSAGE, ErrorBody, ErrorCode, IdempotencyKey,
    MAX_AGENT_LINE_BYTES, MAX_AGENT_MESSAGE_BYTES, MAX_AGENT_TOOL_INPUT_BYTES, Principal,
    ResumeAgentBlockRequest, ResumeAgentBlockResponse, SendAgentMessageRequest,
    SendAgentMessageResponse, ShowAgentBlockResponse, is_valid_agent_message,
};
use serde_json::json;
use tokio::io::{self as async_io, AsyncWriteExt};
use tokio::sync::watch;
use tokio::task;
use tokio::time::{self, Instant};

use super::approvals::{policy_principal, protocol_approval};
use super::terminals::{RecoveryError, env_references};
use super::{
    Admitted, Lifecycle, Phase, Service, Signals, fingerprint, internal, parse_response,
    parse_session_id, render, store_error, to_value,
};
use crate::agent::mcp_config::{self, McpConfigFile, McpServer};
use crate::agent::process::{self, AgentProcess, Launch};
use crate::agent::stream::{self, Line, LineReader};
use crate::agent::{Executables, args};
use crate::id::BlockId;
use crate::policy::{ActionKind, Outcome};
use crate::state_dir::{self, AGENT_RUNS_DIR, AGENTS_DIR};
use crate::store::{
    self, AgentInterruption, AgentPermission, AgentPermissionDecision, AgentTurnStart, Committed,
    KeyedWrite, NewAgent, NewAgentPermission, NewAgentTurn, Store, StoreError,
};

/// How long a turn's process may take to end once Claude Code wrote the
/// turn's result or closed its output, before its driver kills it.
pub const EXIT_GRACE: Duration = Duration::from_secs(10);

/// The Agent blocks of the service: what starts their turns, and the turns
/// whose driver runs.
#[derive(Debug)]
pub(super) struct Agents {
    launcher: Launcher,
    live: LiveTurns,
}

/// How many turns run: each is counted from its start until its driver
/// recorded its end; see "Stopping and restarting" in the module
/// documentation.
#[derive(Debug, Clone, Default)]
struct LiveTurns(Arc<AtomicUsize>);

impl LiveTurns {
    /// Counts one more turn until the answer is dropped.
    fn enter(&self) -> LiveTurn {
        self.0.fetch_add(1, Ordering::SeqCst);
        LiveTurn(Arc::clone(&self.0))
    }

    fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

/// One running turn, counted live until it is dropped.
#[derive(Debug)]
struct LiveTurn(Arc<AtomicUsize>);

impl Drop for LiveTurn {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Agents {
    /// The Agent blocks of a daemon whose state directory is `state_dir`,
    /// with the default executables.
    pub(super) fn new(state_dir: &Path) -> Self {
        Self {
            launcher: Launcher {
                executables: Executables::defaults(),
                state_dir: std::path::absolute(state_dir)
                    .unwrap_or_else(|_| state_dir.to_path_buf()),
            },
            live: LiveTurns::default(),
        }
    }
}

/// What [`recover`] did when the daemon started.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Recovered {
    /// How many Agent blocks still recorded `running` it recorded
    /// `interrupted`.
    pub interrupted: usize,
    /// How many entries of the runs directory it removed.
    pub swept: usize,
}

/// Recovers the Agent blocks of the state directory `state_dir` when the
/// daemon starts, before anything is served; see "Stopping and restarting"
/// in the module documentation.
///
/// It blocks.
pub fn recover(store: &Store, state_dir: &Path) -> Result<Recovered, RecoveryError> {
    let interrupted = store.interrupt_running_agents()?;
    let runs = state_dir.join(AGENT_RUNS_DIR);
    let swept = mcp_config::sweep(&runs).map_err(|source| RecoveryError::Sweep {
        path: runs.clone(),
        source,
    })?;
    Ok(Recovered {
        interrupted: interrupted.len(),
        swept,
    })
}

/// What starts a turn's process: the executables Agent blocks run and the
/// state directory their working directories and MCP configurations live
/// in; see "Starting a turn" in the module documentation.
#[derive(Debug, Clone)]
struct Launcher {
    executables: Executables,
    /// The state directory, absolute, since the process and its MCP server
    /// run in another working directory.
    state_dir: PathBuf,
}

/// A turn's process and its MCP configuration, started inside the turn's
/// write.
#[derive(Debug)]
struct Started {
    process: AgentProcess,
    config: McpConfigFile,
}

impl Started {
    /// Kills the process and its group at once, for a write that did not
    /// commit; the MCP configuration is removed as it is dropped.
    fn abort(mut self) {
        self.process.abort();
    }
}

impl Launcher {
    /// Starts the turn of `agent`, which the write being made records
    /// `running`, leaving out of its environment the variables
    /// `references`; it blocks.
    fn start(
        &self,
        agent: &store::Agent,
        references: &HashSet<String>,
    ) -> Result<Started, ErrorBody> {
        let program = process::resolve_executable(
            &self.executables.claude_code,
            std::env::var_os("PATH").as_deref(),
        )
        .map_err(|error| spawn_failed(&error))?;
        let block = agent.id.as_str();
        let agents_dir = self.state_dir.join(AGENTS_DIR);
        let working_directory = agents_dir.join(block);
        state_dir::create_private_dir(&agents_dir)
            .and_then(|()| state_dir::create_private_dir(&working_directory))
            .map_err(|error| {
                internal(format!(
                    "cannot create the working directory of Agent block {block}: {error}"
                ))
            })?;
        let config = McpConfigFile::write(
            &self.state_dir.join(AGENT_RUNS_DIR),
            &McpServer {
                noetaxis: &self.executables.noetaxis,
                state_dir: &self.state_dir,
                workspace_id: agent.workspace_id.as_str(),
                session_id: agent.session_id.as_str(),
                block_id: block,
                block_version: agent.version,
            },
        )
        .map_err(|error| {
            internal(format!(
                "cannot write the MCP configuration of Agent block {block}: {error}"
            ))
        })?;
        let launch = Launch {
            program,
            args: args::arguments(config.path(), agent.claude_code_session_id.as_deref()),
            env: process::environment(|name| std::env::var_os(name), references),
            working_directory,
        };
        let process = AgentProcess::spawn(&launch).map_err(|error| spawn_failed(&error))?;
        Ok(Started { process, config })
    }

    /// Starts the turn of `agent` into `started`, answering the refusal's
    /// message as the error that rolls the write back.
    fn start_into(
        &self,
        agent: &store::Agent,
        references: &HashSet<String>,
        started: &mut Option<Result<Started, ErrorBody>>,
    ) -> Result<(), String> {
        match self.start(agent, references) {
            Ok(turn) => {
                *started = Some(Ok(turn));
                Ok(())
            }
            Err(refusal) => {
                let message = refusal.message.clone();
                *started = Some(Err(refusal));
                Err(message)
            }
        }
    }
}

/// What a write that starts a turn did.
enum Begun {
    /// It committed, and the turn's process runs.
    Applied(Box<Applied>),
    /// The key was written before: the stored response.
    Replayed(String),
}

/// A write that started a turn and committed.
struct Applied {
    /// The block after the write.
    agent: store::Agent,
    /// The events it recorded.
    events: Vec<store::Event>,
    /// The response stored under its key.
    response: String,
    /// The turn's process.
    started: Started,
}

/// What a write that starts a turn did, from what the store answered and
/// what the start inside it left in `started`.
fn begun(
    written: Result<KeyedWrite<store::Agent>, StoreError>,
    started: Option<Result<Started, ErrorBody>>,
) -> Result<Begun, ErrorBody> {
    match (written, started) {
        (
            Ok(KeyedWrite::Applied {
                committed,
                response,
            }),
            Some(Ok(started)),
        ) => Ok(Begun::Applied(Box::new(Applied {
            agent: committed.record,
            events: committed.events,
            response,
            started,
        }))),
        (Ok(KeyedWrite::Applied { .. }), _) => Err(internal(
            "a turn was recorded without its process".to_owned(),
        )),
        (Ok(KeyedWrite::Replayed { response }), started) => {
            if let Some(Ok(started)) = started {
                started.abort();
            }
            Ok(Begun::Replayed(response))
        }
        (Err(error), started) => match started {
            Some(Err(refusal)) => Err(refusal),
            Some(Ok(started)) => {
                // The process started, but nothing of it was recorded.
                started.abort();
                Err(store_error(error))
            }
            None => Err(store_error(error)),
        },
    }
}

impl Service {
    /// The service whose Agent blocks run `executables`; see "The
    /// executables" in [`crate::agent`].
    pub fn with_agent_executables(mut self, executables: Executables) -> Self {
        self.agents.launcher.executables = executables;
        self
    }

    /// How many Agent blocks run a turn whose end is not recorded yet; see
    /// "Stopping and restarting" in the module documentation.
    pub(super) fn live_agent_turns(&self) -> usize {
        self.agents.live.count()
    }

    /// Creates an Agent block of `principal` in the open session
    /// `session_id` under the idempotency key `key` and starts its first
    /// turn; see "Starting a turn" in the module documentation.
    pub async fn create_agent(
        &self,
        session_id: &str,
        key: &IdempotencyKey,
        request: CreateAgentBlockRequest,
        principal: Principal,
    ) -> Result<CreateAgentBlockResponse, ErrorBody> {
        let session = parse_session_id(session_id)?;
        check_message(&request.message)?;
        let fingerprint = fingerprint(
            "create_agent_block",
            json!({
                "session_id": session.as_str(),
                "principal": to_value(&principal)?,
                "body": to_value(&request)?,
            }),
        );
        let key = key.as_str().to_owned();
        // Taken before anything starts, so a turn recorded here has a driver
        // the shutdown waits for.
        let admitted = self.admit()?;
        let launcher = self.agents.launcher.clone();
        let message = request.message.clone();
        let new = NewAgent {
            creator: principal,
            message: request.message,
        };
        let begun = self
            .blocking(move |store| {
                let references = env_references(store)?;
                let mut started = None;
                let written =
                    store.create_agent_keyed(&session, &new, &key, &fingerprint, |committed| {
                        let response = render(&CreateAgentBlockResponse {
                            agent: committed.record.to_wire(),
                            seq: first_seq(committed)?,
                        })?;
                        launcher.start_into(&committed.record, &references, &mut started)?;
                        Ok::<_, String>(response)
                    });
                begun(written, started)
            })
            .await?;
        self.drive_turn(begun, message, admitted)
    }

    /// Sends the message of `request` of `principal` to the Agent block
    /// `block_id` under the idempotency key `key`, starting its next turn;
    /// see "Starting a turn" in the module documentation.
    pub async fn send_agent_message(
        &self,
        block_id: &str,
        key: &IdempotencyKey,
        request: SendAgentMessageRequest,
        principal: Principal,
    ) -> Result<SendAgentMessageResponse, ErrorBody> {
        let id = parse_agent_id(block_id)?;
        check_message(&request.message)?;
        let fingerprint = fingerprint(
            "send_agent_message",
            json!({
                "block_id": id.as_str(),
                "principal": to_value(&principal)?,
                "body": to_value(&request)?,
            }),
        );
        let turn = NewAgentTurn {
            start: AgentTurnStart::Message,
            sender: principal,
            message: request.message,
        };
        self.start_turn(id, key, fingerprint, turn, |agent, seq| {
            render(&SendAgentMessageResponse { agent, seq })
        })
        .await
    }

    /// Resumes the recorded Claude Code session of the interrupted or
    /// failed Agent block `block_id` for `principal` under the idempotency
    /// key `key`, with the message of `request` or
    /// [`DEFAULT_RESUME_MESSAGE`]; see "Starting a turn" in the module
    /// documentation.
    pub async fn resume_agent(
        &self,
        block_id: &str,
        key: &IdempotencyKey,
        request: ResumeAgentBlockRequest,
        principal: Principal,
    ) -> Result<ResumeAgentBlockResponse, ErrorBody> {
        let id = parse_agent_id(block_id)?;
        let message = request
            .message
            .clone()
            .unwrap_or_else(|| DEFAULT_RESUME_MESSAGE.to_owned());
        check_message(&message)?;
        let fingerprint = fingerprint(
            "resume_agent_block",
            json!({
                "block_id": id.as_str(),
                "principal": to_value(&principal)?,
                "body": to_value(&request)?,
            }),
        );
        let turn = NewAgentTurn {
            start: AgentTurnStart::Resume,
            sender: principal,
            message,
        };
        self.start_turn(id, key, fingerprint, turn, |agent, seq| {
            render(&ResumeAgentBlockResponse { agent, seq })
        })
        .await
    }

    /// Starts the next turn `turn` of the Agent block `id` as a keyed write
    /// under `key` and `fingerprint`, whose response `respond` renders from
    /// the block and the sequence number of its `agent.turn_started`.
    async fn start_turn<R>(
        &self,
        id: BlockId,
        key: &IdempotencyKey,
        fingerprint: String,
        turn: NewAgentTurn,
        respond: impl FnOnce(noetaxis_protocol::AgentBlock, u64) -> Result<String, String>
        + Send
        + 'static,
    ) -> Result<R, ErrorBody>
    where
        R: serde::de::DeserializeOwned,
    {
        let key = key.as_str().to_owned();
        let admitted = self.admit()?;
        let launcher = self.agents.launcher.clone();
        let message = turn.message.clone();
        let begun = self
            .blocking(move |store| {
                let references = env_references(store)?;
                let mut started = None;
                let written =
                    store.start_agent_turn_keyed(&id, &turn, &key, &fingerprint, |committed| {
                        let response = respond(committed.record.to_wire(), first_seq(committed)?)?;
                        launcher.start_into(&committed.record, &references, &mut started)?;
                        Ok::<_, String>(response)
                    });
                begun(written, started)
            })
            .await?;
        self.drive_turn(begun, message, admitted)
    }

    /// Starts the driver of a turn a write began, which holds `admitted`,
    /// and answers the write's response.
    fn drive_turn<R: serde::de::DeserializeOwned>(
        &self,
        begun: Begun,
        message: String,
        admitted: Admitted,
    ) -> Result<R, ErrorBody> {
        let Applied {
            agent,
            events,
            response,
            started,
        } = match begun {
            Begun::Replayed(response) => return parse_response(&response),
            Begun::Applied(applied) => *applied,
        };
        if let Some(event) = events.last() {
            self.advanced(&event.workspace_id, event.seq);
        }
        tracing::info!(
            agent_block_id = %agent.id,
            workspace_id = %agent.workspace_id,
            resumed = agent.claude_code_session_id.is_some(),
            "agent turn started"
        );
        let Started { process, config } = started;
        let driver = Driver {
            process,
            phase: self.lifecycle.phase.subscribe(),
            recorder: Recorder {
                id: agent.id,
                session_id: agent.claude_code_session_id,
                store: Arc::clone(&self.store),
                signals: self.advanced.clone(),
            },
            message,
            _config: config,
            live: Some(self.agents.live.enter()),
            _admitted: admitted,
        };
        tokio::spawn(driver.run());
        parse_response(&response)
    }

    /// The Agent block `block_id` as it stands.
    pub async fn show_agent(&self, block_id: &str) -> Result<ShowAgentBlockResponse, ErrorBody> {
        let id = parse_agent_id(block_id)?;
        self.blocking(move |store| {
            Ok(ShowAgentBlockResponse {
                agent: store.agent(&id).map_err(store_error)?.to_wire(),
            })
        })
        .await
    }

    /// The items of the transcript of the Agent block `block_id` after the
    /// index `after`, at most `limit` of them, lowered to the protocol's
    /// most; a `limit` of 0 is refused with `invalid_request`.
    pub async fn agent_transcript(
        &self,
        block_id: &str,
        after: u64,
        limit: u64,
    ) -> Result<AgentTranscriptResponse, ErrorBody> {
        let id = parse_agent_id(block_id)?;
        if limit == 0 {
            return Err(ErrorBody::new(
                ErrorCode::InvalidRequest,
                "the limit of a transcript page is at least 1",
            ));
        }
        self.blocking(move |store| {
            let page = store
                .agent_transcript(&id, after, limit)
                .map_err(store_error)?;
            Ok(AgentTranscriptResponse {
                block_id: page.agent.id.as_str().to_owned(),
                after: page.after,
                items: page.items,
                transcript_len: page.agent.transcript_len,
            })
        })
        .await
    }

    /// Decides the permission request `request` of `principal` for a tool
    /// of the running Agent block `block_id` under the idempotency key
    /// `key`, by the approval policy of its workspace; see "Tool
    /// permissions" in the module documentation.
    pub async fn request_agent_permission(
        &self,
        block_id: &str,
        key: &IdempotencyKey,
        request: AgentPermissionRequest,
        principal: Principal,
    ) -> Result<AgentPermissionResponse, ErrorBody> {
        let id = parse_agent_id(block_id)?;
        check_permission(&request)?;
        let fingerprint = fingerprint(
            "request_agent_permission",
            json!({
                "block_id": id.as_str(),
                "principal": to_value(&principal)?,
                "body": to_value(&request)?,
            }),
        );
        let key = key.as_str().to_owned();
        let AgentPermissionRequest {
            tool_name,
            input,
            tool_use_id,
        } = request;
        let input = BoundedText::new(&input.to_string(), MAX_AGENT_TOOL_INPUT_BYTES);
        let written = self
            .blocking(move |store| {
                let agent = store.agent(&id).map_err(store_error)?;
                let policy = store
                    .approval_policy(&agent.workspace_id)
                    .map_err(store_error)?
                    .unwrap_or_default();
                let outcome = policy.decide(
                    &ActionKind::ClaudeCodeTool {
                        tool: tool_name.clone(),
                    },
                    &policy_principal(store, &principal)?,
                );
                let decision = match outcome {
                    Outcome::Allow => AgentPermissionDecision::Allow,
                    Outcome::Deny => AgentPermissionDecision::Deny,
                    Outcome::NeedsApproval => AgentPermissionDecision::NeedsApproval {
                        requester: to_value(&Attribution {
                            kind: AGENT_ATTRIBUTION.to_owned(),
                            principal,
                            workspace_id: agent.workspace_id.as_str().to_owned(),
                            session_id: agent.session_id.as_str().to_owned(),
                            client: None,
                        })?,
                        timeout_ms: policy.timeout_ms,
                    },
                };
                let permission = NewAgentPermission {
                    tool_use_id,
                    tool: tool_name,
                    input,
                    decision,
                };
                store
                    .request_agent_permission_keyed(
                        &id,
                        &permission,
                        &key,
                        &fingerprint,
                        |committed| render(&permission_response(&permission, committed)?),
                    )
                    .map_err(store_error)
            })
            .await?;
        if let KeyedWrite::Applied { committed, .. } = &written {
            let AgentPermission {
                agent, approval, ..
            } = &committed.record;
            tracing::info!(
                agent_block_id = %agent.id,
                workspace_id = %agent.workspace_id,
                approval_id = approval.as_ref().map(|approval| approval.id.as_str()),
                "agent tool permission requested"
            );
            if let Some(approval) = approval {
                self.arm(approval.id.clone(), approval.expires_at);
            }
        }
        self.answer(&written)
    }
}

/// Refuses a permission request whose tool name or tool call ID is empty.
fn check_permission(request: &AgentPermissionRequest) -> Result<(), ErrorBody> {
    for (field, value) in [
        ("tool_name", &request.tool_name),
        ("tool_use_id", &request.tool_use_id),
    ] {
        if value.is_empty() {
            return Err(ErrorBody::new(
                ErrorCode::InvalidRequest,
                format!("the {field} of a permission request is not empty"),
            ));
        }
    }
    Ok(())
}

/// The answer to the permission request `permission` that `committed`
/// recorded: `pending` with its approval, or the policy's own answer.
fn permission_response(
    permission: &NewAgentPermission,
    committed: &Committed<AgentPermission>,
) -> Result<AgentPermissionResponse, String> {
    let record = &committed.record;
    let approval = record
        .approval
        .as_ref()
        .map(protocol_approval)
        .transpose()
        .map_err(|refusal| refusal.message)?;
    let (outcome, message) = match &permission.decision {
        AgentPermissionDecision::Allow => (AgentPermissionOutcome::Allow, None),
        AgentPermissionDecision::Deny => (
            AgentPermissionOutcome::Deny,
            Some(format!(
                "the approval policy of workspace {} does not allow the tool {}",
                record.agent.workspace_id, permission.tool
            )),
        ),
        AgentPermissionDecision::NeedsApproval { .. } => (AgentPermissionOutcome::Pending, None),
    };
    Ok(AgentPermissionResponse {
        block_id: record.agent.id.as_str().to_owned(),
        tool_use_id: permission.tool_use_id.clone(),
        outcome,
        approval,
        message,
    })
}

/// The driver of one turn; see "The driver of a turn" in the module
/// documentation.
struct Driver {
    process: AgentProcess,
    /// The phase of the service, watched for its shutdown.
    phase: watch::Receiver<Phase>,
    recorder: Recorder,
    /// The turn's user message.
    message: String,
    /// Removed when the driver ends.
    _config: McpConfigFile,
    /// Counts the turn live until the driver recorded its end, or found the
    /// block running no turn anymore; dropped then, or when the driver ends.
    live: Option<LiveTurn>,
    /// Held until the turn's end is recorded, so the shutdown waits for it.
    _admitted: Admitted,
}

/// Why a driver stopped reading the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// The process closed its output.
    Ended,
    /// The process outlived its grace after the result or the end of its
    /// output.
    Lingered,
    /// The service is shutting down.
    ShuttingDown,
}

/// What recording a line did.
enum Recorded {
    /// Read on.
    Continue,
    /// The turn's result was recorded.
    Finished,
    /// The block runs no turn anymore: nothing more is recorded.
    Stopped,
}

impl Driver {
    async fn run(mut self) {
        let id = self.recorder.id.clone();
        let writer = self.process.take_stdin().map(|mut stdin| {
            let line = stream::user_message_line(&self.message);
            tokio::spawn(async move {
                // A process that ended before it read its input fails its
                // turn by its missing result.
                if stdin.write_all(line.as_bytes()).await.is_ok() {
                    let _ = stdin.shutdown().await;
                }
            })
        });
        if let Some(mut stderr) = self.process.take_stderr() {
            tokio::spawn(async move {
                let _ = async_io::copy(&mut stderr, &mut async_io::sink()).await;
            });
        }
        let mut finished = false;
        let mut recording = true;
        let mut grace: Option<Instant> = None;
        let stop = match self.process.take_stdout() {
            None => Stop::Ended,
            Some(stdout) => {
                let mut reader = LineReader::new(stdout, MAX_AGENT_LINE_BYTES);
                loop {
                    tokio::select! {
                        line = reader.next_line() => match line {
                            Ok(Some(line)) if recording => {
                                match self.recorder.record(&line).await {
                                    Recorded::Continue => {}
                                    Recorded::Finished => {
                                        finished = true;
                                        grace = Some(Instant::now() + EXIT_GRACE);
                                        drop(self.live.take());
                                    }
                                    Recorded::Stopped => {
                                        recording = false;
                                        drop(self.live.take());
                                    }
                                }
                            }
                            Ok(Some(_)) => {}
                            Ok(None) => break Stop::Ended,
                            Err(error) => {
                                tracing::warn!(agent_block_id = %id, error = %error, "cannot read the output of Claude Code");
                                break Stop::Ended;
                            }
                        },
                        () = until(grace) => break Stop::Lingered,
                        () = Lifecycle::reached(&mut self.phase, Phase::ShuttingDown) => {
                            break Stop::ShuttingDown;
                        }
                    }
                }
            }
        };
        let stop = match stop {
            Stop::Ended => {
                tokio::select! {
                    exit = self.process.wait() => {
                        if let Err(error) = exit {
                            tracing::warn!(agent_block_id = %id, error = %error, "cannot reap Claude Code");
                        }
                        Stop::Ended
                    }
                    () = time::sleep(EXIT_GRACE) => Stop::Lingered,
                    () = Lifecycle::reached(&mut self.phase, Phase::ShuttingDown) => Stop::ShuttingDown,
                }
            }
            other => other,
        };
        if stop != Stop::Ended
            && let Err(error) = self.process.kill().await
        {
            tracing::warn!(agent_block_id = %id, error = %error, "cannot reap Claude Code");
        }
        if let Some(writer) = writer {
            writer.abort();
        }
        if stop == Stop::ShuttingDown {
            self.recorder.interrupt().await;
        } else if !finished {
            self.recorder.fail().await;
        }
    }
}

/// Resolves at `deadline`, or never without one.
async fn until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

/// What a driver records of its turn in the store.
struct Recorder {
    id: BlockId,
    /// The Claude Code session ID the block has recorded.
    session_id: Option<String>,
    store: Arc<Store>,
    signals: Signals,
}

impl Recorder {
    /// Records the line `line`; see "The driver of a turn" in the module
    /// documentation.
    async fn record(&mut self, line: &Line) -> Recorded {
        let parsed = stream::parse(line);
        if let Some(session_id) = parsed.session_id
            && self.session_id.as_deref() != Some(session_id.as_str())
        {
            let recorded = session_id.clone();
            match self
                .write(move |store, id| store.record_agent_session(id, &recorded))
                .await
            {
                Ok(()) => self.session_id = Some(session_id),
                Err(Halt::NotRunning) => return Recorded::Stopped,
                Err(Halt::Failed) => {}
            }
        }
        if !parsed.entries.is_empty() {
            let entries = parsed.entries;
            if let Err(Halt::NotRunning) = self
                .write(move |store, id| store.append_agent_items(id, &entries))
                .await
            {
                return Recorded::Stopped;
            }
        }
        if let Some(result) = parsed.result {
            return match self
                .write(move |store, id| store.finish_agent_turn(id, &result))
                .await
            {
                Ok(()) => {
                    tracing::info!(agent_block_id = %self.id, state = "idle", "agent turn ended");
                    Recorded::Finished
                }
                Err(Halt::NotRunning) => Recorded::Stopped,
                Err(Halt::Failed) => Recorded::Continue,
            };
        }
        Recorded::Continue
    }

    /// Records that the turn's process ended without a result.
    async fn fail(&self) {
        if self
            .write(|store, id| store.fail_agent_turn(id))
            .await
            .is_ok()
        {
            tracing::info!(agent_block_id = %self.id, state = "failed", "agent turn ended");
        }
    }

    /// Records that the shutdown ended the turn.
    async fn interrupt(&self) {
        if self
            .write(|store, id| store.interrupt_agent(id, AgentInterruption::DaemonShutdown))
            .await
            .is_ok()
        {
            tracing::info!(agent_block_id = %self.id, state = "interrupted", "agent turn ended");
        }
    }

    /// Runs the write `write` of the block on a blocking thread and raises
    /// the advanced signal after its commit; a block that runs no turn
    /// anymore answers [`Halt::NotRunning`], and a write that failed, which
    /// is logged, [`Halt::Failed`].
    async fn write<T: Send + 'static>(
        &self,
        write: impl FnOnce(&Store, &BlockId) -> Result<Committed<T>, StoreError> + Send + 'static,
    ) -> Result<(), Halt> {
        let store = Arc::clone(&self.store);
        let id = self.id.clone();
        let written = task::spawn_blocking(move || write(&store, &id)).await;
        match written {
            Ok(Ok(committed)) => {
                if let Some(event) = committed.event {
                    self.signals.raise(&event.workspace_id, event.seq);
                }
                Ok(())
            }
            Ok(Err(StoreError::AgentNotRunning { .. })) => {
                tracing::debug!(agent_block_id = %self.id, "the Agent block runs no turn anymore");
                Err(Halt::NotRunning)
            }
            Ok(Err(error)) => {
                tracing::warn!(agent_block_id = %self.id, error = %error, "cannot record the turn of the Agent block");
                Err(Halt::Failed)
            }
            Err(error) => {
                tracing::warn!(agent_block_id = %self.id, error = %error, "an Agent block task failed");
                Err(Halt::Failed)
            }
        }
    }
}

/// Why a write of a turn did not commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Halt {
    /// The block runs no turn anymore.
    NotRunning,
    /// The write failed.
    Failed,
}

/// Refuses a message [`is_valid_agent_message`] does not take.
fn check_message(message: &str) -> Result<(), ErrorBody> {
    if is_valid_agent_message(message) {
        Ok(())
    } else {
        Err(ErrorBody::new(
            ErrorCode::InvalidRequest,
            format!(
                "a message is not blank and is at most {MAX_AGENT_MESSAGE_BYTES} bytes, not {}",
                message.len()
            ),
        ))
    }
}

/// The sequence number of the first event of a write that records some.
fn first_seq<T>(committed: &Committed<T>) -> Result<u64, String> {
    committed
        .events
        .first()
        .map(|event| event.seq)
        .ok_or_else(|| "the write recorded no event".to_owned())
}

/// The refusal of a turn whose process could not be started.
fn spawn_failed(error: &process::SpawnError) -> ErrorBody {
    ErrorBody::new(ErrorCode::AgentSpawnFailed, error.to_string())
}

/// The Agent block ID `text`; a text that is not a block ID names no Agent
/// block.
fn parse_agent_id(text: &str) -> Result<BlockId, ErrorBody> {
    BlockId::parse(text).map_err(|_| {
        ErrorBody::new(
            ErrorCode::UnknownAgentBlock,
            format!("no Agent block has the ID {text}"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_checked_and_ids_that_name_no_block_are_unknown_agent_blocks() {
        assert!(check_message("hi").is_ok());
        for message in [
            String::new(),
            " \n".to_owned(),
            "m".repeat(MAX_AGENT_MESSAGE_BYTES + 1),
        ] {
            assert_eq!(
                check_message(&message).unwrap_err().code,
                ErrorCode::InvalidRequest
            );
        }
        for text in ["ses_nope", "blk_", "nope"] {
            assert_eq!(
                parse_agent_id(text).unwrap_err().code,
                ErrorCode::UnknownAgentBlock
            );
        }
        let error = spawn_failed(&process::SpawnError::NotFound {
            name: "claude".to_owned(),
        });
        assert_eq!(error.code, ErrorCode::AgentSpawnFailed);
        assert!(
            error.message.starts_with("cannot start Claude Code"),
            "{}",
            error.message
        );
    }
}
