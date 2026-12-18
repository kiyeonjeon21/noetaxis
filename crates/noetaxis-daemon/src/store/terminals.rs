//! The store's writes and reads of terminals, the records of terminal
//! blocks.
//!
//! A terminal is a process on a pseudo-terminal that the daemon runs; this
//! module keeps its record, never its output.
//! Its ID is the `blk_` ID of its block, minted into the `minted_ids` ledger
//! with the kind `blk`, and its block lives in the `terminals` table, not in
//! `blocks` (see migration 9 for why).
//! [`Store::snapshot`] lists each terminal's block with the workspace's
//! other blocks, as a block of type
//! [`BlockType::Terminal`](super::BlockType::Terminal) whose configuration
//! is a [`TerminalBlock`] and whose lifecycle is the terminal's state
//! ([`Terminal::block`]).
//! [`Store::block`], [`Store::update_block_config`] and
//! [`Store::set_block_state`] read and change SQL and Table blocks only: a
//! terminal's ID is unknown to them, and [`Store::create_block`] refuses a
//! terminal configuration with [`StoreError::InvalidTerminal`].
//!
//! # States
//!
//! A terminal is created [`TerminalState::Running`] and moves once, to
//! [`TerminalState::Exited`] or [`TerminalState::Interrupted`], and never
//! again:
//!
//! | From          | Allowed next states        | Write                                |
//! |---------------|----------------------------|--------------------------------------|
//! | (new)         | `running`                  | [`Store::create_terminal_keyed`]     |
//! | `running`     | `exited`                   | [`Store::exit_terminal`]             |
//! | `running`     | `interrupted`              | [`Store::interrupt_terminal`]        |
//! | `exited`      | none                       |                                      |
//! | `interrupted` | none                       |                                      |
//!
//! Every other move, and every change of a terminal that left `running`, a
//! resize included, fails with [`StoreError::TerminalNotRunning`] and
//! changes nothing; the table refuses such a change too.
//! So when two causes race to end a terminal (its process exits while the
//! daemon stops, say) exactly one end is recorded.
//!
//! # Writes
//!
//! Each write is one `BEGIN IMMEDIATE` transaction that, when it changes
//! the terminal, records exactly one event of the terminal's workspace:
//!
//! - [`Store::create_terminal_keyed`] records the terminal `running` in an
//!   open session, with its block at version 1, and its block's
//!   `block.created` event, whose payload has the `session_id`, the
//!   `block_type` `terminal`, the `lifecycle` `running` and the `version`
//!   1; it is a keyed write like [`Store::create_block_keyed`], so a retry
//!   of the key records nothing again and returns the stored response.
//!   A terminal with an empty command, a working directory that is not
//!   absolute, a size with no row or no column, an environment variable
//!   name that is empty or holds `=` or a NUL character, or a scrollback
//!   cap beyond what the store keeps is refused with
//!   [`StoreError::InvalidTerminal`] and records nothing.
//! - [`Store::resize_terminal`] records a new size with one
//!   `terminal.resized` event, whose payload has the `rows` and `cols`; the
//!   size the terminal has changes nothing and records no event, and a
//!   resize leaves the block's lifecycle and version as they are.
//! - [`Store::exit_terminal`] records the end of the process, by an exit
//!   code or a signal, with the exit reason `process_exited`, the final
//!   output offset and when it ended, moves the block's lifecycle to
//!   `exited` with its version advanced, and records one `terminal.exited`
//!   event.
//! - [`Store::interrupt_terminal`] records the end of a terminal by a stop
//!   of the daemon ([`TerminalInterruption`]): a graceful stop with the
//!   status the daemon reaped, if any, and the reason `daemon_shutdown`, or
//!   a restart after a stop that could not record it, with no status and
//!   the reason `daemon_restart`; the block's lifecycle moves to
//!   `interrupted` with its version advanced, and one
//!   `terminal.interrupted` event is recorded.
//! - [`Store::interrupt_running_terminals`], for the daemon's start,
//!   interrupts every terminal still `running` with the reason
//!   `daemon_restart`, each in its own transaction with its one
//!   `terminal.interrupted` event; a terminal that ended meanwhile is left
//!   as it is, and a second call finds none and changes nothing.
//!
//! A size with no row or no column and a signal number below 1 are refused
//! with [`StoreError::InvalidTerminal`] and change nothing.
//!
//! The payload of `terminal.exited` and `terminal.interrupted` has the
//! terminal's `state`, its `exit_status` (`{"kind": "code", "code": N}`,
//! `{"kind": "signal", "signal": N}` or null), its `exit_reason`, its final
//! `output_offset`, and its block's `block_lifecycle` and `block_version`
//! after the transaction.
//! No payload holds a byte of the terminal's output or a value of its
//! environment.
//!
//! # Reads
//!
//! [`Store::terminal`] reads one terminal by its ID, and
//! [`Store::terminals`] every terminal of a workspace in the order they
//! were created; an ID that names no terminal is refused with
//! [`StoreError::UnknownTerminal`].

