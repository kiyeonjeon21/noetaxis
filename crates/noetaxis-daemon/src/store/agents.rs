//! The store's writes and reads of Agent blocks, the records of Claude Code
//! sessions the daemon runs headless, and of their transcripts.
//!
//! An Agent block's ID is the `blk_` ID of its block, minted into the
//! `minted_ids` ledger with the kind `blk`, and its block lives in the
//! `agents` table, not in `blocks` (see migration 10).
//! [`Store::snapshot`] lists each Agent block's block with the workspace's
//! other blocks, as a block of type
//! [`BlockType::Agent`](super::BlockType::Agent) with an empty
//! configuration and the Agent block's state as its lifecycle
//! ([`Agent::block`]).
//! [`Store::block`], [`Store::update_block_config`] and
//! [`Store::set_block_state`] read and change SQL and Table blocks only, and
//! [`Store::create_block`] refuses an Agent configuration with
//! [`StoreError::InvalidAgent`].
//!
//! The transcript entries, the turn results and the principals this module
//! records are the protocol's own types, kept as their JSON on the wire.
//!
//! # States
//!
//! An Agent block is created [`AgentState::Running`]: a turn runs.
//!
//! | From          | Allowed next states                | Write                                  |
//! |---------------|------------------------------------|----------------------------------------|
//! | (new)         | `running`                          | [`Store::create_agent_keyed`]          |
//! | `running`     | `idle`                             | [`Store::finish_agent_turn`]           |
//! | `running`     | `failed`                           | [`Store::fail_agent_turn`]             |
//! | `running`     | `interrupted`                      | [`Store::interrupt_agent`]             |
//! | `idle`        | `running`, by a message            | [`Store::start_agent_turn_keyed`]      |
//! | `failed`      | `running`, by a message or resume  | [`Store::start_agent_turn_keyed`]      |
//! | `interrupted` | `running`, by a message or resume  | [`Store::start_agent_turn_keyed`]      |
//!
//! A turn that ends with Claude Code's result, a success or an error, ends
//! `idle` with the reason `turn_completed`; one whose process ended without
//! a result ends `failed` with `process_failed`; a stop of the daemon ends
//! it `interrupted` with `daemon_shutdown` or `daemon_restart`.
//! Ending a turn of a block that runs none is refused with
//! [`StoreError::AgentNotRunning`], so of two causes that race to end a turn
//! exactly one is recorded.
//! Starting a turn of a running block is refused with
//! [`StoreError::AgentBusy`], and resuming an `idle` block, or one without a
//! recorded Claude Code session ID, with [`StoreError::AgentNotResumable`].
//! A refused write changes nothing.
//!
//! # Transcripts
//!
//! A transcript is append-only: each item has the next index of its block,
//! from 1 with no gap, and is never changed or deleted; the block's
//! `transcript_len` is the index of its last item.
//! Every text of an entry must fit the protocol's cap for it, and a tool's
//! name, a tool call's ID and a Claude Code session ID must be 1 to
//! [`MAX_AGENT_NAME_BYTES`] bytes; an entry of a kind the protocol does not
//! know, with an unknown principal, outcome or reason, or whose JSON text is
//! larger than [`MAX_AGENT_ENTRY_BYTES`], is refused with
//! [`StoreError::InvalidAgent`] and records nothing.
//! Each item keeps whether a text of its entry was cut to its cap.
//!
//! Which entry kinds each write appends:
//!
//! - `user_message`, with the turn it starts, by [`Store::create_agent_keyed`]
//!   and [`Store::start_agent_turn_keyed`];
//! - `turn_result`, with the end of its turn, by [`Store::finish_agent_turn`];
//! - `permission_request`, and for a tool the policy decided by itself its
//!   `permission_outcome`, by [`Store::request_agent_permission_keyed`];
//! - the `permission_outcome` of a settled approval by
//!   [`Store::record_agent_permission_outcome`];
//! - every other kind Claude Code's output makes, `assistant_message`,
//!   `tool_call`, `tool_result`, `progress` and `invalid_line`, by
//!   [`Store::append_agent_items`], which refuses the four kinds above.
//!
//! Claude Code's output and its session ID are recorded only while a turn
//! runs: [`Store::append_agent_items`], [`Store::record_agent_session`] and
//! [`Store::request_agent_permission_keyed`] refuse a block that runs none
//! with [`StoreError::AgentNotRunning`], so nothing of an interrupted turn's
//! process lands in its transcript afterwards.
//! A permission's outcome is recorded in every state, since its approval
//! can settle after the turn ended.
//!
//! # Writes
//!
//! Each write is one `BEGIN IMMEDIATE` transaction that records one event
//! per change of the workspace of the block, with consecutive sequence
//! numbers:
//!
//! - [`Store::create_agent_keyed`] records the block `running` in an open
//!   session, at version 1, with its block's `block.created` event (the
//!   `block_type` `agent`, the `lifecycle` `running` and the `version` 1),
//!   and its first user message, sent by its creator, with its
//!   `agent.item_appended`; it is a keyed write, so a retry of the key
//!   records nothing again and returns the stored response.
//! - [`Store::start_agent_turn_keyed`] moves the block to `running` with its
//!   `agent.turn_started` event and appends the user message with its
//!   `agent.item_appended`, as a keyed write.
//! - [`Store::append_agent_items`] appends each item with its own
//!   `agent.item_appended`.
//! - [`Store::record_agent_session`] records the Claude Code session ID with
//!   one `agent.session_recorded`; the ID the block has records nothing.
//! - [`Store::finish_agent_turn`] appends the `turn_result` item with its
//!   `agent.item_appended`, keeps the result as the block's last turn and
//!   moves the block to `idle` with its `agent.turn_ended`.
//! - [`Store::fail_agent_turn`] moves the block to `failed` with its
//!   `agent.turn_ended`, whose result is null; the last turn stays the one
//!   that ended with a result.
//! - [`Store::interrupt_agent`] moves the block to `interrupted` with its
//!   `agent.interrupted`, and [`Store::interrupt_running_agents`], for the
//!   daemon's start, interrupts every block still `running` with the reason
//!   `daemon_restart`, each in its own transaction with its one event; a
//!   block that left `running` meanwhile is left as it is, a second call
//!   finds none, and nothing is started again.
//! - [`Store::request_agent_permission_keyed`] records a permission request
//!   of a running block, as a keyed write: a tool the policy allowed or
//!   denied by itself appends the `permission_request` and its
//!   `permission_outcome`, both without an approval, with an
//!   `agent.item_appended` each; a tool that needs an approval requests a
//!   pending approval of the action `claude_code_tool`, which belongs to the
//!   block, with its `approval.requested`, and appends the
//!   `permission_request` that names it with its `agent.item_appended`.
//! - [`Store::record_agent_permission_outcome`] appends the
//!   `permission_outcome` of a settled approval of a Claude Code tool, with
//!   its decider, with its `agent.item_appended`; an approval still pending,
//!   or whose outcome the transcript holds, records nothing, so the outcome
//!   is recorded once.
//!
//! Every move of the state advances the block's version by one; an item and
//! a session ID change neither the state nor the version, and every change
//! sets `updated_at`.
//! The payload of `agent.item_appended` is `{"item": ...}`, the item on the
//! wire; of `agent.session_recorded` the `claude_code_session_id`; of
//! `agent.turn_started` the state it left as `from`, its `state` and its
//! block's `block_lifecycle` and `block_version` after the transaction; of
//! `agent.turn_ended` the same with the `state_reason` and the turn's
//! `result` or null; and of `agent.interrupted` the same as
//! `agent.turn_ended` without the `result`.
//! No payload holds a credential or an environment value: only what the
//! clients sent and what Claude Code wrote, each under its cap.
//!
//! # Reads
//!
//! [`Store::agent`] reads one Agent block by its ID, [`Store::agents`]
//! every Agent block of a workspace in the order they were created, and
//! [`Store::agent_transcript`] a page of a transcript, the items after an
//! index in order, at most [`MAX_TRANSCRIPT_PAGE_ITEMS`] of them, with the
//! block as it stood in the same read transaction.
//! An ID that names no Agent block is refused with
//! [`StoreError::UnknownAgent`].

