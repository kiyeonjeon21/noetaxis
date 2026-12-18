//! `noetaxisd`, the noetaxis daemon.

#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::todo,
        clippy::unimplemented,
        clippy::unreachable
    )
)]

use std::error::Error;
use std::io::{self, BufRead, Write};
use std::net::SocketAddr;
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::str::FromStr;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use clap::{ArgGroup, CommandFactory, Parser, Subcommand};
use noetaxis_daemon::agent::{
    self as adapter, CLAUDE_CODE_VAR, Executables, NOETAXIS_EXECUTABLE_VAR,
};
use noetaxis_daemon::artifact::{
    self, ArtifactDir, Caps, MAX_BYTES_VAR, MAX_ROWS_VAR, SweepReport, WORKSPACE_QUOTA_VAR,
};
use noetaxis_daemon::control::{self, Command};
use noetaxis_daemon::execution::{ExecutionHost, Limits};
use noetaxis_daemon::export;
use noetaxis_daemon::id::{DeviceId, SessionId, SourceId, WorkspaceId};
use noetaxis_daemon::local_auth::{self, LocalToken};
use noetaxis_daemon::logging::{self, LOG_LEVEL_VAR, LogLevel, Redactor};
use noetaxis_daemon::secret::{self, BackendKind, Resolver, SECRET_BACKEND_VAR};
use noetaxis_daemon::service::{
    DEFAULT_EVENT_RETENTION, DEFAULT_TERMINAL_SCROLLBACK_BYTES, EVENT_BUFFER, EVENT_BUFFER_VAR,
    EVENT_RETENTION_VAR, QueryHost, Resumed, Service, SourceHost, Swept,
    TERMINAL_SCROLLBACK_BYTES_VAR, agents, terminals,
};
use noetaxis_daemon::state_dir::{self, Environment, Platform, StateDirLock};
use noetaxis_daemon::store::Store;
use noetaxis_daemon::tls_identity::TlsIdentity;
use noetaxis_daemon::transport::{self, Listener, RemoteListener};
use noetaxis_protocol::remote::{EnrollmentPayload, REMOTE_ADDRESS_FILE};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::oneshot;

