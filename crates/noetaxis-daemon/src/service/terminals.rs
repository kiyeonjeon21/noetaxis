//! The terminal operations of the service: creating a terminal block,
//! showing it, taking a snapshot of its screen, following its output,
//! sending it input, resizing it and signalling its process.
//!
//! A terminal is a process on a pseudo-terminal that the daemon runs with
//! the module [`terminal`](crate::terminal), whose emulator follows the
//! process's output whether or not any client is attached.
//! Its ID is the `blk_` ID of its block, and its record is the store's
//! [`Terminal`](crate::store::Terminal).
//! The service keeps three things apart:
//!
//! - the registry of live terminals ([`Registry`]): one entry per terminal
//!   whose process runs in this daemon, each served by a task of its own,
//!   its owner, that holds the [`TerminalHost`];
//! - the input of clients ([`Input`]): the writer of the PTY, the order of
//!   the writes and the recent idempotency keys of input and signals;
//! - the persistence of screens ([`ScreenFiles`]): the file of each
//!   terminal's last persisted screen in the state directory.
//!
//! The daemon renders nothing: a snapshot is the emulator's cell grid
//! converted to the protocol's [`TerminalScreen`], and the output stream
//! carries the process's bytes as it wrote them.
//!
//! # Output is never a structured result
//!
//! A terminal's output goes to its emulator, to the output streams of the
//! clients that follow it and to its screen file, and nowhere else: no
//! event, query, artifact, block or approval is made from it, and no log
//! line holds it.
//! The events of a terminal record its creation, its resizes and its end.
//!
//! # Policy
//!
//! The principal of a request comes from the listener, the local owner on
//! the local listener and the authenticated device on the remote one, never
//! from the body.
//! Creating a terminal, sending input, resizing and sending a signal are
//! decided by the workspace's approval policy with
//! [`ApprovalPolicy::decide`] for [`ActionKind::TerminalInput`], with the
//! device's terminal input grant read from the store on a blocking thread
//! at each request, so a grant or its revoke applies to the next request;
//! a request the policy does not allow is refused with `policy_denied`
//! before anything is written, spawned or recorded.
//! Showing, taking a snapshot and following the output need no grant: the
//! device check of the remote listener is all they take.
//!
//! # Creating
//!
//! A creation ([`Service::create_terminal`]) is admitted work
//! ([`Service::admit`]), refused with `shutting_down` once the daemon stops,
//! and its ticket goes to the owner of the terminal it starts (see "The
//! owner of a terminal").
//! It checks its request first: a
//! command, a size within the protocol's bounds, a working directory that
//! is absolute (absent, the daemon's `HOME`), environment names that are
//! not empty and hold no `=` or NUL character, named once and never
//! `TERM`, and values without a NUL character; a scrollback cap above the
//! daemon's is lowered to it.
//! On a blocking thread it then looks the idempotency key up, so a retry
//! answers the first response and starts no process; checks that the
//! session is open; decides the principal (see "Policy"); and reads the
//! names every registered source of any workspace uses as its `env`
//! password reference, which a creation may not name (`invalid_request`).
//!
//! The environment is built from the request alone ([`build_environment`]):
//! each name it gives with its value, or with the daemon's own value when
//! the request gives none, left out when the daemon has none, and `TERM`
//! set to [`TERM_VALUE`]; the process inherits nothing else.
//! The [`TerminalHost`] is spawned with the terminal's scrollback cap as
//! both its emulator's scrollback and its replay ring, and only then is the
//! terminal recorded `running` with its block's `block.created` event, as a
//! keyed write.
//! When that write fails, or finds the key already written by a concurrent
//! retry, the process is killed and reaped and nothing of it remains.
//! The fingerprint of a creation's key is the SHA-256 of its canonical text,
//! so the store never holds a value of the environment.
//!
//! # The owner of a terminal
//!
//! Each live terminal has one task that holds its host ([`Owner`]): it
//! waits for the process to end, serves the snapshot, status, follow,
//! resize and signal requests of the service in the order they come,
//! persists the screen (see "Persistence"), and watches the service's
//! phase, to stop the terminal when the daemon shuts down (see "Stopping
//! and restarting").
//! It holds the admission of the creation that started it until it
//! recorded the terminal's end, so the shutdown waits for it.
//! Input does not go through it: it is written with the PTY writer of the
//! terminal's [`Input`], so a write the process leaves unread holds back
//! neither the wait for its end nor a snapshot.
//! A resize does not wait for that write either, since the PTY's size is
//! set beside its writer's lock (see "Size" in [`crate::terminal::pty`]),
//! so such a write holds back no request the owner serves, nor its
//! shutdown.
//!
//! When the process ends, the owner reaps it, waits up to
//! [`OUTPUT_END_GRACE`] for the rest of its output (a background process
//! that keeps the terminal open is not waited for longer), persists the
//! final screen, records the terminal `exited` with its exit status, the
//! reason `process_exited` and its final output offset and one
//! `terminal.exited` event, raises the advanced signal after the commit,
//! tells the output streams the terminal ended, leaves the registry, and
//! shuts the host down, which closes the PTY.
//! From then on the terminal is served from the store and its screen file.
//!
//! # Input
//!
//! Every principal the policy allows may write; no client holds the input
//! exclusively.
//! A terminal's writes take one lock, in the order the requests arrive, and
//! each request's bytes are written whole with the PTY writer's own lock, so
//! the bytes of two requests never mix.
//! Input and signals carry an idempotency key, kept with the SHA-256 of
//! the request's fingerprint and its response among the
//! [`RECENT_KEYS`] latest keys of the terminal, in memory only: a retry of a
//! kept key answers the first response without writing or signalling again,
//! and the same key with another request is refused with
//! `idempotency_key_reused`.
//! A request whose bytes the process leaves unread waits, and the later
//! requests wait behind it, until the process reads them or is reaped, by
//! a signal, by its own end or by the shutdown; a request the end of the
//! process ended is refused with `terminal_not_running`.
//! Input to a terminal that left `running` is refused with
//! `terminal_not_running`; input records no event and is never stored.
//!
//! # Resize
//!
//! A terminal has one size for every client, and the last resize accepted
//! wins: resizes of a terminal take one lock, and each resizes the emulator,
//! then the PTY, which sends `SIGWINCH` to the process, then records the
//! size with one `terminal.resized` event.
//! A resize to the size the terminal has changes nothing and records no
//! event.
//!
//! # Signals
//!
//! A signal is one of `interrupt`, `terminate`, `hangup` and `kill`, sent to
//! the process by its owner; a name this version does not define is
//! `invalid_request`, and a terminal that left `running` refuses it with
//! `terminal_not_running`, so a signal never reaches a reaped process's
//! reused ID.
//!
//! # Snapshots
//!
//! A live terminal's snapshot is its emulator's screen, converted to the
//! protocol's cell grid, with the output offset it holds the output up to,
//! and, when asked, the text of the newest rows of its history read at the
//! same offset.
//! A terminal no longer live answers the screen of its file, decoded on a
//! blocking thread, with the output offset that file records: its final
//! screen once it exited, or the last screen persisted for one a stop of
//! the daemon interrupted.
//! A missing file, one that does not decode, or one written by another
//! version of libghostty-vt than the one linked is refused with
//! `terminal_screen_unavailable`.
//!
//! # Following the output
//!
//! [`Service::follow_terminal`] answers an offset from which the output
//! cannot be followed, one the replay ring no longer holds or one past the
//! output, with [`FollowAnswer::ResnapshotRequired`], and any other with an
//! [`OutputStream`]: a feeder task reads a subscription of the host from
//! the offset, so every byte comes once at its offset, and queues each chunk
//! in a queue of [`OUTPUT_QUEUE_CHUNKS`] chunks of the client's own, a chunk
//! pushed behind others joining the last one queued when it can (see
//! `service/terminals/queue.rs`).
//! A chunk that finds the queue full, or a subscription that fell behind the
//! replay ring, ends the stream with [`OutputEnd::ResnapshotRequired`]
//! before any chunk still queued, never with a gap.
//! Once the output ended and the terminal's end is recorded, the stream
//! yields every chunk still queued and then [`OutputEnd::Ended`], unless
//! the shutdown ended the terminal, when it ends with
//! [`OutputEnd::GoingAway`] instead.
//! When the service goes away on shutdown, the stream ends with
//! [`OutputEnd::GoingAway`].
//! A terminal that is no longer live retains no output: it is followed only
//! from its final output offset, and its stream ends at once.
//!
//! # Persistence
//!
//! While a terminal runs, its owner persists its screen at most once every
//! [`PERSIST_INTERVAL`], and only when its output offset or its size moved
//! since the last time; it persists again when the process ended, by itself
//! or killed by the shutdown.
//! The screen of the terminal `<BLOCK_ID>` is the file
//! `<state-dir>/terminals/<BLOCK_ID>/screen` ([`TERMINALS_DIR`],
//! [`SCREEN_FILE`]), in directories created 0700, written with mode 0600
//! under the temporary name `screen.tmp`, synced, renamed into place and
//! its directory synced, so a crash leaves the previous screen or the new
//! one, never a mix.
//! It holds a first line `noetaxis-terminal-screen 1`, a second line, the
//! JSON metadata [`ScreenMeta`] (the libghostty-vt version, the output
//! offset, the size, the scrollback rows and the length of the snapshot),
//! and then libghostty-vt's snapshot bytes; a snapshot that cannot be
//! encoded leaves the previous file as it is.
//! The snapshot holds the screen and the scrollback the emulator keeps
//! within the terminal's scrollback cap, which libghostty-vt prunes a page
//! at a time, so the file of a terminal of `rows` by `cols` takes at most
//! the cap, plus [`SCREEN_FILE_PAGE_BYTES`] for a page past the cap, plus
//! [`SCREEN_FILE_CELL_BYTES`] for each cell of the screen
//! ([`screen_file_bound`]).
//! These are measured, not documented by libghostty-vt: on vt-1.0.1, a
//! screen of 500 by 1000 cells, each with its own direct color, encoded to
//! about 7 MB, 14 bytes a cell, and the history kept under a cap of 64 KiB
//! to 4 MiB, of lines of 80 and 200 such cells, to about 1.4 MB.
//! The status of a terminal answers the output offset of its last persisted
//! screen, `persisted_offset`.
//!
//! # Stopping and restarting
//!
//! No terminal outlives the daemon that runs it, and nothing starts a
//! terminal's process again.
//!
//! When the daemon stops gracefully ([`Service::shut_down`]), the owner of
//! each live terminal sees the phase move to `ShuttingDown` and stops
//! waiting for the process: it kills it with `SIGKILL` and reaps it, waits
//! up to [`OUTPUT_END_GRACE`] for the rest of its output, persists the
//! final screen, records the terminal `interrupted` with the reason
//! `daemon_shutdown`, the status it reaped and its final output offset and
//! one `terminal.interrupted` event, raises the advanced signal after the
//! commit, ends the terminal's output streams with
//! [`OutputEnd::GoingAway`], and closes the PTY, all before the shutdown's
//! work deadline, since it holds an admission the shutdown waits for.
//!
//! When the daemon starts, before it listens, [`recover`] records each
//! terminal still recorded `running`, which a daemon that was killed left,
//! `interrupted` with the reason `daemon_restart`, no exit status, the
//! output offset of its persisted screen (0 without one) as its final
//! offset and one `terminal.interrupted` event
//! ([`Store::interrupt_running_terminals`]); it starts no process and
//! signals no process ID it may have known, which another process may have
//! taken since.
//! The process of a killed daemon normally ended when its PTY closed with
//! the daemon, by the `SIGHUP` the system sends; one that ignores `SIGHUP`
//! outlives it, which the daemon cannot prevent once it is killed.
//! [`recover`] then sweeps the terminals directory: every entry that names
//! no terminal of the store is removed, and so is the temporary screen file
//! a stop during a write left in a terminal's directory, so the files of
//! terminals stay within their bound.
//! From then on, an interrupted terminal's snapshot is its persisted screen
//! (see "Snapshots"), and input, resizes and signals are refused with
//! `terminal_not_running`.
//!
//! [`ApprovalPolicy::decide`]: crate::policy::ApprovalPolicy::decide
//! [`TERMINALS_DIR`]: crate::state_dir::TERMINALS_DIR
//! [`Store::interrupt_running_terminals`]: crate::store::Store::interrupt_running_terminals