use std::collections::HashMap;
use std::fmt;
use std::path::Path;

use rusqlite::{Connection, Row, params};
use serde_json::{Value, json};

use super::agents::{Agent, list_agents};
use super::{
    Block, BlockConfig, BlockLifecycle, Committed, EventKind, KeyedWrite, Store, StoreError,
    TerminalBlock, at, corrupt, list_blocks, mint, query_rows, record_block_created, record_event,
    require_open_session, require_session, require_workspace, stored_count, stored_id, stored_name,
    unix_millis,
};
use crate::id::{BlockId, IdKind, SessionId, WorkspaceId};

/// Where a terminal stands; its block's lifecycle has the same name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TerminalState {
    /// The process runs.
    Running,
    /// The process ended by itself or by a signal, and was reaped.
    Exited,
    /// A stop of the daemon ended the terminal; nothing restarts it.
    Interrupted,
}

impl TerminalState {
    /// Every state, in declaration order.
    pub const ALL: [Self; 3] = [Self::Running, Self::Exited, Self::Interrupted];

    /// The state as the store writes it, which is also its name on the
    /// wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Exited => "exited",
            Self::Interrupted => "interrupted",
        }
    }

    /// The state the store wrote as `text`.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.as_str() == text)
    }

    /// The lifecycle state of the terminal's block in this state.
    pub fn block_lifecycle(self) -> BlockLifecycle {
        match self {
            Self::Running => BlockLifecycle::Running,
            Self::Exited => BlockLifecycle::Exited,
            Self::Interrupted => BlockLifecycle::Interrupted,
        }
    }
}

impl fmt::Display for TerminalState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The size of a terminal, in character cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TerminalSize {
    /// Rows, at least 1.
    pub rows: u16,
    /// Columns, at least 1.
    pub cols: u16,
}

impl TerminalSize {
    /// Refuses a size with no row or no column.
    fn check(self) -> Result<(), StoreError> {
        if self.rows == 0 || self.cols == 0 {
            return Err(invalid(format!(
                "a terminal needs at least one row and one column, not {} by {}",
                self.rows, self.cols
            )));
        }
        Ok(())
    }
}

/// How a terminal's process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TerminalExitStatus {
    /// It exited with this code.
    Code(i32),
    /// This signal, by its number on the daemon's platform, ended it; at
    /// least 1.
    Signal(i32),
}

impl TerminalExitStatus {
    /// The status as the JSON object of an event's `exit_status`, which is
    /// also its form on the wire.
    pub fn to_value(self) -> Value {
        match self {
            Self::Code(code) => json!({ "kind": "code", "code": code }),
            Self::Signal(signal) => json!({ "kind": "signal", "signal": signal }),
        }
    }

    /// The `exit_code` and `exit_signal` columns of the status.
    fn columns(status: Option<Self>) -> (Option<i32>, Option<i32>) {
        match status {
            None => (None, None),
            Some(Self::Code(code)) => (Some(code), None),
            Some(Self::Signal(signal)) => (None, Some(signal)),
        }
    }

    /// Refuses a signal number below 1.
    fn check(self) -> Result<(), StoreError> {
        match self {
            Self::Signal(signal) if signal < 1 => Err(invalid(format!(
                "a signal number is at least 1, not {signal}"
            ))),
            Self::Code(_) | Self::Signal(_) => Ok(()),
        }
    }
}

/// Why a terminal left `running`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TerminalExitReason {
    /// The process ended by itself or by a signal; the terminal is
    /// `exited`.
    ProcessExited,
    /// A graceful stop of the daemon killed and reaped the process; the
    /// terminal is `interrupted`.
    DaemonShutdown,
    /// The daemon found the terminal still `running` when it started; the
    /// terminal is `interrupted`.
    DaemonRestart,
}