/// How long `run` waits, once the service shut down, for the tasks and
/// blocking threads of its runtime to end before it exits anyway.
const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// The noetaxis daemon.
///
/// `noetaxisd run` runs the daemon in the foreground on its state directory.
/// The workspace, session, device, backup and export commands work on the
/// store of the state directory, also while a daemon runs on it; restore
/// fills a new state directory from an export. Run without a command,
/// noetaxisd prints this help and starts nothing.
#[derive(Debug, Parser)]
#[command(name = "noetaxisd", version)]
struct Cli {
    /// The state directory, which holds the store and the daemon lock.
    ///
    /// Without this flag, the NOETAXIS_STATE_DIR environment variable selects
    /// it; the flag wins when both are set. Without either, the default is
    /// $HOME/Library/Application Support/noetaxis on macOS, and
    /// $XDG_STATE_HOME/noetaxis, else $HOME/.local/state/noetaxis, on Linux.
    /// The directory is created owner-only (0700) and its files 0600.
    #[arg(long, global = true, value_name = "DIR")]
    state_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Runs the daemon in the foreground until SIGTERM or SIGINT stops it.
    ///
    /// It creates and locks the state directory, opens and migrates the
    /// store, records every query a killed daemon left queued or running as
    /// interrupted (it never runs one again), records every terminal a
    /// killed daemon left running as interrupted (it starts no process for
    /// it and signals none), removes every file of the terminals directory
    /// that no terminal names, records every Agent block a killed daemon left
    /// running as interrupted (it starts no Claude Code for it) and removes
    /// the MCP configurations of its turns, denies by its timeout every
    /// pending approval whose deadline passed while no daemon ran (every
    /// other one stays pending until its deadline, and none is approved),
    /// removes every file of the artifacts directory that no artifact record
    /// points at, listens for local clients of the session protocol on a
    /// loopback address, writes that address and a new local token to the
    /// owner-only files listen-address and local-token in the state
    /// directory, then prints the readiness line `noetaxisd ready
    /// listen=<HOST:PORT> state-dir=<DIR>` on stdout. A recorded artifact whose file is missing or unreadable stops
    /// it before the readiness line, naming the artifact. A second daemon on
    /// the same state directory fails at once. Every client request must
    /// carry the token as `Authorization: Bearer <TOKEN>`.
    ///
    /// On SIGTERM or SIGINT it stops gracefully: it refuses new work with
    /// shutting_down and stops listening, records every running or queued
    /// query as interrupted, persists the screen of every running terminal,
    /// kills and reaps its process and records it as interrupted, closing
    /// its output streams with the reason going_away, kills and reaps the
    /// Claude Code process of every Agent block whose turn runs and records
    /// the block as interrupted, leaves every pending
    /// approval pending, sends each event stream every committed event and
    /// closes it with the reason going_away, removes the listen-address and
    /// local-token files, and
    /// exits with status 0; a second signal during the shutdown changes
    /// nothing. While it runs, it also reads one
    /// command per line on stdin (`workspace create <NAME>`, `workspace
    /// rename <ID> <NAME>`, `session create <WORKSPACE_ID>`, `session close
    /// <ID>`) and answers each with `ok <ID> seq=<N>` or `error: <MESSAGE>` on
    /// stdout once the store committed it. The end of stdin does not stop it.
    ///
    /// With --remote-listen it also listens for enrolled devices on another
    /// machine, over TLS only, and prints `noetaxisd remote
    /// listen=<HOST:PORT> fingerprint=<SHA256>` right before the readiness
    /// line.
    ///
    /// Clients create terminal blocks: the daemon runs each one's process on
    /// a pseudo-terminal of its own, with only the environment variables the
    /// client names and TERM, keeps its screen whether or not a client is
    /// attached, and persists that screen in the terminals directory of the
    /// state directory.
    ///
    /// Clients create Agent blocks: each turn of one is a Claude Code
    /// process the daemon runs headless with --print and stream-json input
    /// and output, with an MCP configuration of its own that names `noetaxis
    /// mcp` for the block, in the agent-runs directory of the state
    /// directory, and with only the variables HOME, PATH, USER, LOGNAME,
    /// SHELL, TMPDIR, LANG, LC_ALL, LC_CTYPE, LC_MESSAGES, TZ and
    /// CLAUDE_CONFIG_DIR of the daemon's environment. The daemon records
    /// what Claude Code writes as the block's transcript; it never passes a
    /// flag that skips Claude Code's permission checks and never reads or
    /// writes Claude Code's own configuration.
    ///
    /// It writes its log on stderr, one JSON object per line with the keys
    /// timestamp (RFC 3339, UTC), level, target, message and fields (the
    /// record's other fields by name). Every line is redacted first: each
    /// secret the daemon holds, such as the local token or a source
    /// password, plain or percent-encoded, and the userinfo of any URL, is
    /// replaced by [REDACTED]. At the default level, a run that hits no
    /// warning writes nothing on stderr.
    Run {
        /// The loopback address to listen on; port 0 lets the operating
        /// system choose a free port. A non-loopback address is refused.
        #[arg(long, value_name = "ADDR", default_value = "127.0.0.1:0")]
        listen: SocketAddr,

        /// The address of the remote listener, for enrolled devices on
        /// other machines, such as 0.0.0.0:7443; port 0 lets the operating
        /// system choose a free port. Without it there is no remote
        /// listener.
        ///
        /// Every connection on it speaks TLS with the daemon's self-signed
        /// certificate, which the first use creates in the state directory
        /// with its key (tls-key.pem, 0600) and every later start reads
        /// back, so its fingerprint stays the same. Every request but the
        /// negotiation and the enrollment must carry an enrolled device's
        /// credential as `Authorization: Device <DEVICE_ID>.<SECRET>`,
        /// whatever the client's address; the local token is not accepted
        /// there. Neither TLS nor the device check can be turned off. The
        /// daemon writes the bound address to the owner-only file
        /// remote-address in the state directory, removed when it stops,
        /// and prints `noetaxisd remote listen=<HOST:PORT>
        /// fingerprint=<SHA256>` right before the readiness line. Issue
        /// enrollment tokens with `noetaxisd device token`; with an
        /// unspecified address such as 0.0.0.0, its payload names no
        /// address, and the device gives one it reaches with --address.
        #[arg(long, value_name = "ADDR")]
        remote_listen: Option<SocketAddr>,

        /// How many of the latest events of each workspace the store keeps;
        /// each write deletes the older events of its workspace.
        ///
        /// A client whose event cursor is older is told to take a new
        /// snapshot. Without this flag, the NOETAXIS_EVENT_RETENTION
        /// environment variable sets it; the default is 100000.
        #[arg(long, value_name = "N")]
        event_retention: Option<NonZeroU64>,

        /// How many events the daemon queues for one event stream.
        ///
        /// A live client that falls this many events behind is disconnected
        /// with the reason slow_consumer. Without this flag, the
        /// NOETAXIS_EVENT_BUFFER environment variable sets it; the default is
        /// 1024.
        #[arg(long, value_name = "N")]
        event_buffer: Option<NonZeroUsize>,

        /// The least severe log records written on stderr: error, warn,
        /// info, debug or trace, the most verbose.
        ///
        /// Without this flag, the NOETAXIS_LOG_LEVEL environment variable
        /// sets it; the default is warn.
        #[arg(long, value_name = "LEVEL")]
        log_level: Option<LogLevel>,

        /// Where the daemon stores the source passwords it is given:
        /// keychain or file.
        ///
        /// keychain is the macOS Keychain, available on macOS only. file
        /// keeps each password in an owner-only (0600) file in the secrets
        /// directory (0700) of the state directory; it needs no desktop
        /// keyring but is weaker, as the password is protected by file
        /// permissions alone. Without this flag, the NOETAXIS_SECRET_BACKEND
        /// environment variable selects it; the default is keychain on macOS
        /// and file elsewhere. keychain on another platform fails at
        /// startup.
        #[arg(long, value_name = "BACKEND")]
        secret_backend: Option<BackendKind>,

        /// The most rows the daemon keeps of one query result.
        ///
        /// A result with more rows is kept up to this many and its artifact
        /// is marked truncated. Without this flag, the
        /// NOETAXIS_ARTIFACT_MAX_ROWS environment variable sets it; the
        /// default is 10000000.
        #[arg(long, value_name = "N")]
        artifact_max_rows: Option<NonZeroU64>,

        /// The most bytes the file of one query result takes.
        ///
        /// A larger result is kept up to the rows that fit and its artifact
        /// is marked truncated. Without this flag, the
        /// NOETAXIS_ARTIFACT_MAX_BYTES environment variable sets it; the
        /// default is 1073741824 (1 GiB).
        #[arg(long, value_name = "BYTES")]
        artifact_max_bytes: Option<NonZeroU64>,

        /// The most bytes the artifacts of one workspace take together.
        ///
        /// A query whose artifact would pass it fails with quota_exceeded
        /// and keeps nothing; deleting an artifact frees its bytes. Without
        /// this flag, the NOETAXIS_WORKSPACE_QUOTA_BYTES environment
        /// variable sets it; the default is 10737418240 (10 GiB).
        #[arg(long, value_name = "BYTES")]
        workspace_quota_bytes: Option<NonZeroU64>,

        /// The most bytes of history one terminal keeps.
        ///
        /// It bounds the rows of history a terminal's emulator keeps above
        /// its screen and the output the daemon keeps in memory to replay to
        /// a client that follows the terminal from an earlier offset; older
        /// history is dropped, and the terminal's status tells how much. A
        /// terminal created with a lower cap keeps that one. Without this
        /// flag, the NOETAXIS_TERMINAL_SCROLLBACK_BYTES environment variable
        /// sets it; the default is 4194304 (4 MiB).
        #[arg(long, value_name = "BYTES")]
        terminal_scrollback_bytes: Option<NonZeroU64>,

        /// The Claude Code executable the turns of Agent blocks run: a path,
        /// or a name looked up on PATH when each turn starts.
        ///
        /// No request of a client chooses it. Without this flag, the
        /// NOETAXIS_CLAUDE_CODE environment variable sets it; the default is
        /// claude, looked up on PATH. A turn whose executable cannot be found
        /// or started is refused with agent_spawn_failed and records
        /// nothing.
        #[arg(long, value_name = "PATH")]
        claude_code: Option<PathBuf>,

        /// The noetaxis executable the MCP configuration of each Agent block
        /// names, which Claude Code starts as `noetaxis mcp` for the block.
        ///
        /// No request of a client chooses it. Without this flag, the
        /// NOETAXIS_EXECUTABLE environment variable sets it; the default is
        /// the noetaxis beside this noetaxisd.
        #[arg(long, value_name = "PATH")]
        noetaxis_executable: Option<PathBuf>,
    },