use std::fmt;
use std::path::Path;

use noetaxis_protocol::{
    AgentPermissionOutcome, AgentTranscriptEntry, AgentTranscriptItem, AgentTurnResult,
    BoundedText, MAX_AGENT_EXCERPT_BYTES, MAX_AGENT_MESSAGE_BYTES, MAX_AGENT_TOOL_INPUT_BYTES,
    MAX_AGENT_TOOL_RESULT_BYTES, MAX_TRANSCRIPT_PAGE_ITEMS, Principal, is_valid_agent_message,
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Value, json};

use super::approvals::{
    Approval, ApprovalState, NewApproval, insert_pending_approval, read_approval,
};
use super::{
    Block, BlockConfig, BlockLifecycle, Committed, Event, EventKind, KeyedWrite, Store, StoreError,
    at, corrupt, mint, query_rows, record_block_created, record_event, require_open_session,
    require_session, require_workspace, stored_count, stored_id, stored_name, unix_millis,
};
use crate::id::{ApprovalId, BlockId, DeviceId, IdKind, SessionId, WorkspaceId};

/// The most bytes of a tool's name, a tool call's ID or a Claude Code
/// session ID the store records.
pub const MAX_AGENT_NAME_BYTES: usize = 1024;

/// The most bytes of the JSON text of one transcript entry, which every
/// entry whose texts fit their caps stays below.
pub const MAX_AGENT_ENTRY_BYTES: usize = 1_048_576;

/// The approval action kind of a Claude Code tool permission.
const CLAUDE_CODE_TOOL: &str = "claude_code_tool";

/// Where an Agent block stands; its block's lifecycle has the same name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgentState {
    /// A turn runs.
    Running,
    /// The last turn ended with Claude Code's result.
    Idle,
    /// The last turn's process ended without a result.
    Failed,
    /// A stop of the daemon ended the turn.
    Interrupted,
}

impl AgentState {
    /// Every state, in declaration order.
    pub const ALL: [Self; 4] = [Self::Running, Self::Idle, Self::Failed, Self::Interrupted];

    /// The state as the store writes it, which is also its name on the
    /// wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Idle => "idle",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
        }
    }

    /// The state the store wrote as `text`.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.as_str() == text)
    }

    /// The lifecycle state of the Agent block's block in this state.
    pub fn block_lifecycle(self) -> BlockLifecycle {
        match self {
            Self::Running => BlockLifecycle::Running,
            Self::Idle => BlockLifecycle::Idle,
            Self::Failed => BlockLifecycle::Failed,
            Self::Interrupted => BlockLifecycle::Interrupted,
        }
    }
}

impl fmt::Display for AgentState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why an Agent block left `running`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgentStateReason {
    /// The turn ended with Claude Code's result; the block is `idle`.
    TurnCompleted,
    /// The turn's process ended without a result; the block is `failed`.
    ProcessFailed,
    /// A graceful stop of the daemon ended the turn; the block is
    /// `interrupted`.
    DaemonShutdown,
    /// The daemon found the block still `running` when it started; the
    /// block is `interrupted`.
    DaemonRestart,
}

impl AgentStateReason {
    /// Every reason, in declaration order.
    pub const ALL: [Self; 4] = [
        Self::TurnCompleted,
        Self::ProcessFailed,
        Self::DaemonShutdown,
        Self::DaemonRestart,
    ];

    /// The reason as the store writes it, which is also its name on the
    /// wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TurnCompleted => "turn_completed",
            Self::ProcessFailed => "process_failed",
            Self::DaemonShutdown => "daemon_shutdown",
            Self::DaemonRestart => "daemon_restart",
        }
    }

    /// The reason the store wrote as `text`.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|reason| reason.as_str() == text)
    }
}

impl fmt::Display for AgentStateReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How a stop of the daemon ended an Agent block's turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgentInterruption {
    /// A graceful stop ended the turn's process.
    DaemonShutdown,
    /// The daemon started and found the block still `running`, after a stop
    /// that could not record it.
    DaemonRestart,
}

impl AgentInterruption {
    /// The reason it records.
    pub fn reason(self) -> AgentStateReason {
        match self {
            Self::DaemonShutdown => AgentStateReason::DaemonShutdown,
            Self::DaemonRestart => AgentStateReason::DaemonRestart,
        }
    }
}

/// What starts an Agent block's next turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgentTurnStart {
    /// A message, which an `idle`, `failed` or `interrupted` block takes.
    Message,
    /// A resume of the recorded Claude Code session, which only a `failed`
    /// or `interrupted` block with a recorded session ID takes.
    Resume,
}

/// The next turn of an Agent block to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAgentTurn {
    /// What starts it.
    pub start: AgentTurnStart,
    /// The principal that sends its user message.
    pub sender: Principal,
    /// The user message it starts with, as
    /// [`is_valid_agent_message`](noetaxis_protocol::is_valid_agent_message)
    /// takes it.
    pub message: String,
}

/// An Agent block to record, as its first turn starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAgent {
    /// The principal that creates it and sends its first message.
    pub creator: Principal,
    /// The first user message, as
    /// [`is_valid_agent_message`](noetaxis_protocol::is_valid_agent_message)
    /// takes it.
    pub message: String,
}

/// An Agent block's record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    /// Its ID, its block's, minted when it was created and never changed.
    pub id: BlockId,
    /// The workspace it belongs to.
    pub workspace_id: WorkspaceId,
    /// The session it was created in.
    pub session_id: SessionId,
    /// The principal that created it.
    pub creator: Principal,
    /// Where it stands.
    pub state: AgentState,
    /// Why it left `running`; `None` while it runs.
    pub state_reason: Option<AgentStateReason>,
    /// The Claude Code session ID recorded from Claude Code's output, if one
    /// was.
    pub claude_code_session_id: Option<String>,
    /// The result of its last turn that ended with one, if one did.
    pub last_turn: Option<AgentTurnResult>,
    /// How many items its transcript holds: the index of the last one.
    pub transcript_len: u64,
    /// Its block's version: 1 at creation, one more when its state changes.
    pub version: u64,
    /// When it was created, in Unix milliseconds.
    pub created_at: i64,
    /// When its record last changed, in Unix milliseconds.
    pub updated_at: i64,
}