impl TerminalExitReason {
    /// Every reason, in declaration order.
    pub const ALL: [Self; 3] = [
        Self::ProcessExited,
        Self::DaemonShutdown,
        Self::DaemonRestart,
    ];

    /// The reason as the store writes it, which is also its name on the
    /// wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProcessExited => "process_exited",
            Self::DaemonShutdown => "daemon_shutdown",
            Self::DaemonRestart => "daemon_restart",
        }
    }

    /// The reason the store wrote as `text`.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|reason| reason.as_str() == text)
    }
}

impl fmt::Display for TerminalExitReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How a stop of the daemon ended a terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TerminalInterruption {
    /// A graceful stop killed and reaped the process, with the status it
    /// reaped, if it reaped one.
    DaemonShutdown {
        /// The status the daemon reaped.
        exit_status: Option<TerminalExitStatus>,
    },
    /// The daemon started and found the terminal still `running`, after a
    /// stop that could not record it; it did not see the process end.
    DaemonRestart,
}

impl TerminalInterruption {
    /// The exit reason it records.
    pub fn reason(self) -> TerminalExitReason {
        match self {
            Self::DaemonShutdown { .. } => TerminalExitReason::DaemonShutdown,
            Self::DaemonRestart => TerminalExitReason::DaemonRestart,
        }
    }

    /// The exit status it records.
    pub fn exit_status(self) -> Option<TerminalExitStatus> {
        match self {
            Self::DaemonShutdown { exit_status } => exit_status,
            Self::DaemonRestart => None,
        }
    }
}

/// A terminal to record, as its process was started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTerminal {
    /// The program it runs; not empty.
    pub command: String,
    /// The program's arguments.
    pub args: Vec<String>,
    /// The absolute directory the program started in.
    pub working_directory: String,
    /// The names of the environment variables the program was given besides
    /// `TERM`, never their values: each not empty, without `=` or a NUL
    /// character.
    pub env_names: Vec<String>,
    /// Its size.
    pub size: TerminalSize,
    /// The most bytes of history it keeps.
    pub scrollback_max_bytes: u64,
}

impl NewTerminal {
    /// Refuses a terminal the store does not record; see "Writes" in the
    /// module documentation.
    fn check(&self) -> Result<(), StoreError> {
        if self.command.is_empty() {
            return Err(invalid("a terminal needs a command".to_owned()));
        }
        if !self.working_directory.starts_with('/') {
            return Err(invalid(format!(
                "the working directory `{}` is not absolute",
                self.working_directory
            )));
        }
        if let Some(name) = self
            .env_names
            .iter()
            .find(|name| name.is_empty() || name.contains(['=', '\0']))
        {
            return Err(invalid(format!(
                "`{}` cannot name an environment variable",
                name.escape_default()
            )));
        }
        self.size.check()?;
        stored_offset(self.scrollback_max_bytes, "scrollback cap")?;
        Ok(())
    }
}

/// A terminal block's record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Terminal {
    /// Its ID, its block's, minted when it was created and never changed.
    pub id: BlockId,
    /// The workspace it belongs to.
    pub workspace_id: WorkspaceId,
    /// The session it was created in.
    pub session_id: SessionId,
    /// The program it runs.
    pub command: String,
    /// The program's arguments.
    pub args: Vec<String>,
    /// The absolute directory the program started in.
    pub working_directory: String,
    /// The names of the environment variables the program was given besides
    /// `TERM`; never their values.
    pub env_names: Vec<String>,
    /// Its size, the last one recorded.
    pub size: TerminalSize,
    /// The most bytes of history it keeps.
    pub scrollback_max_bytes: u64,
    /// Where it stands.
    pub state: TerminalState,
    /// How the process ended; `None` while it runs, and for a terminal whose
    /// end the daemon did not see.
    pub exit_status: Option<TerminalExitStatus>,
    /// Why it left `running`; `None` while it runs.
    pub exit_reason: Option<TerminalExitReason>,
    /// How many bytes the process wrote when the terminal left `running`;
    /// `None` while it runs.
    pub final_output_offset: Option<u64>,
    /// Its block's version: 1 at creation, one more when its state changes.
    pub version: u64,
    /// When it was created, in Unix milliseconds.
    pub created_at: i64,
    /// When its record last changed, in Unix milliseconds.
    pub updated_at: i64,
    /// When it left `running`, in Unix milliseconds; `None` while it runs.
    pub ended_at: Option<i64>,
}