    /// Prints the state directory and exits, without creating it or starting
    /// a daemon.
    StateDir,

    /// Creates, lists, renames and shows workspaces.
    #[command(subcommand)]
    Workspace(WorkspaceCommand),

    /// Creates, lists and closes the sessions of a workspace.
    #[command(subcommand)]
    Session(SessionCommand),

    /// Issues enrollment tokens for remote devices, lists the enrolled
    /// devices, revokes one, and grants and revokes remote terminal input.
    ///
    /// A device on another machine enrolls with a token over the TLS remote
    /// listener and from then on authenticates with the device ID and secret
    /// it was given; the store keeps only a hash of each token and secret.
    /// No device holds the terminal input grant until an administrator
    /// grants it here. These commands work on the store, also while a
    /// daemon runs on it.
    #[command(subcommand)]
    Device(DeviceCommand),

    /// Writes a consistent copy of the store to the new file DEST (mode
    /// 0600), also while a daemon runs.
    ///
    /// Placed as store.sqlite3 in an empty state directory, the copy is a
    /// store again.
    Backup {
        /// The backup file; it must not exist or be empty.
        dest: PathBuf,
    },

    /// Writes a portable export of the state directory to the directory
    /// DEST, also while a daemon runs and commits, and prints `ok <DEST>`.
    ///
    /// DEST is created owner-only (0700). The export holds a consistent copy
    /// of the store, DEST/store.sqlite3, and the file of every artifact that
    /// copy records, in DEST/artifacts/, each file owner-only (0600) and
    /// synced. It holds nothing else: no source password or other secret,
    /// no local token, no listen address, no lock and no graph file. When
    /// the running daemon deletes an artifact while the files are copied,
    /// the export is discarded and taken again from a new copy of the store,
    /// up to 5 times in all; then it fails. A failed export leaves no
    /// partial export behind. Restore it with `noetaxisd --state-dir <DIR>
    /// restore <DEST>`.
    Export {
        /// The export directory; it must not exist or be an empty directory.
        dest: PathBuf,
    },

    /// Restores an export into the state directory, which must not exist or
    /// be empty, and prints `ok <STATE_DIR>`.
    ///
    /// Choose the new state directory with --state-dir. It checks that the
    /// export's store opens and that every artifact it records has a
    /// readable file of the recorded size, then copies the store and those
    /// files with owner-only modes (0700 directories, 0600 files). A failed
    /// restore leaves the state directory as it found it. Then start a
    /// daemon on it with `noetaxisd --state-dir <DIR> run`: it serves the
    /// workspaces, sessions, events, queries and artifacts of the export
    /// with the same IDs and sequence numbers, and records every query the
    /// export holds queued or running as interrupted. The export holds no
    /// source password, so a source whose password the exporting daemon
    /// stored is restored without it.
    Restore {
        /// The export directory `noetaxisd export` wrote.
        export: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
enum WorkspaceCommand {
    /// Creates a workspace and prints `ok <ID> seq=<N>`.
    Create {
        /// Its name; several workspaces may share one.
        name: String,
    },
    /// Prints `workspace <ID> seq=<LAST_SEQ> name=<NAME>` for every
    /// workspace.
    List,
    /// Renames a workspace, keeping its ID, and prints `ok <ID> seq=<N>`, or
    /// `ok <ID> unchanged` when it already has the name.
    Rename {
        /// The workspace ID.
        id: String,
        /// Its new name.
        name: String,
    },
    /// Prints the workspace line, then `session <ID> <open|closed>` for each
    /// of its sessions and `event <SEQ> <KIND> <SUBJECT_ID>` for each of its
    /// events.
    Show {
        /// The workspace ID.
        id: String,
    },
    /// Shows, sets and resets the query policy of a workspace's agent
    /// queries.
    ///
    /// Every agent query of the workspace runs under it: its artifact keeps
    /// at most max_rows rows and max_result_bytes bytes, the lower of these
    /// and the daemon's own artifact caps, and is marked truncated when the
    /// result had more; its statement fails with statement_timeout after
    /// statement_timeout_ms milliseconds; and a source outside the allowed
    /// sources is refused with policy_denied before anything is written. A
    /// workspace without a policy of its own runs under the defaults, 10000
    /// rows, 16777216 bytes, 30000 ms and every source of the workspace.
    /// These commands work on the store, also while a daemon runs on it,
    /// whose next agent query takes the change; no request of the session
    /// protocol changes a policy. Each prints the policy in effect
    /// afterwards: `policy <WORKSPACE_ID> origin=<default|workspace>
    /// max_rows=<N> max_result_bytes=<N> statement_timeout_ms=<N>
    /// sources=<all|none|SOURCE_ID,...>`.
    #[command(subcommand)]
    Policy(PolicyCommand),
    /// Shows, sets and resets the approval settings of a workspace.
    ///
    /// Two settings: timeout_ms, how long an approval waits for a person's
    /// decision before its timeout denies it (a timeout never approves),
    /// and the Claude Code allow list, the tools whose permission requests
    /// are allowed without an approval; every other tool needs one. A
    /// semantic correction always needs an approval, whatever the settings.
    /// A workspace without settings of its own runs under the defaults,
    /// 300000 ms (5 minutes) and no allowed tool. These commands work on the
    /// store, also while a daemon runs on it, whose next request takes the
    /// change; no request of the session protocol changes the settings.
    /// Each prints the settings in effect afterwards: `approvals
    /// <WORKSPACE_ID> origin=<default|workspace> timeout_ms=<N>
    /// claude_code_tools=<none|NAME,...>`.
    #[command(subcommand)]
    Approvals(ApprovalsCommand),
}

#[derive(Debug, Subcommand)]
enum PolicyCommand {
    /// Prints the query policy in effect for a workspace.
    Show {
        /// The workspace ID.
        workspace_id: String,
    },
    /// Sets the limits given, keeping every other limit of the policy in
    /// effect, and prints the new policy.
    ///
    /// At least one flag is required. max_result_bytes is at least 65536,
    /// and statement_timeout_ms at most 86400000 (one day). Each
    /// --allow-source names a source of the workspace; together they
    /// replace the allowed sources.
    #[command(group(
        ArgGroup::new("change")
            .required(true)
            .multiple(true)
            .args([
                "max_rows",
                "max_result_bytes",
                "statement_timeout_ms",
                "allow_source",
                "allow_all_sources",
            ])
    ))]
    Set {
        /// The workspace ID.
        workspace_id: String,
        /// The most rows the artifact of one agent query keeps.
        #[arg(long, value_name = "N")]
        max_rows: Option<NonZeroU64>,
        /// The most bytes the artifact file of one agent query takes.
        #[arg(long, value_name = "BYTES")]
        max_result_bytes: Option<NonZeroU64>,
        /// How long the statement of one agent query may run, in
        /// milliseconds.
        #[arg(long, value_name = "MS")]
        statement_timeout_ms: Option<NonZeroU64>,
        /// A source agent queries may read, `src_...`; repeat it for each
        /// source. Only the sources named are allowed.
        #[arg(long, value_name = "SOURCE_ID", conflicts_with = "allow_all_sources")]
        allow_source: Vec<String>,
        /// Allows every source of the workspace, including those registered
        /// later.
        #[arg(long)]
        allow_all_sources: bool,
    },
    /// Removes the workspace's own policy, so its agent queries run under
    /// the defaults again, and prints the policy in effect.
    Reset {
        /// The workspace ID.
        workspace_id: String,
    },
}