impl Agent {
    /// Its block, of type [`BlockType::Agent`](super::BlockType::Agent),
    /// whose lifecycle is the Agent block's state.
    pub fn block(&self) -> Block {
        Block {
            id: self.id.clone(),
            workspace_id: self.workspace_id.clone(),
            session_id: self.session_id.clone(),
            config: BlockConfig::Agent,
            lifecycle: self.state.block_lifecycle(),
            version: self.version,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }

    /// The Agent block in its form on the wire.
    pub fn to_wire(&self) -> noetaxis_protocol::AgentBlock {
        noetaxis_protocol::AgentBlock {
            id: self.id.as_str().to_owned(),
            workspace_id: self.workspace_id.as_str().to_owned(),
            session_id: self.session_id.as_str().to_owned(),
            state: noetaxis_protocol::AgentState::parse(self.state.as_str()),
            state_reason: self
                .state_reason
                .map(|reason| noetaxis_protocol::AgentStateReason::parse(reason.as_str())),
            claude_code_session_id: self.claude_code_session_id.clone(),
            last_turn: self.last_turn.clone(),
            transcript_len: self.transcript_len,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

/// What a write that appended transcript items committed: the Agent block
/// after the write and the items, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentItems {
    /// The Agent block after the write.
    pub agent: Agent,
    /// The items the write appended, in order.
    pub items: Vec<AgentTranscriptItem>,
}

/// How the daemon's policy decided a Claude Code permission request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentPermissionDecision {
    /// The policy allows the tool without an approval.
    Allow,
    /// The policy denies the tool without an approval.
    Deny,
    /// A person decides, through an approval.
    NeedsApproval {
        /// Who asks, the JSON object of an attribution.
        requester: Value,
        /// How long the approval waits for a decision, in milliseconds, at
        /// least 1.
        timeout_ms: u64,
    },
}

/// A permission request of a running Agent block to record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAgentPermission {
    /// The ID of the tool call it asks for.
    pub tool_use_id: String,
    /// The tool's name.
    pub tool: String,
    /// The tool's input as JSON text, bounded by
    /// [`MAX_AGENT_TOOL_INPUT_BYTES`].
    pub input: BoundedText,
    /// How the policy decided it.
    pub decision: AgentPermissionDecision,
}

/// What recording a permission request committed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPermission {
    /// The Agent block after the write.
    pub agent: Agent,
    /// The pending approval it requested, when the tool needs one.
    pub approval: Option<Approval>,
    /// The items it appended: the `permission_request`, and the
    /// `permission_outcome` of a tool the policy decided by itself.
    pub items: Vec<AgentTranscriptItem>,
}

/// A page of an Agent block's transcript, read in one read transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentTranscriptPage {
    /// The Agent block as it stood; its `transcript_len` is the length of
    /// the transcript the page was read from.
    pub agent: Agent,
    /// The index the page starts after.
    pub after: u64,
    /// The items whose index is greater than `after`, in order.
    pub items: Vec<AgentTranscriptItem>,
}

impl Store {
    /// Records the Agent block `new`, whose first turn the caller starts,
    /// `running` in the open session `session_id`, with its block's
    /// [`EventKind::BlockCreated`] and its first message's
    /// [`EventKind::AgentItemAppended`], as a keyed write under `key` for
    /// the request `fingerprint`, storing the response `render` makes of
    /// what it committed; see "Writes" in the module documentation.
    pub fn create_agent_keyed<E: fmt::Display>(
        &self,
        session_id: &SessionId,
        new: &NewAgent,
        key: &str,
        fingerprint: &str,
        render: impl FnOnce(&Committed<Agent>) -> Result<String, E>,
    ) -> Result<KeyedWrite<Agent>, StoreError> {
        check_message(&new.message)?;
        check_principal(&new.creator)?;
        self.write_keyed(
            key,
            fingerprint,
            |transaction, path| {
                let workspace_id = require_session(transaction, path, session_id)?.workspace_id;
                require_open_session(transaction, path, &workspace_id, session_id)?;
                let now = unix_millis();
                let mut agent = insert_agent(
                    transaction,
                    path,
                    &workspace_id,
                    session_id,
                    &new.creator,
                    now,
                )?;
                let created = record_block_created(transaction, path, &agent.block(), None)?;
                let (_, appended) = append_item(
                    transaction,
                    path,
                    &mut agent,
                    &user_message(&new.creator, &new.message),
                    now,
                )?;
                Ok(Committed::many(agent, vec![created, appended]))
            },
            |agent| &agent.workspace_id,
            render,
        )
    }

    /// Starts the next turn `turn` of the Agent block `id`, with the user
    /// message its sender sent: the block moves to
    /// `running` with its [`EventKind::AgentTurnStarted`] and the message is
    /// appended with its [`EventKind::AgentItemAppended`], as a keyed write
    /// under `key` for the request `fingerprint`, storing the response
    /// `render` makes of what it committed.
    ///
    /// A running block is refused with [`StoreError::AgentBusy`], and a
    /// resume of an `idle` block or of one without a recorded Claude Code
    /// session ID with [`StoreError::AgentNotResumable`].
    pub fn start_agent_turn_keyed<E: fmt::Display>(
        &self,
        id: &BlockId,
        turn: &NewAgentTurn,
        key: &str,
        fingerprint: &str,
        render: impl FnOnce(&Committed<Agent>) -> Result<String, E>,
    ) -> Result<KeyedWrite<Agent>, StoreError> {
        check_message(&turn.message)?;
        check_principal(&turn.sender)?;
        self.write_keyed(
            key,
            fingerprint,
            |transaction, path| {
                let mut agent = require_agent(transaction, path, id)?;
                if agent.state == AgentState::Running {
                    return Err(StoreError::AgentBusy { id: id.clone() });
                }
                if turn.start == AgentTurnStart::Resume
                    && (agent.state == AgentState::Idle || agent.claude_code_session_id.is_none())
                {
                    return Err(StoreError::AgentNotResumable {
                        id: id.clone(),
                        state: agent.state,
                        has_session: agent.claude_code_session_id.is_some(),
                    });
                }
                let now = unix_millis();
                let from = move_agent(
                    transaction,
                    path,
                    &mut agent,
                    AgentState::Running,
                    None,
                    now,
                )?;
                let started = record_event(
                    transaction,
                    path,
                    &agent.workspace_id,
                    EventKind::AgentTurnStarted,
                    id.as_str(),
                    json!({
                        "from": from.as_str(),
                        "state": agent.state.as_str(),
                        "block_lifecycle": agent.state.block_lifecycle().as_str(),
                        "block_version": agent.version,
                    }),
                    now,
                )?;
                let (_, appended) = append_item(
                    transaction,
                    path,
                    &mut agent,
                    &user_message(&turn.sender, &turn.message),
                    now,
                )?;
                Ok(Committed::many(agent, vec![started, appended]))
            },
            |agent| &agent.workspace_id,
            render,
        )
    }

    /// Appends `entries`, items of Claude Code's output, to the transcript
    /// of the running Agent block `id`, each with its
    /// [`EventKind::AgentItemAppended`]; no entry records nothing.
    ///
    /// A block that runs no turn is refused with
    /// [`StoreError::AgentNotRunning`], and a user message, a turn result,
    /// a permission request or outcome, which other writes record, or an
    /// entry the store does not record, with [`StoreError::InvalidAgent`];
    /// see "Transcripts" in the module documentation.
    pub fn append_agent_items(
        &self,
        id: &BlockId,
        entries: &[AgentTranscriptEntry],
    ) -> Result<Committed<AgentItems>, StoreError> {
        for entry in entries {
            if !matches!(
                entry,
                AgentTranscriptEntry::AssistantMessage { .. }
                    | AgentTranscriptEntry::ToolCall { .. }
                    | AgentTranscriptEntry::ToolResult { .. }
                    | AgentTranscriptEntry::Progress { .. }
                    | AgentTranscriptEntry::InvalidLine { .. }
            ) {
                return Err(invalid(format!(
                    "a {} item is not appended as an item of Claude Code's output",
                    entry_kind(entry)
                )));
            }
            check_entry(entry)?;
        }
        self.write(|transaction, path| {
            let mut agent = require_running_agent(transaction, path, id)?;
            let now = unix_millis();
            let mut items = Vec::with_capacity(entries.len());
            let mut events = Vec::with_capacity(entries.len());
            for entry in entries {
                let (item, event) = append_item(transaction, path, &mut agent, entry, now)?;
                items.push(item);
                events.push(event);
            }
            Ok(Committed::many(AgentItems { agent, items }, events))
        })
    }

