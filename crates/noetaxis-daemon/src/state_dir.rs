//! The daemon's state directory: where it is, how it is created and who may
//! use it.
//!
//! The state directory holds the workspace store and the daemon lock, the
//! [`GRAPHS_DIR`] directory of the graph files of registered sources, the
//! [`TERMINALS_DIR`] directory of the persisted screens of terminals, the
//! [`AGENTS_DIR`] directory of the working directories of Agent blocks, and
//! the [`AGENT_RUNS_DIR`] directory of the MCP configurations of the turns
//! that run.
//! It is chosen, first match wins, by:
//!
//! 1. the `--state-dir` flag of `noetaxisd`;
//! 2. the [`STATE_DIR_VAR`] environment variable, `NOETAXIS_STATE_DIR`;
//! 3. the platform default: `$HOME/Library/Application Support/noetaxis` on
//!    macOS, and `$XDG_STATE_HOME/noetaxis`, else
//!    `$HOME/.local/state/noetaxis`, on Linux and other Unix systems.
//!
//! An empty value counts as absent, and so does an `XDG_STATE_HOME` that is not
//! an absolute path, as the XDG Base Directory specification asks.
//! [`resolve`] is a pure function over these values, so it can be tested
//! without touching the process environment; [`Environment::from_process`]
//! reads them.
//!
//! The directory is created with mode 0700 and the files in it with mode
//! 0600; the mode is set again after creation, so a permissive umask cannot
//! widen it.
//! [`StateDirLock`] is the exclusive lock one daemon holds on
//! [`LOCK_FILE`] for as long as it runs.

use std::ffi::OsString;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions, TryLockError};
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// The environment variable that selects the state directory when the flag
/// is absent.
pub const STATE_DIR_VAR: &str = "NOETAXIS_STATE_DIR";

/// The name of the lock file in the state directory.
pub const LOCK_FILE: &str = "noetaxisd.lock";

/// The name of the state directory under the platform's base directory.
pub const DIR_NAME: &str = "noetaxis";

/// The mode of the state directory: owner only.
pub const DIR_MODE: u32 = 0o700;

/// The mode of every file in the state directory: owner read and write only.
pub const FILE_MODE: u32 = 0o600;

/// The directory of the source graphs in the state directory: one graph
/// file per registered source, named `<SOURCE_ID>.sqlite3`.
pub const GRAPHS_DIR: &str = "graphs";

/// The directory of the terminals in the state directory: one directory
/// per terminal, named by its `blk_` ID, holding its persisted screen; see
/// "Persistence" in [`crate::service::terminals`].
pub const TERMINALS_DIR: &str = "terminals";

/// The directory of the Agent blocks in the state directory: one working
/// directory per Agent block, named by its `blk_` ID, in which every turn of
/// the block runs Claude Code; see "Working directories" in
/// [`crate::agent`].
pub const AGENTS_DIR: &str = "agents";

/// The directory of the run-local MCP configurations in the state
/// directory: one file per running turn, `<BLOCK_ID>-<VERSION>.mcp.json`,
/// removed when the turn ends and swept when the daemon starts; see
/// [`crate::agent::mcp_config`].
pub const AGENT_RUNS_DIR: &str = "agent-runs";

/// Everything that can go wrong with the state directory.
#[derive(Debug, thiserror::Error)]
pub enum StateDirError {
    /// The flag or the variable named an empty path.
    #[error("the state directory path is empty")]
    Empty,

    /// No state directory was chosen and the default needs `HOME`, which is
    /// unset or empty.
    #[error(
        "cannot find the default state directory: HOME is not set; \
         choose one with --state-dir or {STATE_DIR_VAR}"
    )]
    NoHome,

    /// A directory or a file could not be created, opened or given its mode.
    #[error("cannot {action} {}: {source}", path.display())]
    Io {
        /// What was being done.
        action: &'static str,
        /// The directory or file at fault.
        path: PathBuf,
        /// The underlying cause.
        #[source]
        source: io::Error,
    },

    /// Another daemon holds the lock of the state directory.
    #[error(
        "another noetaxisd holds the state directory {}",
        state_dir.display()
    )]
    Locked {
        /// The state directory whose lock is held.
        state_dir: PathBuf,
    },
}

/// The platform whose default state directory applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// `$HOME/Library/Application Support/noetaxis`.
    MacOs,
    /// `$XDG_STATE_HOME/noetaxis`, else `$HOME/.local/state/noetaxis`; other
    /// Unix systems follow the same rule.
    Linux,
}

impl Platform {
    /// The platform this binary was built for.
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Linux
        }
    }
}

/// The environment values the state directory is resolved from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Environment {
    /// The value of [`STATE_DIR_VAR`].
    pub state_dir: Option<OsString>,
    /// The value of `HOME`.
    pub home: Option<OsString>,
    /// The value of `XDG_STATE_HOME`.
    pub xdg_state_home: Option<OsString>,
}