#[derive(Debug, Subcommand)]
enum ApprovalsCommand {
    /// Prints the approval settings in effect for a workspace.
    Show {
        /// The workspace ID.
        workspace_id: String,
    },
    /// Sets the settings given, keeping the other one, and prints the new
    /// settings.
    ///
    /// At least one flag is required. timeout_ms is from 100 to 86400000
    /// (one day). Each --allow-tool names a Claude Code tool, such as Read
    /// or mcp__github__create_issue: 1 to 128 ASCII letters, digits, `_`,
    /// `-` and `.`; together they replace the allow list, of at most 64
    /// tools.
    #[command(group(
        ArgGroup::new("change")
            .required(true)
            .multiple(true)
            .args(["timeout_ms", "allow_tool", "no_allowed_tools"])
    ))]
    Set {
        /// The workspace ID.
        workspace_id: String,
        /// How long an approval waits for a decision, in milliseconds,
        /// before its timeout denies it.
        #[arg(long, value_name = "N")]
        timeout_ms: Option<u64>,
        /// A Claude Code tool allowed without an approval; repeat it for
        /// each tool. Only the tools named are allowed.
        #[arg(long, value_name = "NAME", conflicts_with = "no_allowed_tools")]
        allow_tool: Vec<String>,
        /// Empties the allow list, so every Claude Code tool needs an
        /// approval.
        #[arg(long)]
        no_allowed_tools: bool,
    },
    /// Removes the workspace's own settings, so it runs under the defaults
    /// again, and prints the settings in effect.
    Reset {
        /// The workspace ID.
        workspace_id: String,
    },
}

#[derive(Debug, Subcommand)]
enum SessionCommand {
    /// Creates an open session in a workspace and prints `ok <ID> seq=<N>`.
    Create {
        /// The workspace ID.
        workspace_id: String,
    },
    /// Prints `session <ID> <open|closed>` for every session of a workspace,
    /// closed ones included.
    List {
        /// The workspace ID.
        workspace_id: String,
    },
    /// Closes an open session, which stays recorded as closed, and prints
    /// `ok <ID> seq=<N>`.
    Close {
        /// The session ID.
        id: String,
    },
}

#[derive(Debug, Subcommand)]
enum DeviceCommand {
    /// Issues a single-use enrollment token and prints the enrollment
    /// payload, one line to hand to the device.
    ///
    /// The line is `noetaxis-enroll/1/<TOKEN>/<FINGERPRINT>[/<HOST:PORT>]`,
    /// printable ASCII without spaces: the token, the SHA-256 fingerprint of
    /// the remote listener's certificate in lowercase hexadecimal, which the
    /// device pins, and the remote listener's address when a daemon with one
    /// runs on the state directory (its remote-address file exists). An
    /// unspecified address, such as `0.0.0.0:<PORT>` or `[::]:<PORT>`, names
    /// no host another machine can reach, so it is left out with a note on
    /// stderr, and the device gives the address with `noetaxis daemon enroll
    /// --address <HOST>:<PORT>`. The first use of the command creates the
    /// self-signed certificate and its
    /// key in the state directory (the key file is 0600); every later use
    /// and every daemon start reads them back, so the fingerprint stays the
    /// same. The token enrolls one device, before it expires; the store keeps
    /// only its hash, so this line is the only place it is shown. Pass the
    /// line to `noetaxis daemon enroll` on the device.
    Token {
        /// How long the token is valid: a whole number of seconds, such as
        /// 90 or 90s, or of minutes or hours, such as 10m or 2h; at most
        /// 24h, and above zero.
        #[arg(
            long,
            value_name = "DURATION",
            default_value = "10m",
            value_parser = control::parse_token_lifetime
        )]
        ttl: Duration,
    },
    /// Prints `device <ID> enrolled=<MS> revoked=<MS|->
    /// terminal_input=<granted|none> name=<NAME>` for every enrolled
    /// device, revoked ones included, in the order they enrolled.
    ///
    /// The times are Unix milliseconds; revoked is `-` while the device may
    /// connect. terminal_input is granted while the device holds the
    /// terminal input grant, and none without one or once the device is
    /// revoked. The name comes last, escaped. No secret and no hash is
    /// printed.
    List,
    /// Revokes a device and prints `ok <DEVICE_ID>`.
    ///
    /// The device's next request on the remote listener is refused and a
    /// running daemon closes its open event streams. Revoking a revoked
    /// device changes nothing and prints the same line; an unknown device
    /// ID is an error.
    Revoke {
        /// The device ID, `dev_...`, as `device list` prints it.
        device_id: String,
    },
    /// Grants a device remote terminal input and prints `ok <DEVICE_ID>`.
    ///
    /// Remote terminal input from a device is denied without the grant.
    /// Granting a device that holds it keeps its first grant and prints the
    /// same line; an unknown device ID is an error. A revoked device holds
    /// no grant, whatever was granted.
    GrantTerminalInput {
        /// The device ID, `dev_...`, as `device list` prints it.
        device_id: String,
    },
    /// Revokes a device's terminal input grant and prints `ok <DEVICE_ID>`.
    ///
    /// The device's remote terminal input is denied again. Revoking a grant
    /// the device does not hold changes nothing and prints the same line;
    /// an unknown device ID is an error.
    RevokeTerminalInput {
        /// The device ID, `dev_...`, as `device list` prints it.
        device_id: String,
    },
}