mod queue;

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use noetaxis_protocol::{
    self as protocol, CreateTerminalRequest, CreateTerminalResponse, ErrorBody, ErrorCode,
    IdempotencyKey, MAX_SNAPSHOT_SCROLLBACK_ROWS, MAX_TERMINAL_INPUT_BYTES, Principal,
    ResizeTerminalRequest, ResizeTerminalResponse, ShowTerminalResponse, SignalTerminalRequest,
    SignalTerminalResponse, TERM_VALUE, TerminalCell, TerminalCellStyle, TerminalColor,
    TerminalCursor, TerminalDrop, TerminalEnded, TerminalExitReason, TerminalInputRequest,
    TerminalInputResponse, TerminalResnapshotRequired, TerminalScreen, TerminalSignal,
    TerminalSize, TerminalSnapshotResponse, TerminalState,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot, watch};
use tokio::task::{self, JoinHandle};
use tokio::time::{self, MissedTickBehavior};

use super::approvals::policy_principal;
use super::sources::reference;
use super::{
    Admitted, Lifecycle, Phase, Service, Signals, canonical_json, event_seq, internal, lock,
    parse_response, parse_session_id, render, store_error, to_value,
};
use crate::id::{BlockId, WorkspaceId};
use crate::policy::{ActionKind, Outcome};
use crate::secret::SecretRef;
use crate::state_dir::{self, FILE_MODE, TERMINALS_DIR};
use crate::store::{
    self, KeyedWrite, NewTerminal, SessionState, Store, StoreError, TerminalExitStatus,
    TerminalInterruption,
};
use crate::terminal::emulator::{Output, OutputError, OutputPosition, Subscription};
use crate::terminal::pty::{Exit, PtyCommand, PtyError, PtyWriter, Signal};
use crate::terminal::snapshot::{Color, Screen, Snapshot};
use crate::terminal::{
    self, DEFAULT_SCROLLBACK_BYTES as HOST_SCROLLBACK_BYTES, HostOptions, Offset, Size,
    TerminalError, TerminalHost,
};
use queue::{QueueReceiver, QueueSender, Refused, output_queue};

/// The scrollback cap of a terminal, in bytes, when `noetaxisd run` sets
/// none: 4 MiB.
pub const DEFAULT_SCROLLBACK_BYTES: u64 = HOST_SCROLLBACK_BYTES as u64;

/// The environment variable that sets the terminal scrollback cap of
/// `noetaxisd run` when its `--terminal-scrollback-bytes` flag is absent.
pub const SCROLLBACK_BYTES_VAR: &str = "NOETAXIS_TERMINAL_SCROLLBACK_BYTES";

/// How often, at most, a running terminal's screen is persisted.
pub const PERSIST_INTERVAL: Duration = Duration::from_millis(500);

/// How long the owner of a terminal whose process was reaped waits for the
/// rest of its output before it records the end.
pub const OUTPUT_END_GRACE: Duration = Duration::from_secs(2);

/// How many chunks of output one client's queue holds; a chunk is at most
/// 16 KiB, and one pushed behind others joins the last one queued when it
/// can (see `service/terminals/queue.rs`).
pub const OUTPUT_QUEUE_CHUNKS: usize = 256;

/// How many of the latest idempotency keys of input and signals a terminal
/// keeps.
pub const RECENT_KEYS: usize = 256;

/// The name of a terminal's screen file in its directory.
pub const SCREEN_FILE: &str = "screen";

/// The temporary name a screen file is written under.
const SCREEN_TEMP_FILE: &str = "screen.tmp";

/// The first line of a screen file.
const SCREEN_MAGIC: &str = "noetaxis-terminal-screen 1";

/// How far past a terminal's scrollback cap the history of its screen file
/// may go: a page of libghostty-vt's scrollback, which it prunes a page at a
/// time, and the file's two header lines; see "Persistence" in the module
/// documentation.
pub const SCREEN_FILE_PAGE_BYTES: u64 = 4 * 1024 * 1024;

/// How many bytes each cell of a terminal's screen may take in its screen
/// file; see "Persistence" in the module documentation.
pub const SCREEN_FILE_CELL_BYTES: u64 = 32;

/// How many requests wait for a terminal's owner.
const COMMANDS: usize = 64;

/// The most times a snapshot reads the screen again to get its scrollback
/// at the same output offset.
const SNAPSHOT_ATTEMPTS: usize = 4;

/// The most bytes the screen file of a terminal of `rows` by `cols` cells
/// with the scrollback cap `scrollback_max_bytes` takes; see "Persistence"
/// in the module documentation.
pub fn screen_file_bound(scrollback_max_bytes: u64, rows: u16, cols: u16) -> u64 {
    let cells = u64::from(rows) * u64::from(cols);
    scrollback_max_bytes
        .saturating_add(SCREEN_FILE_PAGE_BYTES)
        .saturating_add(cells.saturating_mul(SCREEN_FILE_CELL_BYTES))
}

/// The terminals of the service: the registry of live terminals, the files
/// of their screens and the daemon's scrollback cap.
#[derive(Debug)]
pub(super) struct Terminals {
    registry: Registry,
    files: ScreenFiles,
    scrollback_cap: u64,
}

impl Terminals {
    /// The terminals of a daemon whose state directory is `state_dir`, with
    /// the default scrollback cap.
    pub(super) fn new(state_dir: &Path) -> Self {
        Self {
            registry: Registry::default(),
            files: ScreenFiles {
                dir: state_dir.join(TERMINALS_DIR),
            },
            scrollback_cap: DEFAULT_SCROLLBACK_BYTES,
        }
    }
}

/// The live terminals: one entry per terminal whose process runs in this
/// daemon, from its creation until its owner recorded its end.
#[derive(Debug, Clone, Default)]
struct Registry(Arc<Mutex<HashMap<BlockId, Arc<Live>>>>);

impl Registry {
    fn insert(&self, live: Arc<Live>) {
        lock(&self.0).insert(live.id.clone(), live);
    }

    fn get(&self, id: &BlockId) -> Option<Arc<Live>> {
        lock(&self.0).get(id).cloned()
    }

    fn remove(&self, id: &BlockId) {
        lock(&self.0).remove(id);
    }

    fn len(&self) -> usize {
        lock(&self.0).len()
    }
}

/// One live terminal, as the service reaches it.
#[derive(Debug)]
struct Live {
    id: BlockId,
    workspace_id: WorkspaceId,
    /// The requests its owner serves.
    commands: mpsc::Sender<Command>,
    input: Input,
    /// Held by a resize from the owner's resize to the store's record, so
    /// the last one accepted wins both.
    resizing: AsyncMutex<()>,
    /// Set by the owner once the terminal's end was recorded.
    end: watch::Sender<Option<TerminalEnded>>,
    /// The output offset of the last screen the owner persisted.
    persisted: watch::Sender<Option<Offset>>,
}

impl Live {
    /// Asks the owner for what `command` answers, or `None` once the owner
    /// is gone, after the terminal ended.
    async fn ask<T>(&self, command: impl FnOnce(oneshot::Sender<T>) -> Command) -> Option<T> {
        let (reply, answer) = oneshot::channel();
        self.commands.send(command(reply)).await.ok()?;
        answer.await.ok()
    }

    /// Whether the terminal's end was recorded.
    fn ended(&self) -> bool {
        self.end.borrow().is_some()
    }
}

/// The input of clients to one terminal: the PTY writer, the order of the
/// writes and the recent keys; see "Input" in the module documentation.
#[derive(Debug)]
struct Input {
    /// `None` once the terminal ended, so the PTY closes with its host.
    writer: Mutex<Option<PtyWriter>>,
    /// Held by an input request from its key's lookup until its key is
    /// kept, so writes go in the order they arrive and a key is written
    /// once.
    writing: AsyncMutex<()>,
    /// Held by a signal request the same way.
    signalling: AsyncMutex<()>,
    keys: Mutex<RecentKeys>,
}

/// The latest idempotency keys of a terminal's input and signals, with the
/// digest of each one's request and its response.
#[derive(Debug, Default)]
struct RecentKeys {
    order: VecDeque<String>,
    entries: HashMap<String, Recent>,
}

#[derive(Debug, Clone)]
struct Recent {
    fingerprint: [u8; 32],
    response: String,
}

/// What a kept key answers for a request.
enum Kept {
    /// The key is new.
    New,
    /// The key was kept for the same request, with this response.
    Same(String),
    /// The key was kept for another request.
    Other,
}

impl RecentKeys {
    fn find(&self, key: &str, fingerprint: &[u8; 32]) -> Kept {
        match self.entries.get(key) {
            None => Kept::New,
            Some(recent) if &recent.fingerprint == fingerprint => {
                Kept::Same(recent.response.clone())
            }
            Some(_) => Kept::Other,
        }
    }