    /// Records `claude_code_session_id`, the session ID Claude Code reported,
    /// for the running Agent block `id`, with its one
    /// [`EventKind::AgentSessionRecorded`]; the ID the block has records
    /// nothing.
    ///
    /// An ID that is empty or longer than [`MAX_AGENT_NAME_BYTES`] is
    /// refused with [`StoreError::InvalidAgent`], and a block that runs no
    /// turn with [`StoreError::AgentNotRunning`].
    pub fn record_agent_session(
        &self,
        id: &BlockId,
        claude_code_session_id: &str,
    ) -> Result<Committed<Agent>, StoreError> {
        check_name(claude_code_session_id, "a Claude Code session ID")?;
        self.write(|transaction, path| {
            let mut agent = require_running_agent(transaction, path, id)?;
            if agent.claude_code_session_id.as_deref() == Some(claude_code_session_id) {
                return Ok(Committed::unchanged(agent));
            }
            let now = unix_millis();
            agent.claude_code_session_id = Some(claude_code_session_id.to_owned());
            agent.updated_at = now;
            update_agent(transaction, path, &agent)?;
            let event = record_event(
                transaction,
                path,
                &agent.workspace_id,
                EventKind::AgentSessionRecorded,
                id.as_str(),
                json!({ "claude_code_session_id": claude_code_session_id }),
                now,
            )?;
            Ok(Committed::one(agent, event))
        })
    }

    /// Ends the running turn of the Agent block `id` with Claude Code's
    /// `result`: the `turn_result` item is appended with its
    /// [`EventKind::AgentItemAppended`], the result becomes the block's last
    /// turn and the block moves to `idle` with its
    /// [`EventKind::AgentTurnEnded`].
    ///
    /// A block that runs no turn is refused with
    /// [`StoreError::AgentNotRunning`], and a result the store does not
    /// record with [`StoreError::InvalidAgent`].
    pub fn finish_agent_turn(
        &self,
        id: &BlockId,
        result: &AgentTurnResult,
    ) -> Result<Committed<Agent>, StoreError> {
        let entry = AgentTranscriptEntry::TurnResult(result.clone());
        check_entry(&entry)?;
        self.write(|transaction, path| {
            let mut agent = require_running_agent(transaction, path, id)?;
            let now = unix_millis();
            let (_, appended) = append_item(transaction, path, &mut agent, &entry, now)?;
            agent.last_turn = Some(result.clone());
            let ended = end_turn(
                transaction,
                path,
                &mut agent,
                AgentState::Idle,
                AgentStateReason::TurnCompleted,
                now,
            )?;
            Ok(Committed::many(agent, vec![appended, ended]))
        })
    }

    /// Ends the running turn of the Agent block `id` without a result: the
    /// block moves to `failed` with its [`EventKind::AgentTurnEnded`], whose
    /// result is null.
    ///
    /// A block that runs no turn is refused with
    /// [`StoreError::AgentNotRunning`].
    pub fn fail_agent_turn(&self, id: &BlockId) -> Result<Committed<Agent>, StoreError> {
        self.write(|transaction, path| {
            let mut agent = require_running_agent(transaction, path, id)?;
            let ended = end_turn(
                transaction,
                path,
                &mut agent,
                AgentState::Failed,
                AgentStateReason::ProcessFailed,
                unix_millis(),
            )?;
            Ok(Committed::one(agent, ended))
        })
    }

    /// Records that a stop of the daemon ended the running turn of the
    /// Agent block `id`, as `interruption` tells: the block moves to
    /// `interrupted` with its one [`EventKind::AgentInterrupted`].
    ///
    /// A block that runs no turn is refused with
    /// [`StoreError::AgentNotRunning`], so a turn is interrupted at most
    /// once.
    pub fn interrupt_agent(
        &self,
        id: &BlockId,
        interruption: AgentInterruption,
    ) -> Result<Committed<Agent>, StoreError> {
        self.write(|transaction, path| {
            let mut agent = require_running_agent(transaction, path, id)?;
            let now = unix_millis();
            let reason = interruption.reason();
            let from = move_agent(
                transaction,
                path,
                &mut agent,
                AgentState::Interrupted,
                Some(reason),
                now,
            )?;
            let event = record_event(
                transaction,
                path,
                &agent.workspace_id,
                EventKind::AgentInterrupted,
                id.as_str(),
                json!({
                    "from": from.as_str(),
                    "state": agent.state.as_str(),
                    "state_reason": reason.as_str(),
                    "block_lifecycle": agent.state.block_lifecycle().as_str(),
                    "block_version": agent.version,
                }),
                now,
            )?;
            Ok(Committed::one(agent, event))
        })
    }

