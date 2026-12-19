//! The Claude Code process of a turn: its executable, its environment, and
//! the child over pipes that the daemon starts, stops and reaps.
//!
//! # The executable
//!
//! [`resolve_executable`] turns the daemon's Claude Code setting into the
//! absolute path the process runs: a path with a directory is made
//! absolute against the daemon's working directory, and a bare name is
//! looked up in the absolute directories of the daemon's `PATH`, in order,
//! for a regular file with an execute bit.
//! It is resolved when each turn starts, so a Claude Code installed or
//! updated while the daemon runs is the one the next turn runs.
//!
//! # The environment
//!
//! The process inherits nothing: its environment is cleared, then given
//! each variable of [`ALLOWED_VARS`] that the daemon has, with the daemon's
//! value ([`environment`]): the home directory and the search path Claude
//! Code needs to find its own configuration and its tools, the user's
//! names, the temporary directory, the locale and the time zone, and
//! `CLAUDE_CONFIG_DIR`, the location of Claude Code's configuration when the
//! user chose one.
//! None of them holds a credential of the daemon: the local token, a
//! device's credential and a source's password are never given, and a
//! variable of the list that a registered source names as its password's
//! variable is left out.
//! In particular no variable that authenticates Claude Code itself is
//! forwarded: Claude Code uses the login it keeps.
//!
//! # The child
//!
//! [`AgentProcess::spawn`] starts the executable with the turn's arguments
//! in the block's working directory, with its standard input, output and
//! error as pipes, as the leader of a new process group, so the process
//! and the processes it starts, such as its MCP servers, are stopped
//! together.
//! It is spawned under the guard the terminals' spawns hold, so neither a
//! terminal's child nor the process keeps a descriptor of the other (see
//! "Descriptors and fork" in [`crate::terminal::pty`]).
//! The child is killed if its [`AgentProcess`] is dropped before it was
//! reaped.
//! [`AgentProcess::kill`] sends `SIGKILL` to the whole group while the
//! leader is not reaped yet, so the group's ID cannot have been reused, and
//! then reaps it; [`AgentProcess::wait`] reaps a process that ends by
//! itself.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::PoisonError;

use rustix::process::{Pid, Signal, kill_process_group};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};

use crate::terminal::pty::{SPAWNING, close_inherited_on_exec};

/// The variables of the daemon's environment a Claude Code process gets,
/// when the daemon has them; see "The environment" in the module
/// documentation.
pub const ALLOWED_VARS: &[&str] = &[
    "HOME",
    "PATH",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "LC_MESSAGES",
    "TZ",
    "CLAUDE_CONFIG_DIR",
];

/// Why a Claude Code process could not be started.
#[derive(Debug, thiserror::Error)]
pub enum SpawnError {
    /// The bare name was found in no directory of `PATH`.
    #[error("cannot start Claude Code: {name} is not an executable file on PATH")]
    NotFound {
        /// The name looked up.
        name: String,
    },
    /// The executable could not be started.
    #[error("cannot start Claude Code: {0}")]
    Io(#[from] io::Error),
}

/// The absolute path of the Claude Code executable `program`, looked up in
/// `path`, the daemon's `PATH`, when it is a bare name; see "The
/// executable" in the module documentation.
pub fn resolve_executable(program: &Path, path: Option<&OsStr>) -> Result<PathBuf, SpawnError> {
    let bare = program.components().count() == 1 && !program.is_absolute();
    if !bare {
        return Ok(std::path::absolute(program)?);
    }
    path.into_iter()
        .flat_map(std::env::split_paths)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(program))
        .find(|candidate| is_executable(candidate))
        .ok_or_else(|| SpawnError::NotFound {
            name: program.display().to_string(),
        })
}