    fn keep(&mut self, key: String, fingerprint: [u8; 32], response: String) {
        if self.entries.contains_key(&key) {
            return;
        }
        while self.order.len() >= RECENT_KEYS {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
        self.order.push_back(key.clone());
        self.entries.insert(
            key,
            Recent {
                fingerprint,
                response,
            },
        );
    }
}

/// A request to the owner of a terminal.
enum Command {
    /// Resize the emulator, then the PTY, unless the size is the same.
    Resize {
        size: Size,
        reply: oneshot::Sender<Result<(), TerminalError>>,
    },
    /// Send a signal to the process, unless the terminal ended.
    Signal {
        signal: Signal,
        reply: oneshot::Sender<Result<(), ErrorBody>>,
    },
    /// The screen and, when asked, rows of history.
    Look {
        scrollback: Option<usize>,
        reply: oneshot::Sender<Result<Look, TerminalError>>,
    },
    /// The output position and the rows of history.
    Status {
        reply: oneshot::Sender<Result<LiveStatus, TerminalError>>,
    },
    /// A subscription to the output from an offset.
    Follow {
        from: Offset,
        reply: oneshot::Sender<Followed>,
    },
}

/// A live terminal's screen.
struct Look {
    state: TerminalState,
    offset: Offset,
    screen: Screen,
    scrollback: Option<Vec<String>>,
}

/// Where a live terminal's output stands.
struct LiveStatus {
    position: OutputPosition,
    scrollback_rows: usize,
}

/// The owner's answer to a follow.
enum Followed {
    Subscribed {
        subscription: Subscription,
        output_offset: Offset,
    },
    Refused(TerminalResnapshotRequired),
}

/// The metadata line of a screen file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenMeta {
    /// The version of libghostty-vt that encoded the snapshot.
    pub emulator_version: String,
    /// The output offset the screen holds the output up to.
    pub output_offset: u64,
    /// The rows of the terminal.
    pub rows: u16,
    /// The columns of the terminal.
    pub cols: u16,
    /// How many rows of history the terminal kept.
    pub scrollback_rows: u64,
    /// How many bytes of snapshot follow the metadata line.
    pub snapshot_bytes: u64,
}

/// The screen files of the terminals in the state directory; see
/// "Persistence" in the module documentation.
#[derive(Debug, Clone)]
struct ScreenFiles {
    /// `<state-dir>/terminals`.
    dir: PathBuf,
}

impl ScreenFiles {
    fn path(&self, id: &BlockId) -> PathBuf {
        self.dir.join(id.as_str()).join(SCREEN_FILE)
    }

    /// Writes the screen of the terminal `id`, replacing the previous one at
    /// once; it blocks.
    fn write(&self, id: &BlockId, meta: &ScreenMeta, snapshot: &[u8]) -> Result<(), String> {
        let failed = |what: &str, error: &dyn std::fmt::Display| {
            format!("cannot {what} the screen of terminal {id}: {error}")
        };
        state_dir::create_private_dir(&self.dir).map_err(|error| failed("store", &error))?;
        let own = self.dir.join(id.as_str());
        state_dir::create_private_dir(&own).map_err(|error| failed("store", &error))?;
        let temporary = own.join(SCREEN_TEMP_FILE);
        let header = serde_json::to_string(meta).map_err(|error| failed("describe", &error))?;
        let written = (|| -> io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(FILE_MODE)
                .open(&temporary)?;
            fs::set_permissions(&temporary, Permissions::from_mode(FILE_MODE))?;
            file.write_all(SCREEN_MAGIC.as_bytes())?;
            file.write_all(b"\n")?;
            file.write_all(header.as_bytes())?;
            file.write_all(b"\n")?;
            file.write_all(snapshot)?;
            file.sync_all()?;
            fs::rename(&temporary, own.join(SCREEN_FILE))?;
            File::open(&own)?.sync_all()
        })();
        written.map_err(|error| {
            // A partial temporary file is never read; the next write
            // replaces it.
            let _ = fs::remove_file(&temporary);
            failed("write", &error)
        })
    }

    /// The metadata of the terminal `id`'s screen file, or `None` when it
    /// has none; it blocks.
    fn meta(&self, id: &BlockId) -> Result<Option<ScreenMeta>, String> {
        let file = match File::open(self.path(id)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("cannot read the screen of terminal {id}: {error}")),
        };
        let mut reader = BufReader::new(file);
        read_meta(id, &mut reader).map(Some)
    }

    /// The metadata and the snapshot of the terminal `id`'s screen file, or
    /// `None` when it has none; it blocks.
    fn read(&self, id: &BlockId) -> Result<Option<(ScreenMeta, Snapshot)>, String> {
        let file = match File::open(self.path(id)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("cannot read the screen of terminal {id}: {error}")),
        };
        let mut reader = BufReader::new(file);
        let meta = read_meta(id, &mut reader)?;
        let mut bytes = Vec::new();
        reader
            .read_to_end(&mut bytes)
            .map_err(|error| format!("cannot read the screen of terminal {id}: {error}"))?;
        if u64::try_from(bytes.len()).ok() != Some(meta.snapshot_bytes) {
            return Err(format!(
                "the screen file of terminal {id} holds {} snapshot bytes, not the {} it records",
                bytes.len(),
                meta.snapshot_bytes
            ));
        }
        Ok(Some((meta, Snapshot::from_bytes(bytes))))
    }

    /// Removes every entry of the terminals directory that names no
    /// terminal of `store`, and the temporary screen file left in the
    /// directory of one that does, and answers how many it removed; it
    /// blocks.
    fn sweep(&self, store: &Store) -> Result<usize, RecoveryError> {
        let mut named = HashSet::new();
        for workspace in store.workspaces()? {
            for terminal in store.terminals(&workspace.id)? {
                named.insert(terminal.id.as_str().to_owned());
            }
        }
        let failed = |path: &Path| {
            let path = path.to_owned();
            move |source| RecoveryError::Sweep { path, source }
        };
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(source) => {
                return Err(RecoveryError::Sweep {
                    path: self.dir.clone(),
                    source,
                });
            }
        };
        let mut removed = 0;
        for entry in entries {
            let entry = entry.map_err(failed(&self.dir))?;
            let path = entry.path();
            let kind = entry.file_type().map_err(failed(&path))?;
            let recorded = entry
                .file_name()
                .to_str()
                .is_some_and(|name| named.contains(name));
            if recorded && kind.is_dir() {
                let temporary = path.join(SCREEN_TEMP_FILE);
                match fs::remove_file(&temporary) {
                    Ok(()) => removed += 1,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(source) => {
                        return Err(RecoveryError::Sweep {
                            path: temporary,
                            source,
                        });
                    }
                }
                continue;
            }
            let removal = if kind.is_dir() {
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            };
            removal.map_err(failed(&path))?;
            removed += 1;
        }
        Ok(removed)
    }
}

/// What [`recover`] did when the daemon started.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Recovered {
    /// How many terminals still recorded `running` it recorded
    /// `interrupted`.
    pub interrupted: usize,
    /// How many entries of the terminals directory it removed: the
    /// directories and files that name no terminal, and the temporary
    /// screen files a stop left behind.
    pub swept: usize,
}

/// Why [`recover`] failed.
#[derive(Debug, thiserror::Error)]
pub enum RecoveryError {
    /// The store failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// An entry of the terminals directory could not be read or removed.
    #[error("cannot sweep {}: {source}", path.display())]
    Sweep {
        /// The entry.
        path: PathBuf,
        /// What failed.
        source: io::Error,
    },
}

/// Recovers the terminals of the state directory `state_dir` when the
/// daemon starts, before anything is served; see "Stopping and restarting"
/// in the module documentation.
///
/// It blocks.
pub fn recover(store: &Store, state_dir: &Path) -> Result<Recovered, RecoveryError> {
    let files = ScreenFiles {
        dir: state_dir.join(TERMINALS_DIR),
    };
    let interrupted = store.interrupt_running_terminals(|terminal| {
        match files.meta(&terminal.id) {
            Ok(meta) => meta.map_or(0, |meta| meta.output_offset),
            Err(error) => {
                tracing::warn!(terminal_id = %terminal.id, error = %error, "cannot read the persisted screen of the terminal");
                0
            }
        }
    })?;
    let swept = files.sweep(store)?;
    Ok(Recovered {
        interrupted: interrupted.len(),
        swept,
    })
}

/// The two header lines of a screen file.
fn read_meta(id: &BlockId, reader: &mut impl BufRead) -> Result<ScreenMeta, String> {
    let malformed = || format!("the screen file of terminal {id} is not one this daemon writes");
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|error| format!("cannot read the screen of terminal {id}: {error}"))?;
    if line.strip_suffix('\n') != Some(SCREEN_MAGIC) {
        return Err(malformed());
    }
    line.clear();
    reader
        .read_line(&mut line)
        .map_err(|error| format!("cannot read the screen of terminal {id}: {error}"))?;
    let header = line.strip_suffix('\n').ok_or_else(malformed)?;
    serde_json::from_str(header).map_err(|_| malformed())
}

impl Service {
    /// The service whose terminals keep at most `bytes` of history each;
    /// see "Scrollback" in the protocol.
    pub fn with_terminal_scrollback_bytes(mut self, bytes: u64) -> Self {
        self.terminals.scrollback_cap = bytes;
        self
    }

    /// Creates a terminal of `principal` in the open session `session_id`
    /// under the idempotency key `key` and starts its process; see
    /// "Creating" in the module documentation.
    pub async fn create_terminal(
        &self,
        session_id: &str,
        key: &IdempotencyKey,
        request: CreateTerminalRequest,
        principal: Principal,
    ) -> Result<CreateTerminalResponse, ErrorBody> {
        let session = parse_session_id(session_id)?;
        let fingerprint = sealed(&json!({
            "operation": "create_terminal",
            "parameters": {
                "session_id": session.as_str(),
                "principal": to_value(&principal)?,
                "body": to_value(&request)?,
            },
        }));
        let key = key.as_str().to_owned();
        let plan = Plan::check(request, self.terminals.scrollback_cap)?;
        // Taken before anything starts, so a terminal recorded here has an
        // owner the shutdown waits for.
        let admitted = self.admit()?;

        let checked = {
            let (key, fingerprint, session) = (key.clone(), fingerprint.clone(), session.clone());
            self.blocking(move |store| {
                if let Some(response) = store
                    .keyed_response(&key, &fingerprint)
                    .map_err(store_error)?
                {
                    return Ok(Checked::Replayed(response));
                }
                let found = store.session(&session).map_err(store_error)?;
                if found.state == SessionState::Closed {
                    return Err(store_error(StoreError::SessionClosed { id: session }));
                }
                allow_terminal_input(store, &found.workspace_id, &principal)?;
                Ok(Checked::Fresh {
                    references: env_references(store)?,
                })
            })
            .await?
        };
        let references = match checked {
            Checked::Replayed(response) => return parse_response(&response),
            Checked::Fresh { references } => references,
        };

        let (command, new) = plan.command(&references)?;
        let scrollback = usize::try_from(new.scrollback_max_bytes).unwrap_or(usize::MAX);
        let host = TerminalHost::spawn(
            command,
            HostOptions {
                scrollback_bytes: scrollback,
                replay_bytes: scrollback,
            },
        )
        .await
        .map_err(|error| spawn_refusal(&new.command, error))?;
        let output_offset = host.output_position().total;

        let written = self
            .blocking(move |store| {
                store
                    .create_terminal_keyed(&session, &new, &key, &fingerprint, |committed| {
                        render(&CreateTerminalResponse {
                            terminal: protocol_terminal(
                                &committed.record,
                                Facts::starting(output_offset),
                            ),
                            seq: event_seq(committed)?,
                        })
                    })
                    .map_err(store_error)
            })
            .await;
        let written = match written {
            Ok(written) => written,
            Err(refusal) => {
                // Nothing of the terminal was recorded, so nothing of its
                // process may remain.
                let _ = host.shutdown().await;
                return Err(refusal);
            }
        };
        match &written {
            KeyedWrite::Replayed { .. } => {
                // A concurrent request with the same key recorded its own
                // terminal first.
                let _ = host.shutdown().await;
            }
            KeyedWrite::Applied { committed, .. } => {
                let record = &committed.record;
                tracing::info!(
                    terminal_id = %record.id,
                    workspace_id = %record.workspace_id,
                    "terminal created"
                );
                self.start_owner(host, record, admitted);
            }
        }
        self.answer(&written)
    }