type Failure = Box<dyn Error>;

fn main() -> ExitCode {
    let Cli { state_dir, command } = Cli::parse();
    let Some(command) = command else {
        let help = Cli::command().render_long_help();
        return match write!(io::stdout(), "{help}") {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
    };
    match execute(state_dir.as_deref(), command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // There is nowhere left to report a failure to write to stderr.
            let _ = writeln!(io::stderr(), "{}", control::error_line(&error));
            ExitCode::FAILURE
        }
    }
}

fn execute(flag: Option<&Path>, command: Commands) -> Result<(), Failure> {
    let state_dir = state_dir::resolve(flag, &Environment::from_process(), Platform::current())?;
    match command {
        Commands::Run {
            listen,
            remote_listen,
            event_retention,
            event_buffer,
            log_level,
            secret_backend,
            artifact_max_rows,
            artifact_max_bytes,
            workspace_quota_bytes,
            terminal_scrollback_bytes,
            claude_code,
            noetaxis_executable,
        } => {
            const POSITIVE: &str = "a positive integer";
            let positive = |value: u64| NonZeroU64::new(value).unwrap_or(NonZeroU64::MIN);
            let settings = Settings {
                listen,
                remote_listen,
                event_retention: setting(
                    event_retention,
                    EVENT_RETENTION_VAR,
                    DEFAULT_EVENT_RETENTION,
                    POSITIVE,
                )?,
                event_buffer: setting(event_buffer, EVENT_BUFFER_VAR, EVENT_BUFFER, POSITIVE)?,
                log_level: setting(
                    log_level,
                    LOG_LEVEL_VAR,
                    LogLevel::DEFAULT,
                    "one of error, warn, info, debug, trace",
                )?,
                secret_backend: setting(
                    secret_backend,
                    SECRET_BACKEND_VAR,
                    BackendKind::platform_default(),
                    "keychain or file",
                )?,
                caps: Caps {
                    max_rows: setting(
                        artifact_max_rows,
                        MAX_ROWS_VAR,
                        positive(artifact::DEFAULT_MAX_ROWS),
                        POSITIVE,
                    )?
                    .get(),
                    max_bytes: setting(
                        artifact_max_bytes,
                        MAX_BYTES_VAR,
                        positive(artifact::DEFAULT_MAX_BYTES),
                        POSITIVE,
                    )?
                    .get(),
                },
                workspace_quota: setting(
                    workspace_quota_bytes,
                    WORKSPACE_QUOTA_VAR,
                    positive(artifact::DEFAULT_WORKSPACE_QUOTA_BYTES),
                    POSITIVE,
                )?
                .get(),
                terminal_scrollback: setting(
                    terminal_scrollback_bytes,
                    TERMINAL_SCROLLBACK_BYTES_VAR,
                    positive(DEFAULT_TERMINAL_SCROLLBACK_BYTES),
                    POSITIVE,
                )?
                .get(),
                executables: Executables {
                    claude_code: setting(
                        claude_code,
                        CLAUDE_CODE_VAR,
                        PathBuf::from(adapter::DEFAULT_CLAUDE_CODE),
                        "a path",
                    )?,
                    noetaxis: setting(
                        noetaxis_executable,
                        NOETAXIS_EXECUTABLE_VAR,
                        adapter::default_noetaxis(),
                        "a path",
                    )?,
                },
            };
            run(&state_dir, &settings)
        }
        Commands::StateDir => print(&state_dir.display().to_string()),
        Commands::Workspace(command) => workspace(&Store::open(&state_dir)?, command),
        Commands::Session(command) => session(&Store::open(&state_dir)?, command),
        Commands::Device(command) => device(&state_dir, command),
        Commands::Backup { dest } => {
            Store::open(&state_dir)?.backup(&dest)?;
            print(&format!("ok {}", dest.display()))
        }
        Commands::Export { dest } => {
            export::export(&Store::open(&state_dir)?, &dest)?;
            print(&format!("ok {}", dest.display()))
        }
        Commands::Restore { export } => {
            export::restore(&export, &state_dir)?;
            print(&format!("ok {}", state_dir.display()))
        }
    }
}

/// The settings of `noetaxisd run`.
struct Settings {
    listen: SocketAddr,
    remote_listen: Option<SocketAddr>,
    event_retention: NonZeroU64,
    event_buffer: NonZeroUsize,
    log_level: LogLevel,
    secret_backend: BackendKind,
    caps: Caps,
    workspace_quota: u64,
    terminal_scrollback: u64,
    executables: Executables,
}

