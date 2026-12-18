//! The run-local MCP configuration of a turn: the file Claude Code reads
//! with `--mcp-config`, which names the Noetaxis MCP server of the block.
//!
//! The file is `<runs-dir>/<BLOCK_ID>-<VERSION>.mcp.json`, where the runs
//! directory is [`AGENT_RUNS_DIR`](crate::state_dir::AGENT_RUNS_DIR) in the
//! daemon's state directory, created owner-only (0700), and the version is
//! the block's when its turn started, so each turn has a file of its own and
//! the end of one turn never removes the file of the next; the file is
//! written with mode 0600 before the turn's process starts and removed when
//! its [`McpConfigFile`] is dropped, once the turn ended.
//! [`sweep`] removes every entry of the runs directory when the daemon
//! starts, so a file a killed daemon left behind does not outlive it.
//!
//! Its one server, [`MCP_SERVER_NAME`], is a stdio server that runs
//!
//! ```text
//! <noetaxis> mcp --state-dir <STATE_DIR> --workspace <WORKSPACE_ID> \
//!     --session <SESSION_ID> --agent-block <BLOCK_ID>
//! ```
//!
//! with absolute paths, bound to the block's workspace and session and
//! naming the block.
//! It holds no secret: the MCP server finds the daemon and reads its local
//! token from the state directory, as `noetaxis mcp` always does.

use std::fs::{self, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::args::MCP_SERVER_NAME;
use crate::state_dir::{self, FILE_MODE};

/// The suffix of the name of a turn's MCP configuration file.
pub const CONFIG_SUFFIX: &str = ".mcp.json";

/// The flag of `noetaxis mcp` that names the Agent block.
pub const AGENT_BLOCK_FLAG: &str = "--agent-block";

/// The Noetaxis MCP server of one Agent block.
#[derive(Debug, Clone, Copy)]
pub struct McpServer<'a> {
    /// The `noetaxis` executable.
    pub noetaxis: &'a Path,
    /// The daemon's state directory, absolute.
    pub state_dir: &'a Path,
    /// The block's workspace.
    pub workspace_id: &'a str,
    /// The block's session.
    pub session_id: &'a str,
    /// The block.
    pub block_id: &'a str,
    /// The block's version when its turn started, which names the file.
    pub block_version: u64,
}

impl McpServer<'_> {
    /// The configuration document: `{"mcpServers": {"noetaxis": {...}}}`.
    ///
    /// A path that is not UTF-8 cannot be written in JSON and is refused.
    pub fn document(&self) -> io::Result<Value> {
        let text = |path: &Path| {
            path.to_str().map(str::to_owned).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("the path {} is not UTF-8", path.display()),
                )
            })
        };
        Ok(json!({
            "mcpServers": {
                MCP_SERVER_NAME: {
                    "type": "stdio",
                    "command": text(self.noetaxis)?,
                    "args": [
                        "mcp",
                        "--state-dir", text(self.state_dir)?,
                        "--workspace", self.workspace_id,
                        "--session", self.session_id,
                        AGENT_BLOCK_FLAG, self.block_id,
                    ],
                },
            },
        }))
    }
}

/// A turn's MCP configuration file, removed when dropped.
#[derive(Debug)]
pub struct McpConfigFile {
    path: PathBuf,
}

impl McpConfigFile {
    /// Writes the configuration of `server` to its file in the runs
    /// directory `runs_dir`, creating the directory owner-only when needed;
    /// it blocks.
    pub fn write(runs_dir: &Path, server: &McpServer<'_>) -> io::Result<Self> {
        let document = server.document()?;
        state_dir::create_private_dir(runs_dir).map_err(io::Error::other)?;
        let path = runs_dir.join(format!(
            "{}-{}{CONFIG_SUFFIX}",
            server.block_id, server.block_version
        ));
        // From here on, a failure removes what was written.
        let file = Self { path };
        let mut handle = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(FILE_MODE)
            .open(&file.path)?;
        fs::set_permissions(&file.path, Permissions::from_mode(FILE_MODE))?;
        handle.write_all(document.to_string().as_bytes())?;
        handle.write_all(b"\n")?;
        handle.sync_all()?;
        Ok(file)
    }

    /// Where the file is.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for McpConfigFile {
    fn drop(&mut self) {
        // A file already gone is what removing it asks for; one that cannot
        // be removed is removed by the sweep of the next start.
        let _ = fs::remove_file(&self.path);
    }
}

/// Removes every entry of the runs directory `runs_dir` and answers how many
/// it removed; a missing directory has none. It blocks.
pub fn sweep(runs_dir: &Path) -> io::Result<usize> {
    let entries = match fs::read_dir(runs_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    let mut removed = 0;
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            fs::remove_dir_all(&path)?;
        } else {
            fs::remove_file(&path)?;
        }
        removed += 1;
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_document_names_one_stdio_server_bound_to_the_block() {
        let document = McpServer {
            noetaxis: Path::new("/opt/bin/noetaxis"),
            state_dir: Path::new("/var/state"),
            workspace_id: "ws_a",
            session_id: "ses_b",
            block_id: "blk_c",
            block_version: 3,
        }
        .document()
        .unwrap();
        assert_eq!(
            document,
            json!({"mcpServers": {"noetaxis": {
                "type": "stdio",
                "command": "/opt/bin/noetaxis",
                "args": [
                    "mcp", "--state-dir", "/var/state", "--workspace", "ws_a",
                    "--session", "ses_b", "--agent-block", "blk_c",
                ],
            }}})
        );
    }
}