    /// Registers the live terminal `record`, whose process `host` runs, and
    /// starts its owner, which holds `admitted` until it recorded the
    /// terminal's end.
    fn start_owner(&self, host: TerminalHost, record: &store::Terminal, admitted: Admitted) {
        let (commands, receiver) = mpsc::channel(COMMANDS);
        let live = Arc::new(Live {
            id: record.id.clone(),
            workspace_id: record.workspace_id.clone(),
            commands,
            input: Input {
                writer: Mutex::new(Some(host.writer())),
                writing: AsyncMutex::new(()),
                signalling: AsyncMutex::new(()),
                keys: Mutex::new(RecentKeys::default()),
            },
            resizing: AsyncMutex::new(()),
            end: watch::Sender::new(None),
            persisted: watch::Sender::new(None),
        });
        self.terminals.registry.insert(Arc::clone(&live));
        let owner = Owner {
            host,
            live,
            commands: receiver,
            store: Arc::clone(&self.store),
            signals: self.advanced.clone(),
            registry: self.terminals.registry.clone(),
            files: self.terminals.files.clone(),
            persisted: None,
            phase: self.lifecycle.phase.subscribe(),
            _admitted: admitted,
        };
        tokio::spawn(owner.run());
    }

    /// How many terminals are live; [`Service::shut_down`] stops each.
    pub(super) fn live_terminals(&self) -> usize {
        self.terminals.registry.len()
    }

    /// The terminal `terminal_id` as it stands.
    pub async fn show_terminal(
        &self,
        terminal_id: &str,
    ) -> Result<ShowTerminalResponse, ErrorBody> {
        let id = parse_terminal_id(terminal_id)?;
        let terminal = self.terminal_now(&id).await?;
        Ok(ShowTerminalResponse { terminal })
    }

    /// The protocol record of the terminal `id`, with its live offsets when
    /// it is live and its file's otherwise.
    async fn terminal_now(&self, id: &BlockId) -> Result<protocol::Terminal, ErrorBody> {
        if let Some(live) = self.terminals.registry.get(id)
            && let Some(status) = live.ask(|reply| Command::Status { reply }).await
        {
            let status = status.map_err(terminal_failure)?;
            let persisted = *live.persisted.borrow();
            let record = self.terminal_record(id).await?;
            return Ok(protocol_terminal(
                &record,
                Facts {
                    output_offset: status.position.total,
                    persisted_offset: persisted,
                    dropped: TerminalDrop {
                        dropped_output_bytes: status.position.first_retained,
                        scrollback_rows: count(status.scrollback_rows),
                    },
                },
            ));
        }
        let files = self.terminals.files.clone();
        let probe = id.clone();
        let (record, meta) = self
            .blocking(move |store| {
                let record = store.terminal(&probe).map_err(store_error)?;
                let meta = files.meta(&probe).map_err(internal)?;
                Ok((record, meta))
            })
            .await?;
        Ok(protocol_terminal(
            &record,
            Facts::not_live(&record, meta.as_ref()),
        ))
    }

    /// The store record of the terminal `id`.
    async fn terminal_record(&self, id: &BlockId) -> Result<store::Terminal, ErrorBody> {
        let id = id.clone();
        self.blocking(move |store| store.terminal(&id).map_err(store_error))
            .await
    }

    /// The snapshot of the terminal `terminal_id`, with at most
    /// `scrollback` rows of history when asked; see "Snapshots" in the
    /// module documentation.
    pub async fn terminal_snapshot(
        &self,
        terminal_id: &str,
        scrollback: Option<u64>,
    ) -> Result<TerminalSnapshotResponse, ErrorBody> {
        let id = parse_terminal_id(terminal_id)?;
        let rows = scrollback.map(|rows| {
            usize::try_from(rows.min(MAX_SNAPSHOT_SCROLLBACK_ROWS)).unwrap_or(usize::MAX)
        });
        if let Some(live) = self.terminals.registry.get(&id)
            && let Some(look) = live
                .ask(|reply| Command::Look {
                    scrollback: rows,
                    reply,
                })
                .await
        {
            let look = look.map_err(terminal_failure)?;
            return Ok(TerminalSnapshotResponse {
                terminal_id: id.as_str().to_owned(),
                state: look.state,
                output_offset: look.offset,
                screen: wire_screen(&look.screen),
                scrollback: look.scrollback,
            });
        }
        let files = self.terminals.files.clone();
        let probe = id.clone();
        let (record, persisted) = self
            .blocking(move |store| {
                let record = store.terminal(&probe).map_err(store_error)?;
                Ok((record, files.read(&probe)))
            })
            .await?;
        let state = protocol_state(&record);
        let decoded = task::spawn_blocking(move || restore(&id, persisted, rows))
            .await
            .map_err(|error| internal(format!("a terminal task failed: {error}")))??;
        Ok(TerminalSnapshotResponse {
            terminal_id: record.id.as_str().to_owned(),
            state,
            output_offset: decoded.offset,
            screen: wire_screen(&decoded.screen),
            scrollback: decoded.scrollback,
        })
    }

    /// Writes the input `request` of `principal` to the terminal
    /// `terminal_id` under the idempotency key `key`; see "Input" in the
    /// module documentation.
    pub async fn terminal_input(
        &self,
        terminal_id: &str,
        key: &IdempotencyKey,
        request: TerminalInputRequest,
        principal: Principal,
    ) -> Result<TerminalInputResponse, ErrorBody> {
        let id = parse_terminal_id(terminal_id)?;
        let bytes = request.bytes().map_err(|_| {
            ErrorBody::new(
                ErrorCode::InvalidRequest,
                "the data of terminal input is not standard base64 with padding",
            )
        })?;
        if bytes.is_empty() || bytes.len() > MAX_TERMINAL_INPUT_BYTES {
            return Err(ErrorBody::new(
                ErrorCode::InvalidRequest,
                format!(
                    "terminal input holds 1 to {MAX_TERMINAL_INPUT_BYTES} bytes, not {}",
                    bytes.len()
                ),
            ));
        }
        let live = self.driven(&id, &principal, "takes no input").await?;
        let fingerprint = digest(&json!({
            "operation": "terminal_input",
            "parameters": {
                "terminal_id": id.as_str(),
                "principal": to_value(&principal)?,
                "body": to_value(&request)?,
            },
        }));
        let key = key.as_str().to_owned();
        let _writing = live.input.writing.lock().await;
        match lock(&live.input.keys).find(&key, &fingerprint) {
            Kept::New => {}
            Kept::Same(response) => return parse_response(&response),
            Kept::Other => return Err(key_reused(&key)),
        }
        if live.ended() {
            return Err(not_running(&id, "takes no input"));
        }
        let writer = lock(&live.input.writer).clone();
        let Some(writer) = writer else {
            return Err(not_running(&id, "takes no input"));
        };
        if let Err(error) = writer.write(&bytes).await {
            if live.ended() || matches!(error, PtyError::Reaped | PtyError::Closed) {
                return Err(not_running(&id, "takes no input"));
            }
            return Err(internal(format!(
                "cannot write to terminal {id}: {}",
                TerminalError::from(error)
            )));
        }
        let response = TerminalInputResponse {
            terminal_id: id.as_str().to_owned(),
            written: count(bytes.len()),
        };
        let text = render(&response).map_err(internal)?;
        lock(&live.input.keys).keep(key, fingerprint, text);
        Ok(response)
    }

    /// Resizes the terminal `terminal_id` for `principal`; see "Resize" in
    /// the module documentation.
    pub async fn resize_terminal(
        &self,
        terminal_id: &str,
        request: ResizeTerminalRequest,
        principal: Principal,
    ) -> Result<ResizeTerminalResponse, ErrorBody> {
        let id = parse_terminal_id(terminal_id)?;
        if !request.size.is_valid() {
            return Err(size_refusal(request.size));
        }
        let live = self.driven(&id, &principal, "cannot be resized").await?;
        let size = Size {
            rows: request.size.rows,
            cols: request.size.cols,
        };
        let resizing = live.resizing.lock().await;
        live.ask(|reply| Command::Resize { size, reply })
            .await
            .ok_or_else(|| not_running(&id, "cannot be resized"))?
            .map_err(terminal_failure)?;
        let probe = id.clone();
        let committed = self
            .blocking(move |store| {
                store
                    .resize_terminal(
                        &probe,
                        store::TerminalSize {
                            rows: size.rows,
                            cols: size.cols,
                        },
                    )
                    .map_err(store_error)
            })
            .await?;
        let seq = committed.event.as_ref().map(|event| event.seq);
        if let Some(event) = &committed.event {
            self.advanced(&event.workspace_id, event.seq);
            tracing::debug!(terminal_id = %id, rows = size.rows, cols = size.cols, "terminal resized");
        }
        let terminal = self.terminal_now(&id).await?;
        drop(resizing);
        Ok(ResizeTerminalResponse { terminal, seq })
    }