    /// Interrupts every Agent block still `running`, in every workspace,
    /// with [`AgentInterruption::DaemonRestart`], each in its own
    /// transaction with its one [`EventKind::AgentInterrupted`], and returns
    /// what each move committed, in the order the blocks were created.
    ///
    /// A block that left `running` meanwhile is left as it is, and a second
    /// call finds no block to interrupt and changes nothing.
    /// Nothing is started again.
    pub fn interrupt_running_agents(&self) -> Result<Vec<Committed<Agent>>, StoreError> {
        let running = self.read(|connection, path| {
            query_rows(
                connection,
                path,
                "read the running Agent blocks",
                "SELECT id FROM agents WHERE state = 'running' ORDER BY created_at, rowid",
                [],
                |row| row.get::<_, String>(0),
                |path, id| stored_id::<BlockId>(path, &id),
            )
        })?;
        let mut interrupted = Vec::with_capacity(running.len());
        for id in running {
            match self.interrupt_agent(&id, AgentInterruption::DaemonRestart) {
                Ok(committed) => interrupted.push(committed),
                Err(StoreError::AgentNotRunning { .. }) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(interrupted)
    }

    /// Records the permission request `permission` of the running Agent
    /// block `id` as its decision tells, as a keyed write under `key` for
    /// the request `fingerprint`, storing the response `render` makes of
    /// what it committed; see "Writes" in the module documentation.
    ///
    /// A block that runs no turn is refused with
    /// [`StoreError::AgentNotRunning`], and a request the store does not
    /// record, an approval timeout of 0 included, with
    /// [`StoreError::InvalidAgent`].
    pub fn request_agent_permission_keyed<E: fmt::Display>(
        &self,
        id: &BlockId,
        permission: &NewAgentPermission,
        key: &str,
        fingerprint: &str,
        render: impl FnOnce(&Committed<AgentPermission>) -> Result<String, E>,
    ) -> Result<KeyedWrite<AgentPermission>, StoreError> {
        check_entry(&permission_request(permission, None))?;
        if let AgentPermissionDecision::NeedsApproval { timeout_ms: 0, .. } = permission.decision {
            return Err(invalid(
                "an approval waits at least 1 millisecond".to_owned(),
            ));
        }
        self.write_keyed(
            key,
            fingerprint,
            |transaction, path| {
                let mut agent = require_running_agent(transaction, path, id)?;
                let now = unix_millis();
                let mut items = Vec::with_capacity(2);
                let mut events = Vec::with_capacity(2);
                let mut approval = None;
                let outcome = match &permission.decision {
                    AgentPermissionDecision::Allow => Some(AgentPermissionOutcome::Allow),
                    AgentPermissionDecision::Deny => Some(AgentPermissionOutcome::Deny),
                    AgentPermissionDecision::NeedsApproval {
                        requester,
                        timeout_ms,
                    } => {
                        let requested = insert_pending_approval(
                            transaction,
                            path,
                            &agent.workspace_id,
                            &agent.session_id,
                            &NewApproval {
                                requester: requester.clone(),
                                block_id: Some(id.clone()),
                                action: json!({
                                    "kind": CLAUDE_CODE_TOOL,
                                    "tool": permission.tool,
                                    "input": permission.input,
                                    "block_id": id.as_str(),
                                }),
                                timeout_ms: *timeout_ms,
                            },
                        )?;
                        events.extend(requested.events);
                        approval = Some(requested.record);
                        None
                    }
                };
                let approval_id = approval.as_ref().map(|approval| approval.id.as_str());
                let (item, event) = append_item(
                    transaction,
                    path,
                    &mut agent,
                    &permission_request(permission, approval_id),
                    now,
                )?;
                items.push(item);
                events.push(event);
                if let Some(outcome) = outcome {
                    let (item, event) = append_item(
                        transaction,
                        path,
                        &mut agent,
                        &AgentTranscriptEntry::PermissionOutcome {
                            tool_use_id: permission.tool_use_id.clone(),
                            outcome,
                            approval_id: None,
                            decided_by: None,
                        },
                        now,
                    )?;
                    items.push(item);
                    events.push(event);
                }
                Ok(Committed::many(
                    AgentPermission {
                        agent,
                        approval,
                        items,
                    },
                    events,
                ))
            },
            |permission| &permission.agent.workspace_id,
            render,
        )
    }

    /// Appends the `permission_outcome` of the settled approval `id` of a
    /// Claude Code tool to its Agent block's transcript, `allow` when it was
    /// approved and `deny` when it was denied, with its decider, with its
    /// [`EventKind::AgentItemAppended`]; see "Writes" in the module
    /// documentation.
    ///
    /// An approval still pending, or whose outcome the transcript holds,
    /// records nothing.
    /// An unknown approval is refused with [`StoreError::UnknownApproval`],
    /// and one that is not a Claude Code tool permission of a request the
    /// transcript holds with [`StoreError::InvalidAgent`].
    pub fn record_agent_permission_outcome(
        &self,
        id: &ApprovalId,
    ) -> Result<Committed<AgentItems>, StoreError> {
        self.write(|transaction, path| {
            let approval = read_approval(transaction, path, id)?
                .ok_or_else(|| StoreError::UnknownApproval { id: id.clone() })?;
            let block_id = match (&approval.block_id, approval.action_kind.as_str()) {
                (Some(block_id), CLAUDE_CODE_TOOL) => block_id.clone(),
                _ => {
                    return Err(invalid(format!(
                        "approval {id} is not the approval of a Claude Code tool permission"
                    )));
                }
            };
            let mut agent = require_agent(transaction, path, &block_id)?;
            let outcome = match approval.state {
                ApprovalState::Pending => {
                    return Ok(Committed::unchanged(AgentItems {
                        agent,
                        items: Vec::new(),
                    }));
                }
                ApprovalState::Approved => AgentPermissionOutcome::Allow,
                ApprovalState::Denied => AgentPermissionOutcome::Deny,
            };
            let tool_use_id: Option<String> = transaction
                .query_row(
                    "SELECT json_extract(entry, '$.tool_use_id') FROM agent_transcript_items \
                     WHERE block_id = ?1 AND kind = 'permission_request' \
                     AND json_extract(entry, '$.approval_id') = ?2 \
                     ORDER BY item_index LIMIT 1",
                    params![block_id.as_str(), id.as_str()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(at(path, "read the permission request of the approval"))?;
            let Some(tool_use_id) = tool_use_id else {
                return Err(invalid(format!(
                    "no permission request of Agent block {block_id} names approval {id}"
                )));
            };
            let recorded: bool = transaction
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM agent_transcript_items \
                     WHERE block_id = ?1 AND kind = 'permission_outcome' \
                     AND json_extract(entry, '$.approval_id') = ?2)",
                    params![block_id.as_str(), id.as_str()],
                    |row| row.get(0),
                )
                .map_err(at(path, "read the permission outcome of the approval"))?;
            if recorded {
                return Ok(Committed::unchanged(AgentItems {
                    agent,
                    items: Vec::new(),
                }));
            }
            let decided_by = approval
                .decided_by
                .as_ref()
                .map(|decider| serde_json::from_value(decider.to_value()))
                .transpose()
                .map_err(|error| {
                    corrupt(
                        path,
                        format!("the decider of approval {id} is not of its shape: {error}"),
                    )
                })?;
            let (item, event) = append_item(
                transaction,
                path,
                &mut agent,
                &AgentTranscriptEntry::PermissionOutcome {
                    tool_use_id,
                    outcome,
                    approval_id: Some(id.as_str().to_owned()),
                    decided_by,
                },
                unix_millis(),
            )?;
            Ok(Committed::one(
                AgentItems {
                    agent,
                    items: vec![item],
                },
                event,
            ))
        })
    }

    /// The Agent block `id`.
    pub fn agent(&self, id: &BlockId) -> Result<Agent, StoreError> {
        self.read(|connection, path| require_agent(connection, path, id))
    }

    /// Every Agent block of the workspace `workspace_id`, in the order they
    /// were created.
    pub fn agents(&self, workspace_id: &WorkspaceId) -> Result<Vec<Agent>, StoreError> {
        self.read(|connection, path| {
            require_workspace(connection, path, workspace_id)?;
            list_agents(connection, path, workspace_id)
        })
    }

    /// The items of the transcript of the Agent block `id` whose index is
    /// greater than `after`, in order, at most `limit` of them and never
    /// more than [`MAX_TRANSCRIPT_PAGE_ITEMS`], with the block as it stood,
    /// read in one read transaction.
    pub fn agent_transcript(
        &self,
        id: &BlockId,
        after: u64,
        limit: u64,
    ) -> Result<AgentTranscriptPage, StoreError> {
        let limit = limit.min(MAX_TRANSCRIPT_PAGE_ITEMS);
        self.read(|connection, path| {
            let agent = require_agent(connection, path, id)?;
            let items = query_rows(
                connection,
                path,
                "read the transcript",
                "SELECT item_index, recorded_at, entry FROM agent_transcript_items \
                 WHERE block_id = ?1 AND item_index > ?2 ORDER BY item_index LIMIT ?3",
                params![id.as_str(), stored(after), stored(limit)],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
                |path, (index, recorded_at, entry)| item_from(path, id, index, recorded_at, &entry),
            )?;
            Ok(AgentTranscriptPage {
                agent,
                after,
                items,
            })
        })
    }
}

/// The Agent block `id`, if there is one.
pub(super) fn find_agent(
    connection: &Connection,
    path: &Path,
    id: &BlockId,
) -> Result<Option<Agent>, StoreError> {
    Ok(query_rows(
        connection,
        path,
        "read the Agent block",
        &format!("SELECT {AGENT_COLUMNS} FROM agents WHERE id = ?1"),
        [id.as_str()],
        agent_row,
        agent_from,
    )?
    .into_iter()
    .next())
}

/// The Agent block `id`.
pub(super) fn require_agent(
    connection: &Connection,
    path: &Path,
    id: &BlockId,
) -> Result<Agent, StoreError> {
    find_agent(connection, path, id)?.ok_or_else(|| StoreError::UnknownAgent { id: id.clone() })
}

/// The Agent block `id`, which must run a turn.
fn require_running_agent(
    connection: &Connection,
    path: &Path,
    id: &BlockId,
) -> Result<Agent, StoreError> {
    let agent = require_agent(connection, path, id)?;
    if agent.state != AgentState::Running {
        return Err(StoreError::AgentNotRunning {
            id: id.clone(),
            state: agent.state,
        });
    }
    Ok(agent)
}

/// Every Agent block of the workspace `workspace_id`, in the order they
/// were created.
pub(super) fn list_agents(
    connection: &Connection,
    path: &Path,
    workspace_id: &WorkspaceId,
) -> Result<Vec<Agent>, StoreError> {
    query_rows(
        connection,
        path,
        "read the Agent blocks",
        &format!(
            "SELECT {AGENT_COLUMNS} FROM agents \
             WHERE workspace_id = ?1 ORDER BY created_at, rowid"
        ),
        [workspace_id.as_str()],
        agent_row,
        agent_from,
    )
}

/// Inserts a running Agent block created by `creator` into the session
/// `session_id` of the workspace `workspace_id`, at block version 1 with an
/// empty transcript, without its event.
fn insert_agent(
    transaction: &Connection,
    path: &Path,
    workspace_id: &WorkspaceId,
    session_id: &SessionId,
    creator: &Principal,
    now: i64,
) -> Result<Agent, StoreError> {
    let id: BlockId = mint(transaction, path, IdKind::Block, now)?;
    let state = AgentState::Running;
    transaction
        .execute(
            "INSERT INTO agents (id, workspace_id, session_id, creator, lifecycle, version, \
             state, state_reason, claude_code_session_id, last_turn, transcript_len, \
             created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, 1, ?5, NULL, NULL, NULL, 0, ?6, ?6)",
            params![
                id.as_str(),
                workspace_id.as_str(),
                session_id.as_str(),
                to_json(creator, "the creator")?,
                state.as_str(),
                now
            ],
        )
        .map_err(at(path, "insert the Agent block"))?;
    Ok(Agent {
        id,
        workspace_id: workspace_id.clone(),
        session_id: session_id.clone(),
        creator: creator.clone(),
        state,
        state_reason: None,
        claude_code_session_id: None,
        last_turn: None,
        transcript_len: 0,
        version: 1,
        created_at: now,
        updated_at: now,
    })
}

/// Writes what can change of `agent` to its row.
fn update_agent(transaction: &Connection, path: &Path, agent: &Agent) -> Result<(), StoreError> {
    let last_turn = agent
        .last_turn
        .as_ref()
        .map(|result| to_json(result, "the last turn"))
        .transpose()?;
    let changed = transaction
        .execute(
            "UPDATE agents SET lifecycle = ?2, state = ?2, version = ?3, state_reason = ?4, \
             claude_code_session_id = ?5, last_turn = ?6, transcript_len = ?7, updated_at = ?8 \
             WHERE id = ?1",
            params![
                agent.id.as_str(),
                agent.state.as_str(),
                stored(agent.version),
                agent.state_reason.map(AgentStateReason::as_str),
                agent.claude_code_session_id,
                last_turn,
                stored(agent.transcript_len),
                agent.updated_at
            ],
        )
        .map_err(at(path, "update the Agent block"))?;
    if changed != 1 {
        return Err(corrupt(
            path,
            format!("Agent block {} is gone while it was written", agent.id),
        ));
    }
    Ok(())
}

/// Moves `agent` to `to` for `reason`, advancing its version, writes it and
/// returns the state it left.
fn move_agent(
    transaction: &Connection,
    path: &Path,
    agent: &mut Agent,
    to: AgentState,
    reason: Option<AgentStateReason>,
    now: i64,
) -> Result<AgentState, StoreError> {
    let from = agent.state;
    agent.state = to;
    agent.state_reason = reason;
    agent.version = agent.version.saturating_add(1);
    agent.updated_at = now;
    update_agent(transaction, path, agent)?;
    Ok(from)
}

/// Moves the running `agent` to `to` for `reason` and inserts its
/// [`EventKind::AgentTurnEnded`], with its last turn as the result when it
/// ends `idle`.
fn end_turn(
    transaction: &Connection,
    path: &Path,
    agent: &mut Agent,
    to: AgentState,
    reason: AgentStateReason,
    now: i64,
) -> Result<Event, StoreError> {
    let from = move_agent(transaction, path, agent, to, Some(reason), now)?;
    let result = match to {
        AgentState::Idle => agent
            .last_turn
            .as_ref()
            .map(|result| to_value(result, "the turn's result"))
            .transpose()?,
        AgentState::Running | AgentState::Failed | AgentState::Interrupted => None,
    };
    record_event(
        transaction,
        path,
        &agent.workspace_id,
        EventKind::AgentTurnEnded,
        agent.id.as_str(),
        json!({
            "from": from.as_str(),
            "state": agent.state.as_str(),
            "state_reason": reason.as_str(),
            "result": result,
            "block_lifecycle": agent.state.block_lifecycle().as_str(),
            "block_version": agent.version,
        }),
        now,
    )
}

/// Appends `entry` as the next item of the transcript of `agent`, writes
/// the block's new length and inserts the item's
/// [`EventKind::AgentItemAppended`].
fn append_item(
    transaction: &Connection,
    path: &Path,
    agent: &mut Agent,
    entry: &AgentTranscriptEntry,
    now: i64,
) -> Result<(AgentTranscriptItem, Event), StoreError> {
    let truncated = check_entry(entry)?;
    let text = to_json(entry, "a transcript entry")?;
    if text.len() > MAX_AGENT_ENTRY_BYTES {
        return Err(invalid(format!(
            "a transcript entry of {} bytes is larger than the {MAX_AGENT_ENTRY_BYTES} bytes \
             the store keeps",
            text.len()
        )));
    }
    let index = agent.transcript_len.saturating_add(1);
    transaction
        .execute(
            "INSERT INTO agent_transcript_items \
             (block_id, item_index, kind, entry, truncated, recorded_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                agent.id.as_str(),
                stored(index),
                entry_kind(entry),
                text,
                truncated,
                now
            ],
        )
        .map_err(at(path, "insert the transcript item"))?;
    agent.transcript_len = index;
    agent.updated_at = now;
    update_agent(transaction, path, agent)?;
    let item = AgentTranscriptItem {
        index,
        recorded_at: now,
        entry: entry.clone(),
    };
    let event = record_event(
        transaction,
        path,
        &agent.workspace_id,
        EventKind::AgentItemAppended,
        agent.id.as_str(),
        json!({ "item": to_value(&item, "a transcript item")? }),
        now,
    )?;
    Ok((item, event))
}

/// The user message `message` that `sender` sent, as a transcript entry.
fn user_message(sender: &Principal, message: &str) -> AgentTranscriptEntry {
    AgentTranscriptEntry::UserMessage {
        sender: sender.clone(),
        text: BoundedText::new(message, MAX_AGENT_MESSAGE_BYTES),
    }
}

/// The `permission_request` entry of `permission`, naming the approval
/// `approval_id` when it has one.
fn permission_request(
    permission: &NewAgentPermission,
    approval_id: Option<&str>,
) -> AgentTranscriptEntry {
    AgentTranscriptEntry::PermissionRequest {
        tool_use_id: permission.tool_use_id.clone(),
        tool: permission.tool.clone(),
        input: permission.input.clone(),
        approval_id: approval_id.map(str::to_owned),
    }
}

/// The `kind` of `entry` on the wire.
fn entry_kind(entry: &AgentTranscriptEntry) -> &'static str {
    match entry {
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
    }
}

