//! The Claude Code adapter: how the daemon runs Claude Code headless for an
//! Agent block, one process per turn, and reads what it writes.
//!
//! The service's module [`agents`](crate::service::agents) keeps the Agent
//! blocks, their transcripts and their states in the store; this module
//! knows Claude Code and nothing of the store.
//! It has four parts:
//!
//! - [`args`], the one place the arguments of a Claude Code process are
//!   written, for a first turn and for a turn that resumes a session;
//! - [`mcp_config`], the run-local MCP configuration that names the
//!   Noetaxis MCP server of the block, in the state directory;
//! - [`process`], the child process over pipes, with an environment built
//!   from an allowlist, and its stop and reap;
//! - [`stream`], the reader of its output, line by line with a hard cap on
//!   a line's length, and the tolerant parser of Claude Code's stream-json
//!   output into transcript entries.
//!
//! # The executables
//!
//! Which Claude Code the daemon runs, and which `noetaxis` the MCP
//! configuration names, are settings of `noetaxisd run` ([`Executables`]),
//! never part of a protocol request: no request chooses an executable, an
//! argument or a variable of the environment of the process.
//! The Claude Code executable is a path, or a bare name looked up on the
//! daemon's `PATH` each time a turn starts ([`process::resolve_executable`]),
//! `claude` by default.
//! The `noetaxis` executable is a path, by default the file `noetaxis`
//! beside the running `noetaxisd`.
//!
//! # One process per turn
//!
//! A turn is one Claude Code process: the daemon starts it with the
//! arguments of [`args::arguments`], writes the turn's user message on its
//! standard input as one stream-json line ([`stream::user_message_line`]) and
//! closes its standard input, so Claude Code ends once it wrote the turn's
//! result; if the daemon is gone, it ends at its next write to its standard
//! output, which fails then.
//! The first turn of a block starts a new Claude Code session; every later
//! turn resumes the session the daemon recorded from Claude Code's output
//! with [`args::RESUME_FLAG`] followed by its session ID, so Claude Code
//! continues the same conversation.
//! A turn of a block whose earlier turns recorded no session ID, such as a
//! first turn that failed before Claude Code reported one, starts a new
//! session.
//!
//! # What the adapter never does
//!
//! - It never passes a flag or a permission mode that skips Claude Code's
//!   permission checks or accepts a tool call without asking: it pins the
//!   Manual mode ([`args::MANUAL_MODE`]) over the mode of the user's
//!   settings, and every tool Claude Code would ask about goes to the
//!   permission tool of the block's MCP server ([`args::PERMISSION_TOOL`]).
//! - It never reads, writes or forwards Claude Code's own configuration,
//!   its authentication or its internal storage: no code of the daemon
//!   builds a path under the home directory's `.claude` directory, its
//!   `.claude.json` or `CLAUDE_CONFIG_DIR`; the MCP configuration it writes
//!   lies in the daemon's state directory, and Claude Code finds its own
//!   configuration by itself, from the variables of the allowlist.
//! - It never gives the process a credential: not the local token, not a
//!   device's credential and not a source's password.
//!   The environment holds only the variables of
//!   [`process::ALLOWED_VARS`] that the daemon has, and drops any of them a
//!   registered source names as its password's variable; the MCP
//!   configuration holds no secret, as the MCP server reads the local token
//!   from the state directory itself.
//! - It never touches the user's Codex or shell configuration.
//!
//! # Working directories
//!
//! Each Agent block has a working directory of its own,
//! `<state-dir>/agents/<BLOCK_ID>` ([`AGENTS_DIR`](crate::state_dir::AGENTS_DIR)),
//! created owner-only (0700) at its first turn and kept, empty unless
//! Claude Code writes to it, so every turn of the block runs in the same
//! directory, which Claude Code's resume needs, and the files Claude Code
//! reads in its working directory without asking are none of the daemon's.
//! The run-local MCP configuration of a turn is the owner-only (0600) file
//! `<state-dir>/agent-runs/<BLOCK_ID>-<VERSION>.mcp.json`
//! ([`AGENT_RUNS_DIR`](crate::state_dir::AGENT_RUNS_DIR)), outside every
//! working directory, named by the block's version when the turn started,
//! so each turn has its own; it is removed when the turn ends, and the
//! daemon removes every file of that directory when it starts, since no
//! turn runs then.
//!
//! # Reading the output
//!
//! The daemon reads Claude Code's standard output line by line and never
//! buffers more than [`MAX_AGENT_LINE_BYTES`] of a line: a longer line is
//! dropped as it is read and recorded as an invalid line with the reason
//! `too_long` ([`stream::LineReader`]).
//! Each line is parsed on its own ([`stream::parse_line`]):
//!
//! | Line | What the daemon records |
//! | --- | --- |
//! | `system` of subtype `init` | its `session_id` as the block's Claude Code session ID, and a `progress` item `session started` |
//! | `system` of another subtype | a `progress` item with the subtype |
//! | `assistant` | an `assistant_message` item per `text` block and a `tool_call` item per `tool_use` block of its `message.content`; other blocks, such as thinking, are skipped |
//! | `user` | a `tool_result` item per `tool_result` block of its `message.content`, with its text; other blocks are skipped |
//! | `result` | the turn's result: `success` when its subtype is `success` and `is_error` is not true, else `error`, with its `result` text, else its `errors`, else its subtype, and its `duration_ms` |
//! | another `type` | nothing |
//! | not a JSON object | an `invalid_line` item `not_json` with the line's start |
//! | a known `type` without the fields it needs | an `invalid_line` item `unexpected_shape` with the line's start |
//!
//! A field the parser does not know is ignored, and a line of any type that
//! carries a `session_id` the block has not recorded records it.
//! Every text is cut to the protocol's cap for it and flagged when it was
//! cut ([`BoundedText`](noetaxis_protocol::BoundedText)); a tool's name, a
//! tool call's ID or a session ID longer than
//! [`MAX_AGENT_NAME_BYTES`](crate::store::MAX_AGENT_NAME_BYTES), or empty,
//! makes its line `unexpected_shape`.
//! No line, however malformed, stops the daemon or another block.
//! Claude Code's standard error is read and discarded, so it never fills its
//! pipe and nothing of it reaches a log line, an event or the store.
//!
//! [`MAX_AGENT_LINE_BYTES`]: noetaxis_protocol::MAX_AGENT_LINE_BYTES