/// The value of a setting: the flag's `flag`, else the environment
/// variable `var`, which must be `expected`, else `default`.
fn setting<T: FromStr>(
    flag: Option<T>,
    var: &str,
    default: T,
    expected: &str,
) -> Result<T, Failure> {
    if let Some(value) = flag {
        return Ok(value);
    }
    match std::env::var_os(var) {
        None => Ok(default),
        Some(value) => value
            .to_str()
            .and_then(|text| text.parse().ok())
            .ok_or_else(|| format!("{var} must be {expected}, not {value:?}").into()),
    }
}

/// The foreground daemon: it holds the lock, the store and the listener
/// until SIGTERM or SIGINT, then shuts down gracefully and returns.
fn run(state_dir: &Path, settings: &Settings) -> Result<(), Failure> {
    let listen = settings.listen;
    let redactor = Redactor::new();
    logging::install(settings.log_level, redactor.clone())?;
    transport::check_loopback(listen)?;
    state_dir::create(state_dir)?;
    let lock = StateDirLock::acquire(state_dir)?;
    let store =
        Arc::new(Store::open(state_dir)?.with_event_retention(Some(settings.event_retention)));
    // No query runs in this process yet: every unfinished one was left by a
    // daemon that was killed, and is never run again.
    let interrupted = store.interrupt_unfinished()?;
    if !interrupted.is_empty() {
        tracing::info!(
            queries = interrupted.len(),
            "unfinished queries recorded as interrupted"
        );
    }
    // No terminal runs in this process yet either: every one still recorded
    // running was left by a daemon that was killed, and nothing starts its
    // process again or signals the process ID it had.
    let recovered = terminals::recover(&store, state_dir)?;
    if recovered.interrupted > 0 {
        tracing::info!(
            terminals = recovered.interrupted,
            "running terminals recorded as interrupted"
        );
    }
    if recovered.swept > 0 {
        tracing::info!(
            files = recovered.swept,
            "terminal files no terminal names removed"
        );
    }
    // No Claude Code runs for this process yet: every Agent block still
    // recorded running was left by a daemon that was killed, and only a
    // client's message or resume starts it again.
    let recovered = agents::recover(&store, state_dir)?;
    if recovered.interrupted > 0 {
        tracing::info!(
            agent_blocks = recovered.interrupted,
            "running Agent blocks recorded as interrupted"
        );
    }
    if recovered.swept > 0 {
        tracing::info!(
            files = recovered.swept,
            "MCP configurations of ended turns removed"
        );
    }
    let backend = secret::open(settings.secret_backend, state_dir)?;
    tracing::info!(
        backend = settings.secret_backend.as_str(),
        "secret backend selected"
    );
    // The redactor lives as long as the daemon, so every value the resolver
    // resolves or stores stays registered with it.
    let sources = SourceHost::new(
        Resolver::new(backend, redactor.clone()),
        redactor.clone(),
        state_dir,
    );
    let swept = sources.prepare(&store)?;
    if swept != Swept::default() {
        tracing::info!(
            graph_files = swept.graph_files,
            secret_files = swept.secret_files,
            "files of removed sources deleted"
        );
    }
    let artifacts = ArtifactDir::open(state_dir)?;
    sweep_artifacts(&store, &artifacts)?;
    let token = Arc::new(LocalToken::mint(&redactor)?);
    // The remote listener is served only with the TLS configuration of the
    // daemon's identity, read or created here before anything listens.
    let remote = match settings.remote_listen {
        Some(address) => {
            let identity = TlsIdentity::load_or_create(state_dir)?;
            let config = transport::server_config(&identity)?;
            Some((address, identity.fingerprint().to_owned(), config))
        }
        None => None,
    };

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .thread_name("noetaxisd-worker")
        .enable_all()
        .build()
        .map_err(|error| format!("cannot start the async runtime: {error}"))?;
    // Installed before the readiness line, so no signal a client sends
    // after it ends the process without the shutdown; once installed, the
    // handlers stay for the life of the process, so a second signal during
    // the shutdown is taken and ignored.
    let (mut terminate, mut interrupt) = {
        let _context = runtime.enter();
        let handler = |kind: SignalKind, name: &str| {
            signal(kind).map_err(|error| format!("cannot handle {name}: {error}"))
        };
        (
            handler(SignalKind::terminate(), "SIGTERM")?,
            handler(SignalKind::interrupt(), "SIGINT")?,
        )
    };
    let queries = QueryHost::new(
        ExecutionHost::new(Limits::default(), runtime.handle().clone()),
        artifacts,
        settings.caps,
        settings.workspace_quota,
    );
    let service = Arc::new(
        Service::new(Arc::clone(&store), sources, queries)
            .with_event_buffer(settings.event_buffer)
            .with_terminal_scrollback_bytes(settings.terminal_scrollback)
            .with_agent_executables(settings.executables.clone()),
    );
    // Beside the interrupted queries, before anything is served: every
    // approval left pending whose deadline passed while no daemon ran is
    // denied by its timeout, and every other one waits for its original
    // deadline; none is ever approved here.
    let resumed = runtime
        .block_on(service.resume_approvals())
        .map_err(|refusal| refusal.message)?;
    if resumed != Resumed::default() {
        tracing::info!(
            denied = resumed.denied,
            armed = resumed.armed,
            "pending approvals resumed"
        );
    }
    let (stopped, shut_down) = oneshot::channel();
    let stopping = Arc::clone(&service);
    runtime.spawn(async move {
        let name = tokio::select! {
            _ = terminate.recv() => "SIGTERM",
            _ = interrupt.recv() => "SIGINT",
        };
        tracing::info!(signal = name, "shutting down");
        let report = stopping.shut_down().await;
        tracing::info!(
            cancelled = report.cancelled,
            terminals = report.terminals,
            agent_turns = report.agent_turns,
            work_ended = report.work_ended,
            streams_closed = report.streams_closed,
            "service shut down"
        );
        if !report.work_ended || !report.streams_closed {
            tracing::warn!(
                work_ended = report.work_ended,
                streams_closed = report.streams_closed,
                "the shutdown deadline passed before everything stopped"
            );
        }
        // When the receiver is gone, run has already failed.
        let _ = stopped.send(());
    });
    let (bound, address) = oneshot::channel();
    let server_service = Arc::clone(&service);
    let server_token = Arc::clone(&token);
    runtime.spawn(async move {
        match Listener::bind(listen).await {
            Ok(listener) => {
                if bound.send(Ok(listener.address())).is_ok() {
                    transport::serve(listener, server_service, server_token).await;
                }
            }
            Err(error) => {
                // When the receiver is gone, run has already failed.
                let _ = bound.send(Err(error));
            }
        }
    });
    let address = address
        .blocking_recv()
        .map_err(|_| "the listener task ended before it was bound")??;
    let remote = match remote {
        Some((listen, fingerprint, config)) => {
            let (bound, remote_address) = oneshot::channel();
            let server_service = Arc::clone(&service);
            runtime.spawn(async move {
                match RemoteListener::bind(listen).await {
                    Ok(listener) => {
                        if bound.send(Ok(listener.address())).is_ok() {
                            transport::serve_remote(listener, server_service, config).await;
                        }
                    }
                    Err(error) => {
                        // When the receiver is gone, run has already failed.
                        let _ = bound.send(Err(error));
                    }
                }
            });
            let remote_address = remote_address
                .blocking_recv()
                .map_err(|_| "the remote listener task ended before it was bound")??;
            Some((remote_address, fingerprint))
        }
        None => None,
    };
    local_auth::publish(state_dir, address, &token)?;
    local_auth::publish_remote_address(state_dir, remote.as_ref().map(|(address, _)| *address))?;
    tracing::info!(
        listen = %address,
        state_dir = %state_dir.display(),
        "listening for local clients"
    );
    if let Some((remote_address, fingerprint)) = &remote {
        tracing::info!(
            remote_listen = %remote_address,
            fingerprint = %fingerprint,
            "listening for remote devices over TLS"
        );
        print(&control::remote_line(*remote_address, fingerprint))?;
    }
    print(&control::readiness_line(address, state_dir))?;

    thread::Builder::new()
        .name("control".to_owned())
        .spawn(move || answer_commands(&store, &service))
        .map_err(|error| format!("cannot start the control thread: {error}"))?;

    shut_down
        .blocking_recv()
        .map_err(|_| "the shutdown task ended before the service shut down")?;
    let withdrawn = local_auth::withdraw(state_dir);
    // A blocking thread that does not end, such as an engine call that
    // ignores its interrupt, cannot hold the exit back for longer.
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
    drop(lock);
    withdrawn?;
    tracing::info!("stopped");
    Ok(())
}