impl Environment {
    /// Reads the values from the process environment.
    pub fn from_process() -> Self {
        Self {
            state_dir: std::env::var_os(STATE_DIR_VAR),
            home: std::env::var_os("HOME"),
            xdg_state_home: std::env::var_os("XDG_STATE_HOME"),
        }
    }
}

/// The state directory chosen by `flag`, else by the variable in
/// `environment`, else the default of `platform`.
///
/// The path is returned as given; nothing is read from or created on disk.
pub fn resolve(
    flag: Option<&Path>,
    environment: &Environment,
    platform: Platform,
) -> Result<PathBuf, StateDirError> {
    if let Some(flag) = flag {
        if flag.as_os_str().is_empty() {
            return Err(StateDirError::Empty);
        }
        return Ok(flag.to_path_buf());
    }
    if let Some(value) = non_empty(environment.state_dir.as_ref()) {
        return Ok(PathBuf::from(value));
    }
    if platform == Platform::Linux
        && let Some(xdg) = non_empty(environment.xdg_state_home.as_ref())
        && Path::new(xdg).is_absolute()
    {
        return Ok(Path::new(xdg).join(DIR_NAME));
    }
    let home = Path::new(non_empty(environment.home.as_ref()).ok_or(StateDirError::NoHome)?);
    Ok(match platform {
        Platform::MacOs => home.join("Library/Application Support").join(DIR_NAME),
        Platform::Linux => home.join(".local/state").join(DIR_NAME),
    })
}

fn non_empty(value: Option<&OsString>) -> Option<&OsString> {
    value.filter(|value| !value.is_empty())
}

/// Creates the state directory at `path` with its missing parents, or keeps
/// the existing one, and sets its mode to [`DIR_MODE`].
pub fn create(path: &Path) -> Result<(), StateDirError> {
    DirBuilder::new()
        .recursive(true)
        .mode(DIR_MODE)
        .create(path)
        .map_err(|source| io_error("create the state directory", path, source))?;
    fs::set_permissions(path, Permissions::from_mode(DIR_MODE))
        .map_err(|source| io_error("set the mode of the state directory", path, source))
}

/// Creates the directory `path` inside an existing directory, or keeps the
/// existing one, and sets its mode to [`DIR_MODE`].
///
/// A path that exists and is not a directory is refused.
pub fn create_private_dir(path: &Path) -> Result<(), StateDirError> {
    match DirBuilder::new().mode(DIR_MODE).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(source) => return Err(io_error("create the directory", path, source)),
    }
    let metadata = fs::symlink_metadata(path)
        .map_err(|source| io_error("read the metadata of", path, source))?;
    if !metadata.is_dir() {
        return Err(io_error(
            "use the directory",
            path,
            io::Error::new(io::ErrorKind::NotADirectory, "not a directory"),
        ));
    }
    fs::set_permissions(path, Permissions::from_mode(DIR_MODE))
        .map_err(|source| io_error("set the mode of", path, source))
}

/// Opens the file at `path` for reading and writing, creating it empty when
/// it does not exist, and sets its mode to [`FILE_MODE`].
///
/// An existing file keeps its content.
pub fn create_private_file(path: &Path) -> Result<File, StateDirError> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(FILE_MODE)
        .open(path)
        .map_err(|source| io_error("create the file", path, source))?;
    restrict(path)?;
    Ok(file)
}

/// Sets the mode of the existing file at `path` to [`FILE_MODE`].
pub fn restrict(path: &Path) -> Result<(), StateDirError> {
    fs::set_permissions(path, Permissions::from_mode(FILE_MODE))
        .map_err(|source| io_error("set the mode of", path, source))
}

/// The exclusive lock of a state directory, held by one daemon until it is
/// dropped.
///
/// The lock is an advisory lock on [`LOCK_FILE`], taken with
/// [`File::try_lock`]; it is released when the file is closed, so also when
/// the process ends, however it ends.
/// The lock file itself is left in place.
#[derive(Debug)]
pub struct StateDirLock {
    state_dir: PathBuf,
    _file: File,
}

impl StateDirLock {
    /// Takes the lock of the existing state directory `state_dir`, creating
    /// its lock file with mode [`FILE_MODE`] when needed.
    ///
    /// When another holder has it, this fails at once with
    /// [`StateDirError::Locked`] instead of waiting.
    pub fn acquire(state_dir: &Path) -> Result<Self, StateDirError> {
        let path = state_dir.join(LOCK_FILE);
        let file = create_private_file(&path)?;
        match file.try_lock() {
            Ok(()) => Ok(Self {
                state_dir: state_dir.to_path_buf(),
                _file: file,
            }),
            Err(TryLockError::WouldBlock) => Err(StateDirError::Locked {
                state_dir: state_dir.to_path_buf(),
            }),
            Err(TryLockError::Error(source)) => Err(io_error("lock", &path, source)),
        }
    }

    /// The state directory this lock holds.
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }
}

fn io_error(action: &'static str, path: &Path, source: io::Error) -> StateDirError {
    StateDirError::Io {
        action,
        path: path.to_path_buf(),
        source,
    }
}