/// Whether `path` is a regular file with an execute bit.
fn is_executable(path: &Path) -> bool {
    fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

/// The environment of a Claude Code process: each variable of
/// [`ALLOWED_VARS`] that `daemon` answers a value for and that `excluded`
/// does not name, in the order of the list.
pub fn environment(
    daemon: impl Fn(&str) -> Option<OsString>,
    excluded: &HashSet<String>,
) -> Vec<(OsString, OsString)> {
    ALLOWED_VARS
        .iter()
        .filter(|name| !excluded.contains(**name))
        .filter_map(|name| daemon(name).map(|value| (OsString::from(name), value)))
        .collect()
}

/// What starts a Claude Code process.
#[derive(Debug, Clone)]
pub struct Launch {
    /// The absolute path of the executable.
    pub program: PathBuf,
    /// Its arguments, from [`super::args::arguments`].
    pub args: Vec<OsString>,
    /// Its whole environment, from [`environment`].
    pub env: Vec<(OsString, OsString)>,
    /// Its working directory.
    pub working_directory: PathBuf,
}

/// A running Claude Code process.
#[derive(Debug)]
pub struct AgentProcess {
    child: Child,
}

impl AgentProcess {
    /// Starts `launch`; see "The child" in the module documentation.
    ///
    /// It must be called within a Tokio runtime.
    pub fn spawn(launch: &Launch) -> Result<Self, SpawnError> {
        // Under the guard of the terminals' spawns, so no descriptor of a
        // terminal or of this process is without `FD_CLOEXEC` while the
        // other forks, and with every inherited descriptor marked
        // `FD_CLOEXEC` first; see "Descriptors and fork" in
        // [`crate::terminal::pty`]. The guard protects no data, so a panic
        // while another spawn held it leaves nothing inconsistent.
        let _spawning = SPAWNING.lock().unwrap_or_else(PoisonError::into_inner);
        close_inherited_on_exec();
        let child = Command::new(&launch.program)
            .args(&launch.args)
            .env_clear()
            .envs(launch.env.iter().map(|(name, value)| (name, value)))
            .current_dir(&launch.working_directory)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()?;
        Ok(Self { child })
    }

    /// The pipe of its standard input, once.
    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.stdin.take()
    }

    /// The pipe of its standard output, once.
    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }

    /// The pipe of its standard error, once.
    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.stderr.take()
    }

    /// Waits for the process to end and reaps it.
    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        self.child.wait().await
    }

    /// Kills the process and every process of its group with `SIGKILL`,
    /// unless it was reaped already, and reaps it.
    pub async fn kill(&mut self) -> io::Result<ExitStatus> {
        self.abort();
        self.child.wait().await
    }

    /// Sends `SIGKILL` to the process and every process of its group, unless
    /// it was reaped already, without reaping it; a process dropped after
    /// this is reaped by Tokio in the background.
    pub fn abort(&mut self) {
        // `id` is `None` once the process was reaped, when its group's ID may
        // belong to another process.
        if let Some(pid) = self.child.id() {
            let group = i32::try_from(pid).ok().and_then(Pid::from_raw);
            let killed = group.map(|group| kill_process_group(group, Signal::KILL));
            if !matches!(killed, Some(Ok(()))) {
                // The leader itself is still killed, and its reap answers how
                // it ended.
                let _ = self.child.start_kill();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::env;

    use super::*;

    #[test]
    fn the_environment_holds_the_allowed_variables_the_daemon_has_and_nothing_else() {
        let daemon = |name: &str| match name {
            "HOME" => Some(OsString::from("/home/u")),
            "PATH" => Some(OsString::from("/usr/bin:/bin")),
            "LANG" => Some(OsString::from("C.UTF-8")),
            "CLAUDE_CONFIG_DIR" => Some(OsString::from("/cfg")),
            "NOETAXIS_TOKEN" | "ANTHROPIC_API_KEY" => Some(OsString::from("secret")),
            _ => None,
        };
        let env = environment(daemon, &HashSet::new());
        let names: Vec<&str> = env.iter().map(|(name, _)| name.to_str().unwrap()).collect();
        assert_eq!(names, ["HOME", "PATH", "LANG", "CLAUDE_CONFIG_DIR"]);
        assert!(env.iter().all(|(_, value)| value != "secret"));

        let excluded: HashSet<String> = ["LANG".to_owned(), "OTHER".to_owned()].into();
        let env = environment(daemon, &excluded);
        let names: Vec<&str> = env.iter().map(|(name, _)| name.to_str().unwrap()).collect();
        assert_eq!(names, ["HOME", "PATH", "CLAUDE_CONFIG_DIR"]);
    }

    #[test]
    fn a_bare_name_is_looked_up_on_the_path_and_a_path_is_made_absolute() {
        let sh = resolve_executable(Path::new("sh"), Some(OsStr::new("relative:/bin:/usr/bin")))
            .unwrap();
        assert!(sh.is_absolute() && sh.ends_with("sh"), "{}", sh.display());
        assert!(matches!(
            resolve_executable(
                Path::new("no-such-claude-anywhere"),
                Some(OsStr::new("/bin:/usr/bin"))
            ),
            Err(SpawnError::NotFound { name }) if name == "no-such-claude-anywhere"
        ));
        assert!(matches!(
            resolve_executable(Path::new("sh"), None),
            Err(SpawnError::NotFound { .. })
        ));
        assert_eq!(
            resolve_executable(Path::new("/opt/claude"), None).unwrap(),
            PathBuf::from("/opt/claude")
        );
        assert_eq!(
            resolve_executable(Path::new("bin/claude"), None).unwrap(),
            env::current_dir().unwrap().join("bin/claude")
        );
    }
}