pub mod args;
pub mod mcp_config;
pub mod process;
pub mod stream;

use std::env;
use std::path::PathBuf;

/// The environment variable that sets the Claude Code executable of
/// `noetaxisd run` when its `--claude-code` flag is absent.
pub const CLAUDE_CODE_VAR: &str = "NOETAXIS_CLAUDE_CODE";

/// The environment variable that sets the `noetaxis` executable the MCP
/// configuration of an Agent block names, when the `--noetaxis-executable`
/// flag of `noetaxisd run` is absent.
pub const NOETAXIS_EXECUTABLE_VAR: &str = "NOETAXIS_EXECUTABLE";

/// The Claude Code executable when neither the flag nor the variable sets
/// one: the name `claude`, looked up on the daemon's `PATH`.
pub const DEFAULT_CLAUDE_CODE: &str = "claude";

/// The file name of the `noetaxis` executable, looked for beside the
/// running daemon when neither the flag nor the variable sets one.
pub const NOETAXIS_FILE_NAME: &str = "noetaxis";

/// The executables of Agent blocks; see "The executables" in the module
/// documentation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Executables {
    /// The Claude Code executable: a path, or a bare name looked up on
    /// `PATH` when a turn starts.
    pub claude_code: PathBuf,
    /// The `noetaxis` executable the MCP configuration names.
    pub noetaxis: PathBuf,
}

impl Executables {
    /// `claude` looked up on `PATH`, and the `noetaxis` beside the running
    /// executable, or the bare name `noetaxis` when the running executable
    /// cannot be found.
    pub fn defaults() -> Self {
        Self {
            claude_code: PathBuf::from(DEFAULT_CLAUDE_CODE),
            noetaxis: default_noetaxis(),
        }
    }
}

/// The `noetaxis` beside the running executable, or the bare name when the
/// running executable cannot be found.
pub fn default_noetaxis() -> PathBuf {
    env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(NOETAXIS_FILE_NAME)))
        .unwrap_or_else(|| PathBuf::from(NOETAXIS_FILE_NAME))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_look_claude_up_and_take_the_noetaxis_beside_the_daemon() {
        let defaults = Executables::defaults();
        assert_eq!(defaults.claude_code, PathBuf::from("claude"));
        assert_eq!(
            defaults.noetaxis.file_name().and_then(|name| name.to_str()),
            Some("noetaxis")
        );
        assert_eq!(
            defaults.noetaxis.parent(),
            env::current_exe().unwrap().parent()
        );
    }
}