/// Refuses an entry the store does not record, and answers whether a text
/// of it was cut to its cap; see "Transcripts" in the module documentation.
fn check_entry(entry: &AgentTranscriptEntry) -> Result<bool, StoreError> {
    let mut names: Vec<(&str, &str)> = Vec::new();
    let texts: Vec<(&BoundedText, usize, &str)> = match entry {
        AgentTranscriptEntry::UserMessage { sender, text } => {
            check_principal(sender)?;
            if text.truncated {
                return Err(invalid("a user message is never cut".to_owned()));
            }
            check_message(&text.text)?;
            vec![(text, MAX_AGENT_MESSAGE_BYTES, "a user message")]
        }
        AgentTranscriptEntry::AssistantMessage { text } => {
            vec![(text, MAX_AGENT_MESSAGE_BYTES, "an assistant message")]
        }
        AgentTranscriptEntry::ToolCall {
            tool_use_id,
            tool,
            input,
        } => {
            names.extend([
                (tool_use_id.as_str(), "a tool call ID"),
                (tool, "a tool name"),
            ]);
            vec![(input, MAX_AGENT_TOOL_INPUT_BYTES, "a tool's input")]
        }
        AgentTranscriptEntry::ToolResult {
            tool_use_id,
            content,
            ..
        } => {
            names.push((tool_use_id, "a tool call ID"));
            vec![(content, MAX_AGENT_TOOL_RESULT_BYTES, "a tool's result")]
        }
        AgentTranscriptEntry::Progress { text } => {
            vec![(text, MAX_AGENT_EXCERPT_BYTES, "a progress note")]
        }
        AgentTranscriptEntry::PermissionRequest {
            tool_use_id,
            tool,
            input,
            approval_id,
        } => {
            names.extend([
                (tool_use_id.as_str(), "a tool call ID"),
                (tool, "a tool name"),
            ]);
            check_approval_id(approval_id.as_deref())?;
            vec![(input, MAX_AGENT_TOOL_INPUT_BYTES, "a tool's input")]
        }
        AgentTranscriptEntry::PermissionOutcome {
            tool_use_id,
            outcome,
            approval_id,
            decided_by,
        } => {
            names.push((tool_use_id, "a tool call ID"));
            if !matches!(
                outcome,
                AgentPermissionOutcome::Allow | AgentPermissionOutcome::Deny
            ) {
                return Err(invalid(format!(
                    "a permission's outcome is allow or deny, not `{outcome}`"
                )));
            }
            check_approval_id(approval_id.as_deref())?;
            if approval_id.is_some() != decided_by.is_some()
                || matches!(
                    decided_by,
                    Some(noetaxis_protocol::ApprovalDecider::Unknown)
                )
            {
                return Err(invalid(
                    "a permission's outcome names its approval and its decider together".to_owned(),
                ));
            }
            Vec::new()
        }
        AgentTranscriptEntry::TurnResult(result) => {
            if !result.outcome.is_known() {
                return Err(invalid(format!(
                    "a turn's outcome `{}` is unknown",
                    result.outcome
                )));
            }
            vec![(&result.text, MAX_AGENT_MESSAGE_BYTES, "a turn's result")]
        }
        AgentTranscriptEntry::InvalidLine { reason, excerpt } => {
            if !reason.is_known() {
                return Err(invalid(format!(
                    "the invalid line reason `{reason}` is unknown"
                )));
            }
            vec![(excerpt, MAX_AGENT_EXCERPT_BYTES, "a line's excerpt")]
        }
        AgentTranscriptEntry::Unknown => {
            return Err(invalid(
                "a transcript entry of an unknown kind is not recorded".to_owned(),
            ));
        }
    };
    for (name, what) in names {
        check_name(name, what)?;
    }
    for (text, cap, what) in &texts {
        if !text.fits(*cap) {
            return Err(invalid(format!(
                "{what} of {} bytes is longer than its cap of {cap} bytes",
                text.text.len()
            )));
        }
    }
    Ok(texts.iter().any(|(text, _, _)| text.truncated))
}