/// Removes every file of the artifact directory that no artifact record
/// points at, and refuses to start when a recorded file is missing or
/// unreadable, naming its artifact.
fn sweep_artifacts(store: &Store, artifacts: &ArtifactDir) -> Result<(), Failure> {
    let recorded = store.artifacts()?;
    let SweepReport {
        removed,
        missing,
        unreadable,
    } = artifacts.sweep(
        recorded
            .iter()
            .map(|artifact| artifact.relative_path.as_str()),
    )?;
    if !removed.is_empty() {
        tracing::info!(
            files = removed.len(),
            "artifact files no record points at removed"
        );
    }
    let named = |paths: &[String], problem: &str| -> Vec<String> {
        paths
            .iter()
            .map(|path| {
                let id = recorded
                    .iter()
                    .find(|artifact| &artifact.relative_path == path)
                    .map_or("of an unknown ID", |artifact| artifact.id.as_str());
                format!("artifact {id} records the file {path}, which {problem}")
            })
            .collect()
    };
    let faults: Vec<String> = named(&missing, "is missing")
        .into_iter()
        .chain(named(&unreadable, "is not a readable Arrow IPC file"))
        .collect();
    if faults.is_empty() {
        Ok(())
    } else {
        Err(faults.join("; ").into())
    }
}

/// Answers the command lines on stdin until it ends or stdout is gone,
/// raising the advanced signal of the service after each commit.
fn answer_commands(store: &Store, service: &Service) {
    let mut stdout = io::stdout();
    for line in io::stdin().lock().lines() {
        let answer = match line {
            Ok(line) => control::respond(store, &line, |workspace_id, seq| {
                service.advanced(workspace_id, seq);
            }),
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                Some(control::error_line(&"the command is not UTF-8"))
            }
            Err(_) => return,
        };
        if let Some(answer) = answer
            && writeln!(stdout, "{answer}")
                .and_then(|()| stdout.flush())
                .is_err()
        {
            return;
        }
    }
}

fn workspace(store: &Store, command: WorkspaceCommand) -> Result<(), Failure> {
    match command {
        WorkspaceCommand::Create { name } => apply(store, Command::CreateWorkspace { name }),
        WorkspaceCommand::List => {
            print_lines(store.workspaces()?.iter().map(control::workspace_line))
        }
        WorkspaceCommand::Rename { id, name } => apply(
            store,
            Command::RenameWorkspace {
                id: WorkspaceId::parse(&id)?,
                name,
            },
        ),
        WorkspaceCommand::Show { id } => {
            let id = WorkspaceId::parse(&id)?;
            let workspace = store.workspace(&id)?;
            let sessions = store.sessions(&id)?;
            let events = store.events(&id)?;
            print_lines(
                std::iter::once(control::workspace_line(&workspace))
                    .chain(sessions.iter().map(control::session_line))
                    .chain(events.iter().map(control::event_line)),
            )
        }
        WorkspaceCommand::Policy(command) => policy(store, command),
        WorkspaceCommand::Approvals(command) => approvals(store, command),
    }
}

fn approvals(store: &Store, command: ApprovalsCommand) -> Result<(), Failure> {
    let workspace_id = match &command {
        ApprovalsCommand::Show { workspace_id }
        | ApprovalsCommand::Set { workspace_id, .. }
        | ApprovalsCommand::Reset { workspace_id } => WorkspaceId::parse(workspace_id)?,
    };
    match command {
        ApprovalsCommand::Show { .. } => {}
        ApprovalsCommand::Set {
            timeout_ms,
            allow_tool,
            no_allowed_tools,
            ..
        } => {
            let mut policy = store.approval_policy(&workspace_id)?.unwrap_or_default();
            if let Some(timeout_ms) = timeout_ms {
                policy.timeout_ms = timeout_ms;
            }
            if no_allowed_tools {
                policy.claude_code_allowed_tools = Vec::new();
            } else if !allow_tool.is_empty() {
                let mut allowed: Vec<String> = Vec::new();
                for tool in allow_tool {
                    if !allowed.contains(&tool) {
                        allowed.push(tool);
                    }
                }
                policy.claude_code_allowed_tools = allowed;
            }
            store.set_approval_policy(&workspace_id, &policy)?;
        }
        ApprovalsCommand::Reset { .. } => {
            store.reset_approval_policy(&workspace_id)?;
        }
    }
    let stored = store.approval_policy(&workspace_id)?;
    let is_default = stored.is_none();
    print(&stored.unwrap_or_default().line(&workspace_id, is_default))
}