    /// Sends the signal of `request` of `principal` to the process of the
    /// terminal `terminal_id` under the idempotency key `key`; see
    /// "Signals" in the module documentation.
    pub async fn signal_terminal(
        &self,
        terminal_id: &str,
        key: &IdempotencyKey,
        request: SignalTerminalRequest,
        principal: Principal,
    ) -> Result<SignalTerminalResponse, ErrorBody> {
        let id = parse_terminal_id(terminal_id)?;
        let signal = match &request.signal {
            TerminalSignal::Interrupt => Signal::Interrupt,
            TerminalSignal::Terminate => Signal::Terminate,
            TerminalSignal::Hangup => Signal::Hangup,
            TerminalSignal::Kill => Signal::Kill,
            TerminalSignal::Unknown(name) => {
                return Err(ErrorBody::new(
                    ErrorCode::InvalidRequest,
                    format!(
                        "`{}` is not a signal: send interrupt, terminate, hangup or kill",
                        name.escape_default()
                    ),
                ));
            }
        };
        let live = self.driven(&id, &principal, "takes no signal").await?;
        let fingerprint = digest(&json!({
            "operation": "signal_terminal",
            "parameters": {
                "terminal_id": id.as_str(),
                "principal": to_value(&principal)?,
                "body": to_value(&request)?,
            },
        }));
        let key = key.as_str().to_owned();
        let _signalling = live.input.signalling.lock().await;
        match lock(&live.input.keys).find(&key, &fingerprint) {
            Kept::New => {}
            Kept::Same(response) => return parse_response(&response),
            Kept::Other => return Err(key_reused(&key)),
        }
        live.ask(|reply| Command::Signal { signal, reply })
            .await
            .ok_or_else(|| not_running(&id, "takes no signal"))??;
        tracing::info!(terminal_id = %id, signal = request.signal.as_str(), "terminal signalled");
        let response = SignalTerminalResponse {
            terminal: self.terminal_now(&id).await?,
        };
        let text = render(&response).map_err(internal)?;
        lock(&live.input.keys).keep(key, fingerprint, text);
        Ok(response)
    }

    /// The live terminal `id` that `principal` drives with input, a resize
    /// or a signal: the policy decides first, then a terminal that is not
    /// running is refused, its refusal saying it `refuses`.
    async fn driven(
        &self,
        id: &BlockId,
        principal: &Principal,
        refuses: &str,
    ) -> Result<Arc<Live>, ErrorBody> {
        let live = self.terminals.registry.get(id);
        let probe = id.clone();
        let workspace_id = live.as_ref().map(|live| live.workspace_id.clone());
        let principal = principal.clone();
        self.blocking(move |store| {
            // A terminal that is not live is read for its workspace, and an
            // unknown one refused, before the policy decides.
            let workspace_id = match workspace_id {
                Some(workspace_id) => workspace_id,
                None => store.terminal(&probe).map_err(store_error)?.workspace_id,
            };
            allow_terminal_input(store, &workspace_id, &principal)
        })
        .await?;
        match live {
            Some(live) if !live.ended() => Ok(live),
            _ => Err(not_running(id, refuses)),
        }
    }

    /// Follows the output of the terminal `terminal_id` from the offset
    /// `from`; see "Following the output" in the module documentation.
    pub async fn follow_terminal(
        &self,
        terminal_id: &str,
        from: u64,
    ) -> Result<FollowAnswer, ErrorBody> {
        let id = parse_terminal_id(terminal_id)?;
        if let Some(live) = self.terminals.registry.get(&id)
            && let Some(following) = live.ask(|reply| Command::Follow { from, reply }).await
        {
            return Ok(match following {
                Followed::Refused(refused) => FollowAnswer::ResnapshotRequired(refused),
                Followed::Subscribed {
                    subscription,
                    output_offset,
                } => FollowAnswer::Following(OutputStream::follow(
                    subscription,
                    from,
                    output_offset,
                    &live,
                    self.lifecycle.phase.subscribe(),
                )),
            });
        }
        let files = self.terminals.files.clone();
        let probe = id.clone();
        let (record, meta) = self
            .blocking(move |store| {
                let record = store.terminal(&probe).map_err(store_error)?;
                let meta = files.meta(&probe).map_err(internal)?;
                Ok((record, meta))
            })
            .await?;
        let facts = Facts::not_live(&record, meta.as_ref());
        let Some(ended) = ended_of(&record, facts.output_offset) else {
            return Err(not_running(
                &id,
                "is not run by this daemon and has no output",
            ));
        };
        if from != facts.output_offset {
            return Ok(FollowAnswer::ResnapshotRequired(
                TerminalResnapshotRequired {
                    first_available_offset: facts.output_offset,
                    output_offset: facts.output_offset,
                },
            ));
        }
        Ok(FollowAnswer::Following(OutputStream::finished(from, ended)))
    }
}

/// What a creation found before it starts anything.
enum Checked {
    /// The key was used before for the same request, with this response.
    Replayed(String),
    /// The request may go on; a creation may not name these variables.
    Fresh { references: HashSet<String> },
}

/// A creation's request, checked; see "Creating" in the module
/// documentation.
struct Plan {
    command: String,
    args: Vec<String>,
    working_directory: String,
    env: Vec<(String, Option<String>)>,
    size: TerminalSize,
    scrollback_max_bytes: u64,
}

impl Plan {
    /// Checks `request`, lowering its scrollback cap to `cap`.
    fn check(request: CreateTerminalRequest, cap: u64) -> Result<Self, ErrorBody> {
        let invalid = |message: String| ErrorBody::new(ErrorCode::InvalidRequest, message);
        if request.command.is_empty() || request.command.contains('\0') {
            return Err(invalid(
                "a terminal needs a command without a NUL character".to_owned(),
            ));
        }
        if let Some(argument) = request.args.iter().find(|argument| argument.contains('\0')) {
            return Err(invalid(format!(
                "the argument `{}` holds a NUL character",
                argument.escape_default()
            )));
        }
        let size = request.size.unwrap_or_default();
        if !size.is_valid() {
            return Err(size_refusal(size));
        }
        let working_directory = match request.working_directory {
            Some(directory) => directory,
            None => std::env::var("HOME").map_err(|_| {
                invalid(
                    "no working directory was given and the daemon has no HOME to start in"
                        .to_owned(),
                )
            })?,
        };
        if !working_directory.starts_with('/') || working_directory.contains('\0') {
            return Err(invalid(format!(
                "the working directory `{}` is not an absolute path",
                working_directory.escape_default()
            )));
        }
        let mut env: Vec<(String, Option<String>)> = Vec::with_capacity(request.env.len());
        for variable in request.env {
            let name = variable.name;
            if !protocol::TerminalEnvVar::is_valid_name(&name) {
                return Err(invalid(format!(
                    "`{}` cannot name an environment variable",
                    name.escape_default()
                )));
            }
            if name == "TERM" {
                return Err(invalid(format!(
                    "TERM is not given: the daemon sets it to {TERM_VALUE}"
                )));
            }
            if env.iter().any(|(given, _)| *given == name) {
                return Err(invalid(format!("the variable {name} is named twice")));
            }
            if variable
                .value
                .as_ref()
                .is_some_and(|value| value.contains('\0'))
            {
                return Err(invalid(format!(
                    "the value of the variable {name} holds a NUL character"
                )));
            }
            env.push((name, variable.value));
        }
        Ok(Self {
            command: request.command,
            args: request.args,
            working_directory,
            env,
            size,
            scrollback_max_bytes: request
                .scrollback_max_bytes
                .map_or(cap, |asked| asked.min(cap)),
        })
    }

    /// The command to spawn and the terminal to record, refusing a variable
    /// a source uses as its password reference, one of `references`.
    fn command(self, references: &HashSet<String>) -> Result<(PtyCommand, NewTerminal), ErrorBody> {
        if let Some((name, _)) = self.env.iter().find(|(name, _)| references.contains(name)) {
            return Err(ErrorBody::new(
                ErrorCode::InvalidRequest,
                format!(
                    "the variable {name} holds a source's password and is never given to a \
                     terminal"
                ),
            ));
        }
        let (env, env_names) = build_environment(self.env, |name| std::env::var_os(name));
        let size = Size {
            rows: self.size.rows,
            cols: self.size.cols,
        };
        let command = PtyCommand::new(&self.command, size)
            .args(&self.args)
            .envs(env)
            .current_dir(&self.working_directory);
        let new = NewTerminal {
            command: self.command,
            args: self.args,
            working_directory: self.working_directory,
            env_names,
            size: store::TerminalSize {
                rows: size.rows,
                cols: size.cols,
            },
            scrollback_max_bytes: self.scrollback_max_bytes,
        };
        Ok((command, new))
    }
}

/// The environment of a terminal's process and the names it records: each
/// variable of `given` with its value, or with the value `daemon` answers
/// for it when it has none, left out when that is none too, and `TERM` set
/// to [`TERM_VALUE`]; nothing else.
fn build_environment(
    given: Vec<(String, Option<String>)>,
    daemon: impl Fn(&str) -> Option<OsString>,
) -> (Vec<(OsString, OsString)>, Vec<String>) {
    let mut env = Vec::with_capacity(given.len() + 1);
    let mut names = Vec::with_capacity(given.len());
    for (name, value) in given {
        let value = match value {
            Some(value) => Some(OsString::from(value)),
            None => daemon(&name),
        };
        if let Some(value) = value {
            env.push((OsString::from(&name), value));
            names.push(name);
        }
    }
    env.push((OsString::from("TERM"), OsString::from(TERM_VALUE)));
    (env, names)
}

/// The names of the environment variables any registered source uses as
/// its password reference.
pub(super) fn env_references(store: &Store) -> Result<HashSet<String>, ErrorBody> {
    let mut names = HashSet::new();
    for workspace in store.workspaces().map_err(store_error)? {
        for source in store.sources(&workspace.id).map_err(store_error)? {
            if let Some(SecretRef::Env { name }) = reference(&source) {
                names.insert(name);
            }
        }
    }
    Ok(names)
}

/// Refuses `principal` driving a terminal of the workspace `workspace_id`
/// unless the workspace's approval policy allows terminal input for it;
/// see "Policy" in the module documentation.
fn allow_terminal_input(
    store: &Store,
    workspace_id: &WorkspaceId,
    principal: &Principal,
) -> Result<(), ErrorBody> {
    let policy = store
        .approval_policy(workspace_id)
        .map_err(store_error)?
        .unwrap_or_default();
    match policy.decide(
        &ActionKind::TerminalInput,
        &policy_principal(store, principal)?,
    ) {
        Outcome::Allow => Ok(()),
        Outcome::Deny | Outcome::NeedsApproval => {
            let who = match principal {
                Principal::Device { device_id } => format!("device {device_id}"),
                Principal::LocalOwner | Principal::Unknown => "the requester".to_owned(),
            };
            tracing::info!(workspace_id = %workspace_id, "terminal input denied by the policy");
            Err(ErrorBody::new(
                ErrorCode::PolicyDenied,
                format!("{who} holds no terminal input grant"),
            ))
        }
    }
}

/// The task that holds a live terminal's host; see "The owner of a
/// terminal" in the module documentation.
struct Owner {
    host: TerminalHost,
    live: Arc<Live>,
    commands: mpsc::Receiver<Command>,
    store: Arc<Store>,
    signals: Signals,
    registry: Registry,
    files: ScreenFiles,
    /// The output offset and size of the last screen persisted.
    persisted: Option<(Offset, Size)>,
    /// The phase of the service, watched for its shutdown.
    phase: watch::Receiver<Phase>,
    /// Held until the terminal's end is recorded, so the shutdown waits for
    /// it.
    _admitted: Admitted,
}