/// Refuses a user message that is blank or longer than
/// [`MAX_AGENT_MESSAGE_BYTES`].
fn check_message(message: &str) -> Result<(), StoreError> {
    if !is_valid_agent_message(message) {
        return Err(invalid(format!(
            "a user message is not blank and at most {MAX_AGENT_MESSAGE_BYTES} bytes"
        )));
    }
    Ok(())
}

/// Refuses a principal this daemon does not know.
fn check_principal(principal: &Principal) -> Result<(), StoreError> {
    match principal {
        Principal::LocalOwner => Ok(()),
        Principal::Device { device_id } => DeviceId::parse(device_id)
            .map(drop)
            .map_err(|error| invalid(format!("a sender's device ID is invalid: {error}"))),
        Principal::Unknown => Err(invalid("a principal of an unknown type".to_owned())),
    }
}

/// Refuses an approval ID that is not one.
fn check_approval_id(id: Option<&str>) -> Result<(), StoreError> {
    match id {
        Some(id) => ApprovalId::parse(id)
            .map(drop)
            .map_err(|error| invalid(format!("an approval ID is invalid: {error}"))),
        None => Ok(()),
    }
}

/// Refuses `name`, which is `what`, when it is empty or longer than
/// [`MAX_AGENT_NAME_BYTES`].
fn check_name(name: &str, what: &str) -> Result<(), StoreError> {
    if name.is_empty() || name.len() > MAX_AGENT_NAME_BYTES {
        return Err(invalid(format!(
            "{what} is 1 to {MAX_AGENT_NAME_BYTES} bytes, not {}",
            name.len()
        )));
    }
    Ok(())
}

/// `value`, which is `what`, as JSON text.
fn to_json<T: serde::Serialize>(value: &T, what: &str) -> Result<String, StoreError> {
    serde_json::to_string(value).map_err(|error| invalid(format!("{what} is not JSON: {error}")))
}

/// `value`, which is `what`, as a JSON value.
fn to_value<T: serde::Serialize>(value: &T, what: &str) -> Result<Value, StoreError> {
    serde_json::to_value(value).map_err(|error| invalid(format!("{what} is not JSON: {error}")))
}