impl Terminal {
    /// Its block's configuration.
    pub fn config(&self) -> TerminalBlock {
        TerminalBlock {
            command: self.command.clone(),
            args: self.args.clone(),
            working_directory: self.working_directory.clone(),
            env_names: self.env_names.clone(),
            scrollback_max_bytes: self.scrollback_max_bytes,
        }
    }

    /// Its block, of type
    /// [`BlockType::Terminal`](super::BlockType::Terminal), whose lifecycle
    /// is the terminal's state.
    pub fn block(&self) -> Block {
        Block {
            id: self.id.clone(),
            workspace_id: self.workspace_id.clone(),
            session_id: self.session_id.clone(),
            config: BlockConfig::Terminal(self.config()),
            lifecycle: self.state.block_lifecycle(),
            version: self.version,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

impl Store {
    /// Records `terminal`, whose process was started, `running` in the open
    /// session `session_id`, with its block's [`EventKind::BlockCreated`]
    /// event, as a keyed write under `key` for the request `fingerprint`,
    /// storing the response `render` makes of what it committed; see
    /// "Writes" in the module documentation.
    pub fn create_terminal_keyed<E: fmt::Display>(
        &self,
        session_id: &SessionId,
        terminal: &NewTerminal,
        key: &str,
        fingerprint: &str,
        render: impl FnOnce(&Committed<Terminal>) -> Result<String, E>,
    ) -> Result<KeyedWrite<Terminal>, StoreError> {
        self.write_keyed(
            key,
            fingerprint,
            |transaction, path| {
                terminal.check()?;
                let workspace_id = require_session(transaction, path, session_id)?.workspace_id;
                require_open_session(transaction, path, &workspace_id, session_id)?;
                let created = insert_terminal(
                    transaction,
                    path,
                    &workspace_id,
                    session_id,
                    terminal,
                    unix_millis(),
                )?;
                let event = record_block_created(transaction, path, &created.block(), None)?;
                Ok(Committed::one(created, event))
            },
            |terminal| &terminal.workspace_id,
            render,
        )
    }

    /// Records the running terminal `id` at `size` with its one
    /// [`EventKind::TerminalResized`] event; the size it has changes
    /// nothing, and a terminal that left `running` is refused with
    /// [`StoreError::TerminalNotRunning`].
    pub fn resize_terminal(
        &self,
        id: &BlockId,
        size: TerminalSize,
    ) -> Result<Committed<Terminal>, StoreError> {
        size.check()?;
        self.write(|transaction, path| {
            let mut terminal = require_running_terminal(transaction, path, id)?;
            if terminal.size == size {
                return Ok(Committed::unchanged(terminal));
            }
            let now = unix_millis();
            let changed = transaction
                .execute(
                    "UPDATE terminals SET size_rows = ?2, size_cols = ?3, updated_at = ?4 \
                     WHERE id = ?1 AND state = 'running'",
                    params![id.as_str(), size.rows, size.cols, now],
                )
                .map_err(at(path, "resize the terminal"))?;
            if changed != 1 {
                return Err(corrupt(
                    path,
                    format!("terminal {id} changed while its resize was written"),
                ));
            }
            let event = record_event(
                transaction,
                path,
                &terminal.workspace_id,
                EventKind::TerminalResized,
                id.as_str(),
                json!({ "rows": size.rows, "cols": size.cols }),
                now,
            )?;
            terminal.size = size;
            terminal.updated_at = now;
            Ok(Committed::one(terminal, event))
        })
    }

    /// Records that the process of the running terminal `id` ended with
    /// `exit_status` after writing `output_offset` bytes: the terminal
    /// becomes [`TerminalState::Exited`] with the reason
    /// [`TerminalExitReason::ProcessExited`], its block `exited` with its
    /// version advanced, with one [`EventKind::TerminalExited`] event.
    ///
    /// A terminal that left `running` is refused with
    /// [`StoreError::TerminalNotRunning`] and changes nothing.
    pub fn exit_terminal(
        &self,
        id: &BlockId,
        exit_status: TerminalExitStatus,
        output_offset: u64,
    ) -> Result<Committed<Terminal>, StoreError> {
        exit_status.check()?;
        self.write(|transaction, path| {
            end_terminal(
                transaction,
                path,
                id,
                End {
                    state: TerminalState::Exited,
                    kind: EventKind::TerminalExited,
                    reason: TerminalExitReason::ProcessExited,
                    exit_status: Some(exit_status),
                    output_offset,
                },
            )
        })
    }

    /// Records that a stop of the daemon ended the running terminal `id`,
    /// as `interruption` tells, after its process wrote `output_offset`
    /// bytes: the terminal becomes [`TerminalState::Interrupted`], its block
    /// `interrupted` with its version advanced, with one
    /// [`EventKind::TerminalInterrupted`] event.
    ///
    /// A terminal that left `running` is refused with
    /// [`StoreError::TerminalNotRunning`] and changes nothing, so a terminal
    /// is interrupted at most once.
    pub fn interrupt_terminal(
        &self,
        id: &BlockId,
        interruption: TerminalInterruption,
        output_offset: u64,
    ) -> Result<Committed<Terminal>, StoreError> {
        if let Some(status) = interruption.exit_status() {
            status.check()?;
        }
        self.write(|transaction, path| {
            end_terminal(
                transaction,
                path,
                id,
                End {
                    state: TerminalState::Interrupted,
                    kind: EventKind::TerminalInterrupted,
                    reason: interruption.reason(),
                    exit_status: interruption.exit_status(),
                    output_offset,
                },
            )
        })
    }

    /// Interrupts every terminal still `running`, with
    /// [`TerminalInterruption::DaemonRestart`] and the final output offset
    /// `output_offset` answers for it, each in its own transaction with its
    /// one [`EventKind::TerminalInterrupted`] event, and returns what each
    /// move committed, in the order the terminals were created.
    ///
    /// A terminal that left `running` meanwhile is left as it is, and a
    /// second call finds no terminal to interrupt and changes nothing.
    /// Nothing is started again.
    pub fn interrupt_running_terminals(
        &self,
        mut output_offset: impl FnMut(&Terminal) -> u64,
    ) -> Result<Vec<Committed<Terminal>>, StoreError> {
        let running = self.read(|connection, path| {
            query_rows(
                connection,
                path,
                "read the running terminals",
                &format!(
                    "SELECT {TERMINAL_COLUMNS} FROM terminals WHERE state = 'running' \
                     ORDER BY created_at, rowid"
                ),
                [],
                terminal_row,
                terminal_from,
            )
        })?;
        let mut interrupted = Vec::with_capacity(running.len());
        for terminal in running {
            let offset = output_offset(&terminal);
            match self.interrupt_terminal(&terminal.id, TerminalInterruption::DaemonRestart, offset)
            {
                Ok(committed) => interrupted.push(committed),
                Err(StoreError::TerminalNotRunning { .. }) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(interrupted)
    }

    /// The terminal `id`.
    pub fn terminal(&self, id: &BlockId) -> Result<Terminal, StoreError> {
        self.read(|connection, path| require_terminal(connection, path, id))
    }

    /// Every terminal of the workspace `workspace_id`, in the order they
    /// were created.
    pub fn terminals(&self, workspace_id: &WorkspaceId) -> Result<Vec<Terminal>, StoreError> {
        self.read(|connection, path| {
            require_workspace(connection, path, workspace_id)?;
            list_terminals(connection, path, workspace_id)
        })
    }
}

/// How a terminal leaves `running`, and the kind of the event that records
/// it.
struct End {
    state: TerminalState,
    kind: EventKind,
    reason: TerminalExitReason,
    exit_status: Option<TerminalExitStatus>,
    output_offset: u64,
}

/// Inserts the running terminal `terminal` into the session `session_id` of
/// the workspace `workspace_id`, at block version 1, without its event.
fn insert_terminal(
    transaction: &Connection,
    path: &Path,
    workspace_id: &WorkspaceId,
    session_id: &SessionId,
    terminal: &NewTerminal,
    now: i64,
) -> Result<Terminal, StoreError> {
    let scrollback_max_bytes = stored_offset(terminal.scrollback_max_bytes, "scrollback cap")?;
    let id: BlockId = mint(transaction, path, IdKind::Block, now)?;
    let state = TerminalState::Running;
    transaction
        .execute(
            "INSERT INTO terminals (id, workspace_id, session_id, lifecycle, version, command, \
             args, working_directory, env_names, size_rows, size_cols, scrollback_max_bytes, \
             state, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?4, ?12, ?12)",
            params![
                id.as_str(),
                workspace_id.as_str(),
                session_id.as_str(),
                state.as_str(),
                terminal.command,
                Value::from(terminal.args.clone()).to_string(),
                terminal.working_directory,
                Value::from(terminal.env_names.clone()).to_string(),
                terminal.size.rows,
                terminal.size.cols,
                scrollback_max_bytes,
                now
            ],
        )
        .map_err(at(path, "insert the terminal"))?;
    Ok(Terminal {
        id,
        workspace_id: workspace_id.clone(),
        session_id: session_id.clone(),
        command: terminal.command.clone(),
        args: terminal.args.clone(),
        working_directory: terminal.working_directory.clone(),
        env_names: terminal.env_names.clone(),
        size: terminal.size,
        scrollback_max_bytes: terminal.scrollback_max_bytes,
        state,
        exit_status: None,
        exit_reason: None,
        final_output_offset: None,
        version: 1,
        created_at: now,
        updated_at: now,
        ended_at: None,
    })
}

/// Moves the running terminal `id` out of `running` as `end` tells and
/// inserts its one event.
fn end_terminal(
    transaction: &Connection,
    path: &Path,
    id: &BlockId,
    end: End,
) -> Result<Committed<Terminal>, StoreError> {
    let mut terminal = require_running_terminal(transaction, path, id)?;
    let offset = stored_offset(end.output_offset, "output offset")?;
    let (exit_code, exit_signal) = TerminalExitStatus::columns(end.exit_status);
    let now = unix_millis();
    let version: i64 = transaction
        .query_row(
            "UPDATE terminals SET state = ?2, lifecycle = ?2, exit_code = ?3, exit_signal = ?4, \
             exit_reason = ?5, final_output_offset = ?6, version = version + 1, \
             updated_at = ?7, ended_at = ?7 \
             WHERE id = ?1 AND state = 'running' RETURNING version",
            params![
                id.as_str(),
                end.state.as_str(),
                exit_code,
                exit_signal,
                end.reason.as_str(),
                offset,
                now
            ],
            |row| row.get(0),
        )
        .map_err(at(path, "end the terminal"))?;
    terminal.state = end.state;
    terminal.exit_status = end.exit_status;
    terminal.exit_reason = Some(end.reason);
    terminal.final_output_offset = Some(end.output_offset);
    terminal.version = stored_count(path, "a block version", version)?;
    terminal.updated_at = now;
    terminal.ended_at = Some(now);
    let event = record_event(
        transaction,
        path,
        &terminal.workspace_id,
        end.kind,
        id.as_str(),
        json!({
            "state": terminal.state.as_str(),
            "exit_status": terminal.exit_status.map(TerminalExitStatus::to_value),
            "exit_reason": end.reason.as_str(),
            "output_offset": end.output_offset,
            "block_lifecycle": terminal.state.block_lifecycle().as_str(),
            "block_version": terminal.version,
        }),
        now,
    )?;
    Ok(Committed::one(terminal, event))
}

/// The terminal `id`, which must be `running`.
fn require_running_terminal(
    connection: &Connection,
    path: &Path,
    id: &BlockId,
) -> Result<Terminal, StoreError> {
    let terminal = require_terminal(connection, path, id)?;
    if terminal.state != TerminalState::Running {
        return Err(StoreError::TerminalNotRunning {
            id: id.clone(),
            state: terminal.state,
        });
    }
    Ok(terminal)
}

/// Every terminal of the workspace `workspace_id`, in the order they were
/// created.
pub(super) fn list_terminals(
    connection: &Connection,
    path: &Path,
    workspace_id: &WorkspaceId,
) -> Result<Vec<Terminal>, StoreError> {
    query_rows(
        connection,
        path,
        "read the terminals",
        &format!(
            "SELECT {TERMINAL_COLUMNS} FROM terminals \
             WHERE workspace_id = ?1 ORDER BY created_at, rowid"
        ),
        [workspace_id.as_str()],
        terminal_row,
        terminal_from,
    )
}

/// The SQL and Table blocks of the workspace `workspace_id` and the blocks
/// of its terminals and Agent blocks, in the order they were created: by
/// creation time, and of two created in the same millisecond, in the order
/// their IDs were minted, which the row order of the `minted_ids` ledger
/// records, since its rows are never deleted.
pub(super) fn list_all_blocks(
    connection: &Connection,
    path: &Path,
    workspace_id: &WorkspaceId,
) -> Result<Vec<Block>, StoreError> {
    let mut blocks = list_blocks(connection, path, workspace_id)?;
    blocks.extend(
        list_terminals(connection, path, workspace_id)?
            .iter()
            .map(Terminal::block),
    );
    blocks.extend(
        list_agents(connection, path, workspace_id)?
            .iter()
            .map(Agent::block),
    );
    let minted: HashMap<String, i64> = query_rows(
        connection,
        path,
        "read the order the blocks were minted in",
        "SELECT id, rowid FROM minted_ids WHERE id IN \
         (SELECT id FROM blocks WHERE workspace_id = ?1 \
         UNION ALL SELECT id FROM terminals WHERE workspace_id = ?1 \
         UNION ALL SELECT id FROM agents WHERE workspace_id = ?1)",
        [workspace_id.as_str()],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        |_, minted| Ok(minted),
    )?
    .into_iter()
    .collect();
    blocks.sort_by_key(|block| {
        (
            block.created_at,
            minted.get(block.id.as_str()).copied().unwrap_or(i64::MAX),
        )
    });
    Ok(blocks)
}

fn require_terminal(
    connection: &Connection,
    path: &Path,
    id: &BlockId,
) -> Result<Terminal, StoreError> {
    query_rows(
        connection,
        path,
        "read the terminal",
        &format!("SELECT {TERMINAL_COLUMNS} FROM terminals WHERE id = ?1"),
        [id.as_str()],
        terminal_row,
        terminal_from,
    )?
    .into_iter()
    .next()
    .ok_or_else(|| StoreError::UnknownTerminal { id: id.clone() })
}

/// `value`, a count of bytes, as the store keeps it, or a refusal naming
/// `what` it is.
fn stored_offset(value: u64, what: &str) -> Result<i64, StoreError> {
    i64::try_from(value).map_err(|_| invalid(format!("the {what} {value} is too large to keep")))
}

fn invalid(reason: String) -> StoreError {
    StoreError::InvalidTerminal { reason }
}

const TERMINAL_COLUMNS: &str = "id, workspace_id, session_id, lifecycle, version, command, args, \
     working_directory, env_names, size_rows, size_cols, scrollback_max_bytes, state, exit_code, \
     exit_signal, exit_reason, final_output_offset, created_at, updated_at, ended_at";

struct TerminalRow {
    id: String,
    workspace_id: String,
    session_id: String,
    lifecycle: String,
    version: i64,
    command: String,
    args: String,
    working_directory: String,
    env_names: String,
    size_rows: i64,
    size_cols: i64,
    scrollback_max_bytes: i64,
    state: String,
    exit_code: Option<i32>,
    exit_signal: Option<i32>,
    exit_reason: Option<String>,
    final_output_offset: Option<i64>,
    created_at: i64,
    updated_at: i64,
    ended_at: Option<i64>,
}

fn terminal_row(row: &Row<'_>) -> rusqlite::Result<TerminalRow> {
    Ok(TerminalRow {
        id: row.get(0)?,
        workspace_id: row.get(1)?,
        session_id: row.get(2)?,
        lifecycle: row.get(3)?,
        version: row.get(4)?,
        command: row.get(5)?,
        args: row.get(6)?,
        working_directory: row.get(7)?,
        env_names: row.get(8)?,
        size_rows: row.get(9)?,
        size_cols: row.get(10)?,
        scrollback_max_bytes: row.get(11)?,
        state: row.get(12)?,
        exit_code: row.get(13)?,
        exit_signal: row.get(14)?,
        exit_reason: row.get(15)?,
        final_output_offset: row.get(16)?,
        created_at: row.get(17)?,
        updated_at: row.get(18)?,
        ended_at: row.get(19)?,
    })
}

fn terminal_from(path: &Path, row: TerminalRow) -> Result<Terminal, StoreError> {
    let state = stored_name(path, "terminal state", &row.state, TerminalState::parse)?;
    if row.lifecycle != state.as_str() {
        return Err(corrupt(
            path,
            format!(
                "terminal {} has the lifecycle `{}` in the state {state}",
                row.id, row.lifecycle
            ),
        ));
    }
    let exit_status = match (row.exit_code, row.exit_signal) {
        (None, None) => None,
        (Some(code), None) => Some(TerminalExitStatus::Code(code)),
        (None, Some(signal)) => Some(TerminalExitStatus::Signal(signal)),
        (Some(_), Some(_)) => {
            return Err(corrupt(
                path,
                format!(
                    "terminal {} has both an exit code and an exit signal",
                    row.id
                ),
            ));
        }
    };
    let size = |value: i64, what: &str| {
        u16::try_from(value).map_err(|_| {
            corrupt(
                path,
                format!("terminal {} has {value} {what}, out of range", row.id),
            )
        })
    };
    Ok(Terminal {
        args: stored_names(path, &row.id, "arguments", &row.args)?,
        env_names: stored_names(path, &row.id, "environment names", &row.env_names)?,
        size: TerminalSize {
            rows: size(row.size_rows, "rows")?,
            cols: size(row.size_cols, "columns")?,
        },
        scrollback_max_bytes: stored_count(
            path,
            "a terminal's scrollback cap",
            row.scrollback_max_bytes,
        )?,
        state,
        exit_status,
        exit_reason: row
            .exit_reason
            .map(|text| {
                stored_name(
                    path,
                    "terminal exit reason",
                    &text,
                    TerminalExitReason::parse,
                )
            })
            .transpose()?,
        final_output_offset: row
            .final_output_offset
            .map(|offset| stored_count(path, "a terminal's final output offset", offset))
            .transpose()?,
        version: stored_count(path, "a block version", row.version)?,
        id: stored_id(path, &row.id)?,
        workspace_id: stored_id(path, &row.workspace_id)?,
        session_id: stored_id(path, &row.session_id)?,
        command: row.command,
        working_directory: row.working_directory,
        created_at: row.created_at,
        updated_at: row.updated_at,
        ended_at: row.ended_at,
    })
}

/// A JSON array of strings the store wrote for the terminal `id`.
fn stored_names(path: &Path, id: &str, what: &str, text: &str) -> Result<Vec<String>, StoreError> {
    serde_json::from_str(text).map_err(|error| {
        corrupt(
            path,
            format!("terminal {id} has {what} that are not a JSON array of strings: {error}"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_names_parse_back_and_match_the_protocol() {
        for state in TerminalState::ALL {
            assert_eq!(TerminalState::parse(state.as_str()), Some(state));
            assert_eq!(state.block_lifecycle().as_str(), state.as_str());
        }
        let wire: Vec<&str> = noetaxis_protocol::TerminalState::KNOWN
            .iter()
            .map(|state| state.as_str())
            .collect();
        let stored: Vec<&str> = TerminalState::ALL
            .iter()
            .map(|state| state.as_str())
            .collect();
        assert_eq!(stored, wire);

        for reason in TerminalExitReason::ALL {
            assert_eq!(TerminalExitReason::parse(reason.as_str()), Some(reason));
        }
        let wire: Vec<&str> = noetaxis_protocol::TerminalExitReason::KNOWN
            .iter()
            .map(|reason| reason.as_str())
            .collect();
        let stored: Vec<&str> = TerminalExitReason::ALL
            .iter()
            .map(|reason| reason.as_str())
            .collect();
        assert_eq!(stored, wire);
    }

    #[test]
    fn an_exit_status_has_its_wire_form() {
        for status in [TerminalExitStatus::Code(2), TerminalExitStatus::Signal(15)] {
            let wire: noetaxis_protocol::TerminalExitStatus =
                serde_json::from_value(status.to_value()).unwrap();
            let expected = match status {
                TerminalExitStatus::Code(code) => {
                    noetaxis_protocol::TerminalExitStatus::Code { code }
                }
                TerminalExitStatus::Signal(signal) => {
                    noetaxis_protocol::TerminalExitStatus::Signal { signal }
                }
            };
            assert_eq!(wire, expected);
        }
    }

    #[test]
    fn an_interruption_carries_its_reason_and_a_restart_no_status() {
        let reaped = Some(TerminalExitStatus::Signal(9));
        let shutdown = TerminalInterruption::DaemonShutdown {
            exit_status: reaped,
        };
        assert_eq!(shutdown.reason(), TerminalExitReason::DaemonShutdown);
        assert_eq!(shutdown.exit_status(), reaped);
        let restart = TerminalInterruption::DaemonRestart;
        assert_eq!(restart.reason(), TerminalExitReason::DaemonRestart);
        assert_eq!(restart.exit_status(), None);
    }
}