/// Why the owner of a terminal stopped waiting for its process.
enum Stop {
    /// The process ended by itself or by a signal a client sent.
    Exited,
    /// The service is shutting down.
    ShuttingDown,
}

impl Stop {
    /// The end the output streams are told when the store did not record
    /// one, the output having ended at `total`.
    fn unrecorded(&self, total: Offset) -> TerminalEnded {
        let (state, reason) = match self {
            Self::Exited => (TerminalState::Exited, TerminalExitReason::ProcessExited),
            Self::ShuttingDown => (
                TerminalState::Interrupted,
                TerminalExitReason::DaemonShutdown,
            ),
        };
        TerminalEnded {
            state,
            exit_status: None,
            exit_reason: Some(reason),
            output_offset: total,
        }
    }
}

/// The end of a terminal its owner records.
enum Ending {
    /// The process ended like this.
    Exited(Exit),
    /// The shutdown killed the process, which was reaped like this, if it
    /// was.
    Interrupted(Option<Exit>),
}

/// The store's status of a process that ended like `exit`.
fn exit_status(exit: Exit) -> TerminalExitStatus {
    match exit {
        Exit::Code(code) => TerminalExitStatus::Code(code),
        Exit::Signal(signal) => TerminalExitStatus::Signal(signal),
    }
}

impl Owner {
    async fn run(mut self) {
        let mut persist = time::interval(PERSIST_INTERVAL);
        persist.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let (stop, exit) = loop {
            tokio::select! {
                Some(command) = self.commands.recv() => {
                    self.serve(command, &TerminalState::Running).await;
                }
                exit = self.host.wait() => break (Stop::Exited, exit),
                () = Lifecycle::reached(&mut self.phase, Phase::ShuttingDown) => {
                    break (Stop::ShuttingDown, self.kill().await);
                }
                _ = persist.tick() => self.persist().await,
            }
        };
        let id = self.live.id.clone();
        if time::timeout(OUTPUT_END_GRACE, self.host.output_ended())
            .await
            .is_err()
        {
            tracing::warn!(
                terminal_id = %id,
                "the terminal's output did not end once its process was reaped"
            );
        }
        self.persisted = None;
        self.persist().await;
        let total = self.host.output_position().total;
        let exit = match exit {
            Ok(exit) => Some(exit),
            Err(error) => {
                tracing::warn!(terminal_id = %id, error = %error, "cannot reap the terminal's process");
                None
            }
        };
        let ending = match stop {
            Stop::Exited => exit.map(Ending::Exited),
            Stop::ShuttingDown => Some(Ending::Interrupted(exit)),
        };
        let recorded = match ending {
            Some(ending) => self.record_end(ending, total).await,
            None => None,
        };
        let ended = recorded.unwrap_or_else(|| stop.unrecorded(total));
        let state = ended.state.clone();
        self.live.end.send_replace(Some(ended));
        self.registry.remove(&id);
        // The requests sent before it left the registry are still answered
        // from the host.
        self.commands.close();
        while let Some(command) = self.commands.recv().await {
            self.serve(command, &state).await;
        }
        *lock(&self.live.input.writer) = None;
        if let Err(error) = self.host.shutdown().await {
            tracing::warn!(terminal_id = %id, error = %error, "cannot shut the terminal down");
        }
    }

    /// Kills the process with `SIGKILL` for the shutdown and reaps it.
    async fn kill(&mut self) -> Result<Exit, TerminalError> {
        if let Err(error) = self.host.signal(Signal::Kill) {
            // The reap below still answers how the process ended.
            tracing::warn!(terminal_id = %self.live.id, error = %error, "cannot kill the terminal's process");
        }
        self.host.wait().await
    }

    /// Records the end `ending` after the process wrote `total` bytes,
    /// raises the advanced signal after the commit, and answers the end the
    /// store holds.
    async fn record_end(&self, ending: Ending, total: Offset) -> Option<TerminalEnded> {
        let store = Arc::clone(&self.store);
        let id = self.live.id.clone();
        let written = task::spawn_blocking(move || {
            let committed = match ending {
                Ending::Exited(exit) => store.exit_terminal(&id, exit_status(exit), total),
                Ending::Interrupted(exit) => store.interrupt_terminal(
                    &id,
                    TerminalInterruption::DaemonShutdown {
                        exit_status: exit.map(exit_status),
                    },
                    total,
                ),
            };
            match committed {
                Ok(committed) => Ok((committed.record, committed.event)),
                // Something else ended it first.
                Err(StoreError::TerminalNotRunning { .. }) => {
                    store.terminal(&id).map(|record| (record, None))
                }
                Err(error) => Err(error),
            }
        })
        .await;
        match written {
            Ok(Ok((record, event))) => {
                if let Some(event) = event {
                    self.signals.raise(&event.workspace_id, event.seq);
                }
                tracing::info!(
                    terminal_id = %record.id,
                    state = record.state.as_str(),
                    "terminal ended"
                );
                ended_of(&record, record.final_output_offset.unwrap_or(total))
            }
            Ok(Err(error)) => {
                tracing::warn!(terminal_id = %self.live.id, error = %error, "cannot record the end of the terminal");
                None
            }
            Err(error) => {
                tracing::warn!(terminal_id = %self.live.id, error = %error, "a terminal task failed");
                None
            }
        }
    }

    /// Answers `command`, the terminal being in `state`.
    async fn serve(&mut self, command: Command, state: &TerminalState) {
        // A requester that went away no longer needs its answer.
        match command {
            Command::Resize { size, reply } => {
                let resized = if self.host.size() == size {
                    Ok(())
                } else {
                    self.host.resize(size).await
                };
                let _ = reply.send(resized);
            }
            Command::Signal { signal, reply } => {
                let sent = if *state == TerminalState::Running {
                    self.host.signal(signal).map_err(terminal_failure)
                } else {
                    Err(not_running(&self.live.id, "takes no signal"))
                };
                let _ = reply.send(sent);
            }
            Command::Look { scrollback, reply } => {
                let _ = reply.send(self.look(scrollback, state).await);
            }
            Command::Status { reply } => {
                let status = self.host.scrollback_rows().await.map(|rows| LiveStatus {
                    position: self.host.output_position(),
                    scrollback_rows: rows.value,
                });
                let _ = reply.send(status);
            }
            Command::Follow { from, reply } => {
                let position = self.host.output_position();
                let following = match self.host.subscribe_from(from) {
                    Ok(subscription) => Followed::Subscribed {
                        subscription,
                        output_offset: position.total,
                    },
                    Err(_) => Followed::Refused(TerminalResnapshotRequired {
                        first_available_offset: position.first_retained,
                        output_offset: position.total,
                    }),
                };
                let _ = reply.send(following);
            }
        }
    }

    /// The screen and, when asked, rows of history at the same offset.
    async fn look(
        &self,
        scrollback: Option<usize>,
        state: &TerminalState,
    ) -> Result<Look, TerminalError> {
        let mut attempts = 0;
        loop {
            attempts += 1;
            let screen = self.host.screen().await?;
            let Some(rows) = scrollback else {
                return Ok(Look {
                    state: state.clone(),
                    offset: screen.offset,
                    screen: screen.value,
                    scrollback: None,
                });
            };
            let history = self.host.scrollback(rows).await?;
            if history.offset == screen.offset || attempts >= SNAPSHOT_ATTEMPTS {
                return Ok(Look {
                    state: state.clone(),
                    offset: screen.offset,
                    screen: screen.value,
                    scrollback: Some(history.value.text),
                });
            }
        }
    }

    /// Persists the screen when its output offset or its size moved since
    /// the last time; a failure leaves the previous file and is logged.
    async fn persist(&mut self) {
        let size = self.host.size();
        let total = self.host.output_position().total;
        if self.persisted == Some((total, size)) {
            return;
        }
        let id = self.live.id.clone();
        let version = match terminal::emulator_version() {
            Ok(version) => version,
            Err(error) => {
                tracing::warn!(terminal_id = %id, error = %error, "cannot persist the terminal's screen");
                return;
            }
        };
        let snapshot = match self.host.snapshot().await {
            Ok(snapshot) => snapshot,
            Err(error) => {
                tracing::warn!(terminal_id = %id, error = %error, "cannot persist the terminal's screen");
                return;
            }
        };
        let scrollback_rows = self
            .host
            .scrollback_rows()
            .await
            .map_or(0, |rows| count(rows.value));
        let offset = snapshot.offset;
        let bytes = snapshot.value.into_bytes();
        let meta = ScreenMeta {
            emulator_version: version.to_owned(),
            output_offset: offset,
            rows: size.rows,
            cols: size.cols,
            scrollback_rows,
            snapshot_bytes: count(bytes.len()),
        };
        let files = self.files.clone();
        let target = id.clone();
        let written = task::spawn_blocking(move || files.write(&target, &meta, &bytes)).await;
        match written {
            Ok(Ok(())) => {
                self.persisted = Some((offset, size));
                self.live.persisted.send_replace(Some(offset));
            }
            Ok(Err(error)) => {
                tracing::warn!(terminal_id = %id, error = %error, "cannot persist the terminal's screen");
            }
            Err(error) => {
                tracing::warn!(terminal_id = %id, error = %error, "a terminal task failed");
            }
        }
    }
}

/// The answer to following a terminal's output.
#[derive(Debug)]
pub enum FollowAnswer {
    /// The offset can be followed.
    Following(OutputStream),
    /// The offset is outside the retained output; nothing was sent.
    ResnapshotRequired(TerminalResnapshotRequired),
}

/// Why an output stream ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputEnd {
    /// The terminal ended and every byte of its output was yielded.
    Ended(TerminalEnded),
    /// The client did not keep up, or fell behind the replay ring; it takes
    /// a new snapshot.
    ResnapshotRequired(TerminalResnapshotRequired),
    /// The daemon is shutting down.
    GoingAway,
    /// The stream failed.
    Failed(ErrorBody),
}

/// What [`OutputStream::next`] yields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputNext {
    /// The next bytes of the output, at their offset.
    Output(Output),
    /// The stream ended; it yields nothing more.
    End(OutputEnd),
}

/// One client's stream of a terminal's output from an offset; see
/// "Following the output" in the module documentation.
///
/// Dropping it stops its feeder.
#[derive(Debug)]
pub struct OutputStream {
    from: u64,
    output_offset: u64,
    chunks: QueueReceiver,
    end: Option<oneshot::Receiver<OutputEnd>>,
    /// The end that comes after the chunks still queued, once the feeder
    /// settled it.
    last: Option<OutputEnd>,
    feeder: Option<JoinHandle<()>>,
}