fn policy(store: &Store, command: PolicyCommand) -> Result<(), Failure> {
    let workspace_id = match &command {
        PolicyCommand::Show { workspace_id }
        | PolicyCommand::Set { workspace_id, .. }
        | PolicyCommand::Reset { workspace_id } => WorkspaceId::parse(workspace_id)?,
    };
    match command {
        PolicyCommand::Show { .. } => {}
        PolicyCommand::Set {
            max_rows,
            max_result_bytes,
            statement_timeout_ms,
            allow_source,
            allow_all_sources,
            ..
        } => {
            let mut policy = store.query_policy(&workspace_id)?.unwrap_or_default();
            if let Some(max_rows) = max_rows {
                policy.max_rows = max_rows.get();
            }
            if let Some(max_result_bytes) = max_result_bytes {
                policy.max_result_bytes = max_result_bytes.get();
            }
            if let Some(statement_timeout_ms) = statement_timeout_ms {
                policy.statement_timeout_ms = statement_timeout_ms.get();
            }
            if allow_all_sources {
                policy.allowed_source_ids = None;
            } else if !allow_source.is_empty() {
                let mut allowed: Vec<SourceId> = Vec::new();
                for text in &allow_source {
                    let id = SourceId::parse(text)?;
                    if !allowed.contains(&id) {
                        allowed.push(id);
                    }
                }
                policy.allowed_source_ids = Some(allowed);
            }
            store.set_query_policy(&workspace_id, &policy)?;
        }
        PolicyCommand::Reset { .. } => {
            store.reset_query_policy(&workspace_id)?;
        }
    }
    let stored = store.query_policy(&workspace_id)?;
    let is_default = stored.is_none();
    print(&stored.unwrap_or_default().line(&workspace_id, is_default))
}

fn session(store: &Store, command: SessionCommand) -> Result<(), Failure> {
    match command {
        SessionCommand::Create { workspace_id } => apply(
            store,
            Command::CreateSession {
                workspace_id: WorkspaceId::parse(&workspace_id)?,
            },
        ),
        SessionCommand::List { workspace_id } => {
            let sessions = store.sessions(&WorkspaceId::parse(&workspace_id)?)?;
            print_lines(sessions.iter().map(control::session_line))
        }
        SessionCommand::Close { id } => apply(
            store,
            Command::CloseSession {
                id: SessionId::parse(&id)?,
            },
        ),
    }
}

fn device(state_dir: &Path, command: DeviceCommand) -> Result<(), Failure> {
    match command {
        DeviceCommand::Token { ttl } => {
            // The identity comes first, so a token is issued only when its
            // payload can name the certificate.
            let identity = TlsIdentity::load_or_create(state_dir)?;
            let listening = remote_address(state_dir)?;
            let address = listening.and_then(control::payload_address);
            let issued = Store::open(state_dir)?.issue_enrollment_token(ttl)?;
            let payload =
                EnrollmentPayload::new(issued.token.as_str(), identity.fingerprint(), address)?;
            print(&payload.encode())?;
            if let Some(listening) = listening
                && control::payload_address(listening).is_none()
            {
                // The payload is printed and the token issued; a note that
                // cannot be written changes neither.
                let _ = writeln!(
                    io::stderr(),
                    "{}",
                    control::unspecified_address_note(listening)
                );
            }
            Ok(())
        }
        DeviceCommand::List => print_lines(
            Store::open(state_dir)?
                .devices()?
                .iter()
                .map(control::device_line),
        ),
        DeviceCommand::Revoke { device_id } => {
            let id = DeviceId::parse(&device_id)?;
            let device = Store::open(state_dir)?.revoke_device(&id)?;
            print(&control::device_ack_line(&device))
        }
        DeviceCommand::GrantTerminalInput { device_id } => {
            let id = DeviceId::parse(&device_id)?;
            let device = Store::open(state_dir)?.grant_terminal_input(&id)?;
            print(&control::device_ack_line(&device))
        }
        DeviceCommand::RevokeTerminalInput { device_id } => {
            let id = DeviceId::parse(&device_id)?;
            let device = Store::open(state_dir)?.revoke_terminal_input(&id)?;
            print(&control::device_ack_line(&device))
        }
    }
}

/// The remote listener's address, as a daemon on `state_dir` published it
/// in its remote-address file; `None` when there is no such file.
fn remote_address(state_dir: &Path) -> Result<Option<SocketAddr>, Failure> {
    let path = state_dir.join(REMOTE_ADDRESS_FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => match text.trim().parse::<SocketAddr>() {
            Ok(address) => Ok(Some(address)),
            Err(_) => Err(format!("{} does not hold a host:port", path.display()).into()),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("cannot read {}: {error}", path.display()).into()),
    }
}

fn apply(store: &Store, command: Command) -> Result<(), Failure> {
    print(&command.apply(store)?.to_string())
}

fn print(line: &str) -> Result<(), Failure> {
    print_lines(std::iter::once(line.to_owned()))
}

/// Writes `lines` to stdout and flushes it.
fn print_lines(lines: impl Iterator<Item = String>) -> Result<(), Failure> {
    let mut text = String::new();
    for line in lines {
        text.push_str(&line);
        text.push('\n');
    }
    let mut stdout = io::stdout().lock();
    stdout
        .write_all(text.as_bytes())
        .and_then(|()| stdout.flush())
        .map_err(|error| format!("cannot write to stdout: {error}").into())
}