/// A count as SQLite stores it; one past `i64::MAX`, which no transcript
/// reaches, is kept as `i64::MAX`.
fn stored(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn invalid(reason: String) -> StoreError {
    StoreError::InvalidAgent { reason }
}

const AGENT_COLUMNS: &str = "id, workspace_id, session_id, creator, lifecycle, version, state, \
                             state_reason, claude_code_session_id, last_turn, transcript_len, \
                             created_at, updated_at";

struct AgentRow {
    id: String,
    workspace_id: String,
    session_id: String,
    creator: String,
    lifecycle: String,
    version: i64,
    state: String,
    state_reason: Option<String>,
    claude_code_session_id: Option<String>,
    last_turn: Option<String>,
    transcript_len: i64,
    created_at: i64,
    updated_at: i64,
}

fn agent_row(row: &Row<'_>) -> rusqlite::Result<AgentRow> {
    Ok(AgentRow {
        id: row.get(0)?,
        workspace_id: row.get(1)?,
        session_id: row.get(2)?,
        creator: row.get(3)?,
        lifecycle: row.get(4)?,
        version: row.get(5)?,
        state: row.get(6)?,
        state_reason: row.get(7)?,
        claude_code_session_id: row.get(8)?,
        last_turn: row.get(9)?,
        transcript_len: row.get(10)?,
        created_at: row.get(11)?,
        updated_at: row.get(12)?,
    })
}

fn agent_from(path: &Path, row: AgentRow) -> Result<Agent, StoreError> {
    let state = stored_name(path, "Agent block state", &row.state, AgentState::parse)?;
    if row.lifecycle != state.as_str() {
        return Err(corrupt(
            path,
            format!(
                "Agent block {} has the lifecycle `{}` in the state {state}",
                row.id, row.lifecycle
            ),
        ));
    }
    let creator: Principal = serde_json::from_str(&row.creator).map_err(|error| {
        corrupt(
            path,
            format!(
                "Agent block {} has a creator that is not a principal: {error}",
                row.id
            ),
        )
    })?;
    if creator == Principal::Unknown {
        return Err(corrupt(
            path,
            format!("Agent block {} has a creator of an unknown type", row.id),
        ));
    }
    let last_turn = row
        .last_turn
        .as_deref()
        .map(|text| {
            serde_json::from_str::<AgentTurnResult>(text).map_err(|error| {
                corrupt(
                    path,
                    format!(
                        "Agent block {} has a last turn that is not a turn's result: {error}",
                        row.id
                    ),
                )
            })
        })
        .transpose()?;
    Ok(Agent {
        state,
        state_reason: row
            .state_reason
            .map(|text| {
                stored_name(
                    path,
                    "Agent block state reason",
                    &text,
                    AgentStateReason::parse,
                )
            })
            .transpose()?,
        creator,
        last_turn,
        transcript_len: stored_count(path, "a transcript length", row.transcript_len)?,
        version: stored_count(path, "a block version", row.version)?,
        id: stored_id(path, &row.id)?,
        workspace_id: stored_id(path, &row.workspace_id)?,
        session_id: stored_id(path, &row.session_id)?,
        claude_code_session_id: row.claude_code_session_id,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

/// The transcript item `index` of the Agent block `id`, recorded at
/// `recorded_at` with the entry `text`.
fn item_from(
    path: &Path,
    id: &BlockId,
    index: i64,
    recorded_at: i64,
    text: &str,
) -> Result<AgentTranscriptItem, StoreError> {
    let entry: AgentTranscriptEntry = serde_json::from_str(text).map_err(|error| {
        corrupt(
            path,
            format!("item {index} of Agent block {id} is not a transcript entry: {error}"),
        )
    })?;
    if entry == AgentTranscriptEntry::Unknown {
        return Err(corrupt(
            path,
            format!("item {index} of Agent block {id} is of an unknown kind"),
        ));
    }
    Ok(AgentTranscriptItem {
        index: stored_count(path, "a transcript index", index)?,
        recorded_at,
        entry,
    })
}

#[cfg(test)]
mod tests {
    use noetaxis_protocol::{AgentTurnOutcome, InvalidLineReason};

    use super::*;

    #[test]
    fn stored_names_parse_back_and_match_the_protocol() {
        for state in AgentState::ALL {
            assert_eq!(AgentState::parse(state.as_str()), Some(state));
            assert_eq!(state.block_lifecycle().as_str(), state.as_str());
        }
        let wire: Vec<&str> = noetaxis_protocol::AgentState::KNOWN
            .iter()
            .map(|state| state.as_str())
            .collect();
        let stored: Vec<&str> = AgentState::ALL.iter().map(|state| state.as_str()).collect();
        assert_eq!(stored, wire);

        for reason in AgentStateReason::ALL {
            assert_eq!(AgentStateReason::parse(reason.as_str()), Some(reason));
        }
        let wire: Vec<&str> = noetaxis_protocol::AgentStateReason::KNOWN
            .iter()
            .map(|reason| reason.as_str())
            .collect();
        let stored: Vec<&str> = AgentStateReason::ALL
            .iter()
            .map(|reason| reason.as_str())
            .collect();
        assert_eq!(stored, wire);
        assert_eq!(
            AgentInterruption::DaemonShutdown.reason(),
            AgentStateReason::DaemonShutdown
        );
        assert_eq!(
            AgentInterruption::DaemonRestart.reason(),
            AgentStateReason::DaemonRestart
        );
    }

    #[test]
    fn every_entry_kind_is_named_as_on_the_wire() {
        let text = BoundedText::new("x", 1);
        for entry in [
            AgentTranscriptEntry::UserMessage {
                sender: Principal::LocalOwner,
                text: text.clone(),
            },
            AgentTranscriptEntry::AssistantMessage { text: text.clone() },
            AgentTranscriptEntry::ToolCall {
                tool_use_id: "t".to_owned(),
                tool: "Bash".to_owned(),
                input: text.clone(),
            },
            AgentTranscriptEntry::ToolResult {
                tool_use_id: "t".to_owned(),
                is_error: false,
                content: text.clone(),
            },
            AgentTranscriptEntry::Progress { text: text.clone() },
            AgentTranscriptEntry::PermissionRequest {
                tool_use_id: "t".to_owned(),
                tool: "Bash".to_owned(),
                input: text.clone(),
                approval_id: None,
            },
            AgentTranscriptEntry::PermissionOutcome {
                tool_use_id: "t".to_owned(),
                outcome: AgentPermissionOutcome::Allow,
                approval_id: None,
                decided_by: None,
            },
            AgentTranscriptEntry::TurnResult(AgentTurnResult {
                outcome: AgentTurnOutcome::Success,
                text: text.clone(),
                duration_ms: None,
            }),
            AgentTranscriptEntry::InvalidLine {
                reason: InvalidLineReason::NotJson,
                excerpt: text.clone(),
            },
        ] {
            let value = serde_json::to_value(&entry).unwrap();
            assert_eq!(value["kind"], entry_kind(&entry));
            assert!(!check_entry(&entry).unwrap(), "{entry:?}");
        }
    }

    #[test]
    fn the_largest_entry_under_the_caps_fits_the_entry_bound() {
        // Every byte a control character, which JSON escapes to six.
        let worst = "\u{1}".repeat(MAX_AGENT_MESSAGE_BYTES);
        let entry = user_message(&Principal::LocalOwner, &worst);
        let text = to_json(&entry, "an entry").unwrap();
        assert!(text.len() > 6 * MAX_AGENT_MESSAGE_BYTES);
        assert!(text.len() <= MAX_AGENT_ENTRY_BYTES, "{}", text.len());
        let names = "\u{1}".repeat(MAX_AGENT_NAME_BYTES);
        let entry = AgentTranscriptEntry::PermissionRequest {
            tool_use_id: names.clone(),
            tool: names,
            input: BoundedText::new(
                &"\u{1}".repeat(MAX_AGENT_TOOL_INPUT_BYTES),
                MAX_AGENT_TOOL_INPUT_BYTES,
            ),
            approval_id: None,
        };
        assert!(to_json(&entry, "an entry").unwrap().len() <= MAX_AGENT_ENTRY_BYTES);
    }
}