impl OutputStream {
    /// The stream of `subscription`, from `from`, of the live terminal
    /// `live`, whose output offset was `output_offset`.
    fn follow(
        subscription: Subscription,
        from: u64,
        output_offset: u64,
        live: &Arc<Live>,
        phase: watch::Receiver<Phase>,
    ) -> Self {
        let (chunks, receiver) = output_queue();
        let (settle, end) = oneshot::channel();
        let feeder = OutputFeeder {
            subscription,
            chunks,
            live: Arc::clone(live),
            phase,
        };
        Self {
            from,
            output_offset,
            chunks: receiver,
            end: Some(end),
            last: None,
            feeder: Some(tokio::spawn(feeder.run(settle))),
        }
    }

    /// The stream of a terminal that ended at `from`, which yields nothing
    /// but `ended`.
    fn finished(from: u64, ended: TerminalEnded) -> Self {
        let (_, chunks) = output_queue();
        Self {
            from,
            output_offset: from,
            chunks,
            end: None,
            last: Some(OutputEnd::Ended(ended)),
            feeder: None,
        }
    }

    /// The offset the stream starts from.
    pub fn from(&self) -> u64 {
        self.from
    }

    /// The terminal's output offset when the follow was accepted: the bytes
    /// up to it are replay.
    pub fn output_offset(&self) -> u64 {
        self.output_offset
    }

    /// The next bytes of the output, or how the stream ended.
    ///
    /// [`OutputEnd::Ended`] comes after every chunk still queued; any other
    /// end wins over them. It is cancel safe.
    pub async fn next(&mut self) -> OutputNext {
        if self.last.is_none() {
            let Self { chunks, end, .. } = self;
            let Some(ending) = end.as_mut() else {
                return OutputNext::End(feeder_gone());
            };
            let next = tokio::select! {
                biased;
                ended = ending => {
                    *end = None;
                    Err(ended.unwrap_or_else(|_| feeder_gone()))
                }
                chunk = chunks.recv() => Ok(chunk),
            };
            let ended = match next {
                Ok(Some(chunk)) => return OutputNext::Output(chunk),
                // The feeder settles the end before it drops the queue.
                Ok(None) => self.settled().await,
                Err(ended) => ended,
            };
            if !matches!(ended, OutputEnd::Ended(_)) {
                return OutputNext::End(ended);
            }
            self.last = Some(ended);
        }
        match self.chunks.recv().await {
            Some(chunk) => OutputNext::Output(chunk),
            None => OutputNext::End(self.last.clone().unwrap_or_else(feeder_gone)),
        }
    }

    /// Waits for an end that wins over the chunks still queued, without
    /// taking chunks; once the terminal ended, this waits forever, as its
    /// chunks are still to be taken with [`OutputStream::next`].
    /// It is cancel safe.
    pub async fn ended(&mut self) -> OutputEnd {
        if self.last.is_none() {
            match self.settled().await {
                ended @ OutputEnd::Ended(_) => self.last = Some(ended),
                ended => return ended,
            }
        }
        std::future::pending().await
    }

    /// The end the feeder settled, once it did.
    async fn settled(&mut self) -> OutputEnd {
        let Some(ending) = self.end.as_mut() else {
            return feeder_gone();
        };
        let ended = ending.await.unwrap_or_else(|_| feeder_gone());
        self.end = None;
        ended
    }
}

impl Drop for OutputStream {
    fn drop(&mut self) {
        if let Some(feeder) = self.feeder.take() {
            feeder.abort();
        }
    }
}

fn feeder_gone() -> OutputEnd {
    OutputEnd::Failed(internal(
        "the output feeder stopped without an answer".to_owned(),
    ))
}

/// The task that reads one client's subscription and queues its chunks.
struct OutputFeeder {
    subscription: Subscription,
    chunks: QueueSender,
    live: Arc<Live>,
    phase: watch::Receiver<Phase>,
}

impl OutputFeeder {
    async fn run(mut self, settle: oneshot::Sender<OutputEnd>) {
        if let Some(ended) = self.feed().await {
            // When the stream is gone, nobody waits for the answer.
            let _ = settle.send(ended);
        }
    }

    /// Feeds the queue until the stream ends, answering why, or until the
    /// client is gone, answering `None`.
    async fn feed(&mut self) -> Option<OutputEnd> {
        loop {
            let next = tokio::select! {
                biased;
                () = Lifecycle::reached(&mut self.phase, Phase::GoingAway) => {
                    return Some(OutputEnd::GoingAway);
                }
                () = self.chunks.closed() => return None,
                next = self.subscription.recv() => next,
            };
            match next {
                Ok(Some(chunk)) => match self.chunks.push(chunk) {
                    Ok(()) => {}
                    Err(Refused::Full) => return Some(self.behind().await),
                    Err(Refused::Closed) => return None,
                },
                Ok(None) => return Some(self.end().await),
                Err(OutputError::Lagged { .. } | OutputError::Expired { .. }) => {
                    return Some(self.behind().await);
                }
                Err(error @ OutputError::Ahead { .. }) => {
                    return Some(OutputEnd::Failed(internal(error.to_string())));
                }
            }
        }
    }

    /// The end of a client that did not keep up.
    async fn behind(&self) -> OutputEnd {
        let position = self
            .live
            .ask(|reply| Command::Status { reply })
            .await
            .and_then(Result::ok)
            .map(|status| status.position);
        let (first_available_offset, output_offset) = match position {
            Some(position) => (position.first_retained, position.total),
            None => {
                let ended = self
                    .live
                    .end
                    .borrow()
                    .as_ref()
                    .map(|ended| ended.output_offset);
                let offset = ended.unwrap_or(self.subscription.offset());
                (offset, offset)
            }
        };
        OutputEnd::ResnapshotRequired(TerminalResnapshotRequired {
            first_available_offset,
            output_offset,
        })
    }

    /// The end once the output ended: the terminal's end, once its owner
    /// recorded it, or [`OutputEnd::GoingAway`] when the shutdown ended it.
    async fn end(&mut self) -> OutputEnd {
        let mut end = self.live.end.subscribe();
        tokio::select! {
            biased;
            () = Lifecycle::reached(&mut self.phase, Phase::GoingAway) => OutputEnd::GoingAway,
            ended = end.wait_for(Option::is_some) => match ended.as_deref() {
                Ok(Some(ended)) if ended.exit_reason == Some(TerminalExitReason::DaemonShutdown) => {
                    OutputEnd::GoingAway
                }
                Ok(Some(ended)) => OutputEnd::Ended(ended.clone()),
                _ => OutputEnd::Failed(internal(
                    "the terminal's owner stopped without recording its end".to_owned(),
                )),
            },
        }
    }
}

/// What the protocol record of a terminal holds besides its store record.
struct Facts {
    output_offset: u64,
    persisted_offset: Option<u64>,
    dropped: TerminalDrop,
}

impl Facts {
    /// The facts of a terminal whose process just started.
    fn starting(output_offset: u64) -> Self {
        Self {
            output_offset,
            persisted_offset: None,
            dropped: TerminalDrop::default(),
        }
    }

    /// The facts of a terminal that is not live, from its record and the
    /// metadata of its screen file: it retains no output.
    fn not_live(record: &store::Terminal, meta: Option<&ScreenMeta>) -> Self {
        let persisted_offset = meta.map(|meta| meta.output_offset);
        let output_offset = record.final_output_offset.or(persisted_offset).unwrap_or(0);
        Self {
            output_offset,
            persisted_offset,
            dropped: TerminalDrop {
                dropped_output_bytes: output_offset,
                scrollback_rows: meta.map_or(0, |meta| meta.scrollback_rows),
            },
        }
    }
}

/// The protocol record of the store's terminal `record` with `facts`.
fn protocol_terminal(record: &store::Terminal, facts: Facts) -> protocol::Terminal {
    protocol::Terminal {
        id: record.id.as_str().to_owned(),
        workspace_id: record.workspace_id.as_str().to_owned(),
        session_id: record.session_id.as_str().to_owned(),
        command: record.command.clone(),
        args: record.args.clone(),
        working_directory: record.working_directory.clone(),
        env_names: record.env_names.clone(),
        size: TerminalSize {
            rows: record.size.rows,
            cols: record.size.cols,
        },
        state: protocol_state(record),
        exit_status: record.exit_status.map(protocol_exit_status),
        exit_reason: record
            .exit_reason
            .map(|reason| TerminalExitReason::parse(reason.as_str())),
        scrollback_max_bytes: record.scrollback_max_bytes,
        dropped: facts.dropped,
        output_offset: facts.output_offset,
        persisted_offset: facts.persisted_offset,
        created_at: record.created_at,
        updated_at: record.updated_at,
        ended_at: record.ended_at,
    }
}

fn protocol_state(record: &store::Terminal) -> TerminalState {
    TerminalState::parse(record.state.as_str())
}

fn protocol_exit_status(status: TerminalExitStatus) -> protocol::TerminalExitStatus {
    match status {
        TerminalExitStatus::Code(code) => protocol::TerminalExitStatus::Code { code },
        TerminalExitStatus::Signal(signal) => protocol::TerminalExitStatus::Signal { signal },
    }
}

/// The end of the terminal `record` at `output_offset`, or `None` while it
/// is recorded `running`.
fn ended_of(record: &store::Terminal, output_offset: u64) -> Option<TerminalEnded> {
    let state = protocol_state(record);
    state.is_ended().then(|| TerminalEnded {
        state,
        exit_status: record.exit_status.map(protocol_exit_status),
        exit_reason: record
            .exit_reason
            .map(|reason| TerminalExitReason::parse(reason.as_str())),
        output_offset,
    })
}

/// The screen of a screen file, decoded.
struct Restored {
    offset: u64,
    screen: Screen,
    scrollback: Option<Vec<String>>,
}

/// Decodes the screen file `persisted` of the terminal `id` with at most
/// `rows` rows of history; it blocks.
fn restore(
    id: &BlockId,
    persisted: Result<Option<(ScreenMeta, Snapshot)>, String>,
    rows: Option<usize>,
) -> Result<Restored, ErrorBody> {
    let unavailable = |reason: String| {
        ErrorBody::new(
            ErrorCode::TerminalScreenUnavailable,
            format!("the persisted screen of terminal {id} {reason}"),
        )
    };
    let (meta, snapshot) = match persisted {
        Ok(Some(persisted)) => persisted,
        Ok(None) => return Err(unavailable("is missing".to_owned())),
        Err(error) => return Err(unavailable(format!("cannot be read: {error}"))),
    };
    let linked = terminal::emulator_version().map_err(terminal_failure)?;
    if meta.emulator_version != linked {
        return Err(unavailable(format!(
            "was written by libghostty-vt {}, not the linked {linked}",
            meta.emulator_version
        )));
    }
    let (screen, history) = snapshot
        .restore_with_scrollback(rows.unwrap_or(0))
        .map_err(|_| unavailable("cannot be decoded".to_owned()))?;
    Ok(Restored {
        offset: meta.output_offset,
        screen,
        scrollback: rows.map(|_| history.text),
    })
}

