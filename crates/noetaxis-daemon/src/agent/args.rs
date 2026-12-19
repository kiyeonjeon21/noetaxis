//! The arguments of a Claude Code process: [`arguments`] is the one place
//! they are written.
//!
//! Every turn passes, in this order:
//!
//! | Argument | Meaning |
//! | --- | --- |
//! | [`PRINT_FLAG`] | Print mode: Claude Code runs one conversation turn headless and exits. |
//! | [`INPUT_FORMAT_FLAG`] [`STREAM_JSON`] | The user message comes on standard input as stream-json lines. |
//! | [`OUTPUT_FORMAT_FLAG`] [`STREAM_JSON`] | Claude Code writes its messages, tool calls, results and its final result as stream-json lines. |
//! | [`VERBOSE_FLAG`] | Needed with print mode for the stream-json output. |
//! | [`MCP_CONFIG_FLAG`] `<FILE>` | The run-local MCP configuration ([`super::mcp_config`]). |
//! | [`STRICT_MCP_CONFIG_FLAG`] | Claude Code uses the MCP servers of that file only, none of its other configurations. |
//! | [`PERMISSION_MODE_FLAG`] [`MANUAL_MODE`] | Claude Code starts in Manual mode, which asks before a tool that edits files, runs a shell command or reaches the network, whatever permission mode the user's settings choose. |
//! | [`PERMISSION_PROMPT_TOOL_FLAG`] `<TOOL>` | Claude Code asks the permission tool of the Noetaxis MCP server, [`permission_prompt_tool`], before it uses a tool it would otherwise ask about. |
//!
//! A turn that resumes a session adds [`RESUME_FLAG`] followed by the
//! session ID.
//! No other argument is ever passed: in particular no flag or permission
//! mode that skips Claude Code's permission checks or accepts a tool call
//! without asking, and nothing a request of the protocol chose.
//! Without [`PERMISSION_MODE_FLAG`], Claude Code would start in the mode of
//! the user's own settings, such as `auto`, in which it runs tools without
//! asking the permission tool.

use std::ffi::OsString;
use std::path::Path;

/// Print mode.
pub const PRINT_FLAG: &str = "-p";

/// The format of the user message on standard input.
pub const INPUT_FORMAT_FLAG: &str = "--input-format";

/// The format of the output.
pub const OUTPUT_FORMAT_FLAG: &str = "--output-format";

/// The value of both formats: one JSON message per line.
pub const STREAM_JSON: &str = "stream-json";

/// The verbose output stream-json needs in print mode.
pub const VERBOSE_FLAG: &str = "--verbose";

/// The MCP configuration file of the turn.
pub const MCP_CONFIG_FLAG: &str = "--mcp-config";

/// Only the MCP servers of [`MCP_CONFIG_FLAG`].
pub const STRICT_MCP_CONFIG_FLAG: &str = "--strict-mcp-config";

/// The permission mode of the turn, which takes precedence over the mode
/// the user's settings choose.
pub const PERMISSION_MODE_FLAG: &str = "--permission-mode";

/// The permission mode that asks before every tool it does not exempt:
/// Manual, which `claude --help` lists among the choices of
/// [`PERMISSION_MODE_FLAG`].
pub const MANUAL_MODE: &str = "manual";

/// The MCP tool Claude Code asks for a tool permission.
pub const PERMISSION_PROMPT_TOOL_FLAG: &str = "--permission-prompt-tool";

/// The session a turn resumes.
pub const RESUME_FLAG: &str = "--resume";

/// The name of the Noetaxis MCP server in the MCP configuration; Claude
/// Code names its tools `mcp__<SERVER>__<TOOL>`.
pub const MCP_SERVER_NAME: &str = "noetaxis";

/// The tool of the Noetaxis MCP server that answers Claude Code's
/// permission requests.
///
/// `noetaxis mcp` declares a tool of this name only when it is bound to an
/// Agent block with the `--agent-block` flag the MCP configuration passes
/// it; the daemon cannot share the name with the CLI's crate, so the
/// `noetaxis-cli` test tests/daemon_agent_permissions.rs checks it end to
/// end, the fake calling the tool this module names through the server the
/// configuration launches.
pub const PERMISSION_TOOL: &str = "permission_prompt";

/// The name Claude Code gives the permission tool:
/// `mcp__noetaxis__permission_prompt`.
pub fn permission_prompt_tool() -> String {
    format!("mcp__{MCP_SERVER_NAME}__{PERMISSION_TOOL}")
}

/// The arguments of a turn whose MCP configuration is the file `mcp_config`,
/// resuming the Claude Code session `resume` when given; see the module
/// documentation.
pub fn arguments(mcp_config: &Path, resume: Option<&str>) -> Vec<OsString> {
    let mut arguments: Vec<OsString> = [
        PRINT_FLAG,
        INPUT_FORMAT_FLAG,
        STREAM_JSON,
        OUTPUT_FORMAT_FLAG,
        STREAM_JSON,
        VERBOSE_FLAG,
        MCP_CONFIG_FLAG,
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    arguments.push(mcp_config.as_os_str().to_owned());
    arguments.push(OsString::from(STRICT_MCP_CONFIG_FLAG));
    arguments.push(OsString::from(PERMISSION_MODE_FLAG));
    arguments.push(OsString::from(MANUAL_MODE));
    arguments.push(OsString::from(PERMISSION_PROMPT_TOOL_FLAG));
    arguments.push(OsString::from(permission_prompt_tool()));
    if let Some(session_id) = resume {
        arguments.push(OsString::from(RESUME_FLAG));
        arguments.push(OsString::from(session_id));
    }
    arguments
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(arguments: &[OsString]) -> Vec<&str> {
        arguments
            .iter()
            .map(|argument| argument.to_str().unwrap())
            .collect()
    }

    #[test]
    fn a_first_turn_passes_the_documented_flags_in_order() {
        let arguments = arguments(Path::new("/state/agent-runs/blk_a.mcp.json"), None);
        assert_eq!(
            texts(&arguments),
            [
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--mcp-config",
                "/state/agent-runs/blk_a.mcp.json",
                "--strict-mcp-config",
                "--permission-mode",
                "manual",
                "--permission-prompt-tool",
                "mcp__noetaxis__permission_prompt",
            ]
        );
    }

    #[test]
    fn a_resumed_turn_adds_the_resume_flag_and_the_session_id_last() {
        let first = arguments(Path::new("/s/c.json"), None);
        let resumed = arguments(Path::new("/s/c.json"), Some("6e1f0a2b-3c4d"));
        let resumed = texts(&resumed);
        assert_eq!(resumed[..resumed.len() - 2], texts(&first));
        assert_eq!(resumed[resumed.len() - 2..], ["--resume", "6e1f0a2b-3c4d"]);
    }

    #[test]
    fn every_turn_pins_the_manual_permission_mode_once() {
        for resume in [None, Some("6e1f0a2b-3c4d")] {
            let arguments = arguments(Path::new("/s/c.json"), resume);
            let texts = texts(&arguments);
            let modes: Vec<&str> = texts
                .windows(2)
                .filter(|pair| pair[0] == "--permission-mode")
                .map(|pair| pair[1])
                .collect();
            assert_eq!(modes, ["manual"]);
            assert!(
                !texts
                    .iter()
                    .any(|text| text.starts_with("--permission-mode="))
            );
        }
    }
}