/// The protocol's cell grid of `screen`.
fn wire_screen(screen: &Screen) -> TerminalScreen {
    TerminalScreen {
        rows: screen.rows,
        cols: screen.cols,
        alternate: screen.alternate,
        cursor: TerminalCursor {
            row: screen.cursor.row,
            col: screen.cursor.col,
        },
        cells: screen
            .cells
            .iter()
            .map(|row| {
                row.iter()
                    .map(|cell| TerminalCell {
                        text: cell.text.clone(),
                        style: TerminalCellStyle {
                            fg: wire_color(cell.style.fg),
                            bg: wire_color(cell.style.bg),
                            bold: cell.style.bold,
                            italic: cell.style.italic,
                            faint: cell.style.faint,
                            inverse: cell.style.inverse,
                            underline: cell.style.underline,
                            strikethrough: cell.style.strikethrough,
                        },
                    })
                    .collect()
            })
            .collect(),
    }
}

fn wire_color(color: Color) -> TerminalColor {
    match color {
        Color::Default => TerminalColor::Default,
        Color::Palette(index) => TerminalColor::Palette { index },
        Color::Rgb(r, g, b) => TerminalColor::Rgb { r, g, b },
    }
}

/// The SHA-256 of the canonical text of `value`.
fn digest(value: &Value) -> [u8; 32] {
    Sha256::digest(canonical_json(value).as_bytes()).into()
}

/// The fingerprint the store keeps for `value`: the SHA-256 of its
/// canonical text, in lowercase hexadecimal, so no value of the request is
/// stored.
fn sealed(value: &Value) -> String {
    digest(value)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A count of bytes or rows as the protocol writes it.
fn count(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

/// The terminal ID `text`; a text that is not one names no terminal.
fn parse_terminal_id(text: &str) -> Result<BlockId, ErrorBody> {
    BlockId::parse(text).map_err(|_| {
        ErrorBody::new(
            ErrorCode::UnknownTerminal,
            format!("no terminal has the ID {text}"),
        )
    })
}

fn not_running(id: &BlockId, refuses: &str) -> ErrorBody {
    ErrorBody::new(
        ErrorCode::TerminalNotRunning,
        format!("terminal {id} is not running and {refuses}"),
    )
}

fn key_reused(key: &str) -> ErrorBody {
    store_error(StoreError::IdempotencyKeyReused {
        key: key.to_owned(),
    })
}

fn size_refusal(size: TerminalSize) -> ErrorBody {
    ErrorBody::new(
        ErrorCode::InvalidRequest,
        format!(
            "a terminal has 1 to {} rows and 1 to {} columns, not {} by {}",
            TerminalSize::MAX_ROWS,
            TerminalSize::MAX_COLS,
            size.rows,
            size.cols
        ),
    )
}

/// The refusal of a creation whose process could not start.
fn spawn_refusal(command: &str, error: TerminalError) -> ErrorBody {
    match error {
        TerminalError::Pty(PtyError::Spawn { source, .. }) => ErrorBody::new(
            ErrorCode::TerminalSpawnFailed,
            format!("cannot start {}: {source}", command.escape_default()),
        ),
        error => terminal_failure(error),
    }
}

fn terminal_failure(error: TerminalError) -> ErrorBody {
    internal(format!("the terminal failed: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn variables(names: &[(&str, Option<&str>)]) -> Vec<(String, Option<String>)> {
        names
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.map(str::to_owned)))
            .collect()
    }

    #[test]
    fn the_environment_holds_only_the_given_names_and_term() {
        let daemon = |name: &str| match name {
            "PATH" => Some(OsString::from("/usr/bin:/bin")),
            "SECRET" => Some(OsString::from("never")),
            _ => None,
        };
        let (env, names) = build_environment(
            variables(&[("LANG", Some("C.UTF-8")), ("PATH", None), ("MISSING", None)]),
            daemon,
        );
        assert_eq!(
            env,
            vec![
                (OsString::from("LANG"), OsString::from("C.UTF-8")),
                (OsString::from("PATH"), OsString::from("/usr/bin:/bin")),
                (OsString::from("TERM"), OsString::from(TERM_VALUE)),
            ]
        );
        assert_eq!(names, vec!["LANG".to_owned(), "PATH".to_owned()]);
        let (env, names) = build_environment(Vec::new(), daemon);
        assert_eq!(
            env,
            vec![(OsString::from("TERM"), OsString::from(TERM_VALUE))]
        );
        assert!(names.is_empty());
    }

    fn request(env: &[(&str, Option<&str>)]) -> CreateTerminalRequest {
        CreateTerminalRequest {
            command: "/bin/sh".to_owned(),
            args: Vec::new(),
            working_directory: Some("/tmp".to_owned()),
            env: env
                .iter()
                .map(|(name, value)| protocol::TerminalEnvVar {
                    name: (*name).to_owned(),
                    value: value.map(str::to_owned),
                })
                .collect(),
            size: None,
            scrollback_max_bytes: None,
        }
    }

    #[test]
    fn a_creation_is_checked_and_its_scrollback_lowered_to_the_cap() {
        let plan = Plan::check(request(&[("PATH", None)]), 1024).unwrap();
        assert_eq!(plan.size, TerminalSize::DEFAULT);
        assert_eq!(plan.scrollback_max_bytes, 1024);
        let mut lower = request(&[]);
        lower.scrollback_max_bytes = Some(10);
        assert_eq!(Plan::check(lower, 1024).unwrap().scrollback_max_bytes, 10);
        let mut higher = request(&[]);
        higher.scrollback_max_bytes = Some(4096);
        assert_eq!(
            Plan::check(higher, 1024).unwrap().scrollback_max_bytes,
            1024
        );

        let mut refused = vec![
            request(&[("TERM", Some("dumb"))]),
            request(&[("A=B", None)]),
            request(&[("", None)]),
            request(&[("PATH", None), ("PATH", Some("/bin"))]),
            request(&[("LANG", Some("C\0"))]),
        ];
        let mut empty = request(&[]);
        empty.command = String::new();
        refused.push(empty);
        let mut relative = request(&[]);
        relative.working_directory = Some("work".to_owned());
        refused.push(relative);
        let mut huge = request(&[]);
        huge.size = Some(TerminalSize { rows: 0, cols: 80 });
        refused.push(huge);
        for request in refused {
            let shown = format!("{request:?}");
            let refusal = Plan::check(request, 1024).err().unwrap();
            assert_eq!(refusal.code, ErrorCode::InvalidRequest, "{shown}");
        }
    }

    #[test]
    fn a_variable_a_source_reads_its_password_from_is_never_given() {
        let plan = Plan::check(request(&[("PATH", None), ("PGPASSWORD", None)]), 1024).unwrap();
        let references = HashSet::from(["PGPASSWORD".to_owned()]);
        let refusal = plan.command(&references).err().unwrap();
        assert_eq!(refusal.code, ErrorCode::InvalidRequest);
        assert!(
            refusal.message.contains("PGPASSWORD"),
            "{}",
            refusal.message
        );
    }

    #[test]
    fn recent_keys_answer_the_same_request_refuse_another_and_stay_bounded() {
        let mut keys = RecentKeys::default();
        keys.keep("k".to_owned(), [1; 32], "first".to_owned());
        assert!(matches!(keys.find("k", &[1; 32]), Kept::Same(response) if response == "first"));
        assert!(matches!(keys.find("k", &[2; 32]), Kept::Other));
        assert!(matches!(keys.find("other", &[1; 32]), Kept::New));
        for number in 0..RECENT_KEYS {
            keys.keep(format!("key-{number}"), [3; 32], String::new());
        }
        assert_eq!(keys.entries.len(), RECENT_KEYS);
        assert_eq!(keys.order.len(), RECENT_KEYS);
        assert!(
            matches!(keys.find("k", &[1; 32]), Kept::New),
            "the oldest key is forgotten"
        );
    }

    #[test]
    fn a_screen_file_header_reads_back_and_a_foreign_screen_is_refused() {
        let id = BlockId::mint().unwrap();
        let meta = ScreenMeta {
            emulator_version: "1.0.1".to_owned(),
            output_offset: 42,
            rows: 24,
            cols: 80,
            scrollback_rows: 3,
            snapshot_bytes: 5,
        };
        let header = format!(
            "{SCREEN_MAGIC}\n{}\n",
            serde_json::to_string(&meta).unwrap()
        );
        let mut file = header.as_bytes().to_vec();
        file.extend_from_slice(b"\nab\nc");
        let mut reader = io::Cursor::new(file);
        assert_eq!(read_meta(&id, &mut reader).unwrap(), meta);
        let mut rest = Vec::new();
        reader.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"\nab\nc");
        for foreign in [
            "something else\n{}\n",
            "",
            "noetaxis-terminal-screen 1\n{\n",
        ] {
            let refusal = read_meta(&id, &mut io::Cursor::new(foreign)).unwrap_err();
            assert!(refusal.contains(id.as_str()), "{refusal}");
        }

        let refusal = restore(&id, Ok(None), None).err().unwrap();
        assert_eq!(refusal.code, ErrorCode::TerminalScreenUnavailable);
        let refusal = restore(&id, Err("unreadable".to_owned()), None)
            .err()
            .unwrap();
        assert_eq!(refusal.code, ErrorCode::TerminalScreenUnavailable);
        let other = ScreenMeta {
            emulator_version: "0.0.0-other".to_owned(),
            ..meta.clone()
        };
        let refusal = restore(
            &id,
            Ok(Some((other, Snapshot::from_bytes(Vec::new())))),
            None,
        )
        .err()
        .unwrap();
        assert_eq!(refusal.code, ErrorCode::TerminalScreenUnavailable);
        assert!(
            refusal.message.contains("0.0.0-other"),
            "{}",
            refusal.message
        );
        let refusal = restore(
            &id,
            Ok(Some((meta, Snapshot::from_bytes(b"x".to_vec())))),
            None,
        )
        .err()
        .unwrap();
        assert_eq!(refusal.code, ErrorCode::TerminalScreenUnavailable);
    }

    #[test]
    fn the_documented_bounds_hold() {
        assert_eq!(DEFAULT_SCROLLBACK_BYTES, 4 * 1024 * 1024);
        assert_eq!(PERSIST_INTERVAL, Duration::from_millis(500));
        assert_eq!(
            screen_file_bound(65_536, 24, 80),
            65_536 + 4 * 1024 * 1024 + 24 * 80 * 32
        );
    }
}
