//! The PTY host and its terminal emulation.
//!
//! A [`TerminalHost`] runs one child process on a pseudo-terminal and keeps
//! the screen that child draws in a libghostty-vt terminal:
//!
//! - [`pty`]: the PTY and the child process on it: spawn with an explicit
//!   environment and working directory, write, resize, signal, wait and
//!   reap, shut down, and kill and reap on drop.
//! - [`emulator`]: the libghostty-vt terminal, on a thread of its own, fed by
//!   the host's own read task with every chunk at its output offset, the
//!   bounded replay of the latest output and the readers that subscribe to
//!   it, and the terminal's replies written back to the PTY.
//! - [`snapshot`]: snapshots of that terminal, restored from their bytes
//!   alone, [`Screen`], a plain value of what a terminal shows, for
//!   comparing two terminals cell by cell, and the scrollback's text.
//!
//! # Output offsets
//!
//! Every output byte has an offset, the count of output bytes the host read
//! from the PTY before it ([`Offset`]).
//! [`TerminalHost::snapshot`], [`TerminalHost::screen`] and
//! [`TerminalHost::scrollback`] answer their value together with the offset
//! it holds the output up to ([`At`]), and a reader receives each chunk at
//! its offset, so a reader that takes a snapshot and then follows the output
//! from the snapshot's offset ([`TerminalHost::subscribe_from`]) has every
//! later byte exactly once.
//!
//! # Readers
//!
//! The host reads the PTY itself, with one task that owns the read half:
//! each chunk it reads goes to the replay ring, then to the emulator, then
//! to the readers that subscribed ([`TerminalHost::subscribe`],
//! [`TerminalHost::subscribe_from`]).
//! So the emulator follows the child's output whether or not anyone reads
//! it, a reader that subscribes, reads and goes away changes nothing the
//! emulator sees, and a snapshot taken after a reader saw some output holds
//! that output.
//! The ring keeps the last [`HostOptions::replay_bytes`] bytes; a reader
//! asking for an older offset is refused, never handed a gap, and
//! [`TerminalHost::output_position`] tells how many bytes were read and how
//! many were dropped.
//!
//! # Options
//!
//! [`HostOptions`] caps the terminal's scrollback
//! ([`HostOptions::scrollback_bytes`]) and the replay ring
//! ([`HostOptions::replay_bytes`]); the daemon chooses both, and the
//! [`Default`] is [`DEFAULT_SCROLLBACK_BYTES`] and [`DEFAULT_REPLAY_BYTES`].
//!
//! # Lifecycle
//!
//! [`TerminalHost::wait`] reaps a child that ends on its own, after which
//! the host reads what the child left in the PTY and the output ends
//! ([`TerminalHost::output_ended`]);
//! [`TerminalHost::shutdown`] kills a running child with `SIGKILL`, reaps it
//! and closes the PTY before it returns.
//! A host dropped while its child runs kills the child at once and reaps it
//! on the runtime, and closes the PTY once its tasks are cancelled, so
//! neither a zombie nor a descriptor outlives it.

pub mod emulator;
pub mod pty;
pub mod snapshot;

use std::sync::Arc;

use emulator::{Emulator, EmulatorError, OutputError, OutputPosition, Subscription};
use pty::{Exit, PtyCommand, PtyError, PtyProcess, PtyWriter, Signal};
use snapshot::{Screen, Scrollback, Snapshot};

/// The scrollback cap of [`HostOptions::default`], in bytes.
pub const DEFAULT_SCROLLBACK_BYTES: usize = 4 * 1024 * 1024;

/// The replay ring of [`HostOptions::default`], in bytes.
pub const DEFAULT_REPLAY_BYTES: usize = 1024 * 1024;

/// The size of a terminal, in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    /// Rows.
    pub rows: u16,
    /// Columns.
    pub cols: u16,
}

/// One chunk of the child's output, as the host read it from the PTY.
pub type Chunk = Arc<[u8]>;

/// The position of a byte in the child's output: how many output bytes the
/// host read before it.
pub type Offset = u64;

/// A value read from the terminal, and the output offset it holds the
/// output up to: every byte before `offset` was fed to the terminal before
/// the value was read, and none at or after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct At<T> {
    /// The offset right after the last output byte the value holds.
    pub offset: Offset,
    /// The value.
    pub value: T,
}

impl<T> At<T> {
    /// `value` at `offset`.
    pub fn new(offset: Offset, value: T) -> Self {
        Self { offset, value }
    }
}

/// The bounds a [`TerminalHost`] keeps its history within.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostOptions {
    /// The terminal's scrollback cap in bytes, which libghostty-vt applies
    /// at page granularity (see "Scrollback" in [`emulator`]); zero keeps
    /// no scrollback.
    pub scrollback_bytes: usize,
    /// How many of the latest output bytes the host keeps for
    /// [`TerminalHost::subscribe_from`].
    pub replay_bytes: usize,
}

impl Default for HostOptions {
    fn default() -> Self {
        Self {
            scrollback_bytes: DEFAULT_SCROLLBACK_BYTES,
            replay_bytes: DEFAULT_REPLAY_BYTES,
        }
    }
}

/// Everything that can go wrong with a [`TerminalHost`].
#[derive(Debug, thiserror::Error)]
pub enum TerminalError {
    /// The PTY or the child process failed.
    #[error(transparent)]
    Pty(#[from] PtyError),

    /// The terminal emulator failed.
    #[error(transparent)]
    Emulator(#[from] EmulatorError),

    /// The output cannot be read from the offset asked for.
    #[error(transparent)]
    Output(#[from] OutputError),
}

/// The version string of the linked libghostty-vt, which the format of a
/// [`Snapshot`] belongs to ([`emulator::version`]).
pub fn emulator_version() -> Result<&'static str, TerminalError> {
    Ok(emulator::version()?)
}

/// One child process on a PTY, and the terminal that follows its output.
#[derive(Debug)]
pub struct TerminalHost {
    process: PtyProcess,
    emulator: Emulator,
    /// The size the terminal and the PTY both have.
    size: Size,
}

impl TerminalHost {
    /// Spawns `command` on a new PTY of its size, starts a terminal of the
    /// same size within `options`, the task that feeds it and the task that
    /// writes its replies.
    ///
    /// It must run on a tokio runtime with its I/O and process drivers
    /// enabled.
    pub async fn spawn(command: PtyCommand, options: HostOptions) -> Result<Self, TerminalError> {
        let size = command.size();
        let (process, reader) = PtyProcess::spawn(command)?;
        // A failure here drops `process`, which kills and reaps the child.
        let emulator = Emulator::start(size, options, reader, process.writer()).await?;
        Ok(Self {
            process,
            emulator,
            size,
        })
    }

    /// The process ID the child has, or had once it was reaped.
    pub fn pid(&self) -> u32 {
        self.process.pid()
    }

    /// A new reader of the child's output, from the next chunk the host
    /// reads on.
    ///
    /// A reader that falls more than [`emulator::OUTPUT_CHUNKS`] chunks
    /// behind is told so with the offset it reached
    /// ([`OutputError::Lagged`]) and yields nothing more; the emulator never
    /// falls behind.
    /// It fails once the child's output ended.
    pub fn subscribe(&self) -> Result<Subscription, TerminalError> {
        Ok(self.emulator.subscribe()?)
    }

    /// A new reader of the child's output from `offset` on: the bytes the
    /// replay ring holds from there, then every later chunk, each byte
    /// once.
    ///
    /// It is refused for an offset the ring no longer holds
    /// ([`OutputError::Expired`]) or one past every byte read
    /// ([`OutputError::Ahead`]); once the output ended it yields the
    /// retained bytes and ends.
    pub fn subscribe_from(&self, offset: Offset) -> Result<Subscription, TerminalError> {
        Ok(self.emulator.subscribe_from(offset)?)
    }

    /// How many output bytes the host read, and the offset of the oldest one
    /// the replay ring still holds, which is also how many it dropped.
    pub fn output_position(&self) -> OutputPosition {
        self.emulator.position()
    }

    /// Writes `bytes` to the PTY, as if typed on the terminal, whole and in
    /// turn with every other write and with the terminal's replies.
    pub async fn write(&self, bytes: &[u8]) -> Result<(), TerminalError> {
        Ok(self.process.write(bytes).await?)
    }

    /// A writer of the PTY that shares its lock with [`TerminalHost::write`]
    /// and the terminal's replies, for a caller that writes while another
    /// task holds the host to wait for the child or to resize it.
    ///
    /// A writer keeps the PTY open, so a caller drops every writer it took
    /// before [`TerminalHost::shutdown`] for the PTY to close with it.
    pub fn writer(&self) -> PtyWriter {
        self.process.writer()
    }

    /// The size the terminal and the PTY both have.
    pub fn size(&self) -> Size {
        self.size
    }

    /// Resizes the terminal and then the PTY, which sends `SIGWINCH` to the
    /// child, so whatever the child draws for the new size lands on a
    /// terminal that already has it.
    ///
    /// If the PTY cannot be resized, the terminal is resized back, so both
    /// keep the size they had, and the PTY's error is returned.
    /// Should resizing the terminal back fail as well, the terminal's error
    /// is returned instead, because the two sizes then differ; later output
    /// is drawn on a terminal of the new size until a resize succeeds.
    pub async fn resize(&mut self, size: Size) -> Result<(), TerminalError> {
        self.emulator.resize(size).await?;
        if let Err(error) = self.process.resize(size).await {
            self.emulator.resize(self.size).await?;
            return Err(error.into());
        }
        self.size = size;
        Ok(())
    }

    /// Sends `signal` to the child.
    pub fn signal(&self, signal: Signal) -> Result<(), TerminalError> {
        Ok(self.process.signal(signal)?)
    }

    /// Waits for the child to end and reaps it; once reaped, returns how it
    /// ended again.
    ///
    /// The output ends only once the child was reaped (see "Reading to the
    /// end" in [`pty`]), so a caller that wants the final screen waits here,
    /// then on [`TerminalHost::output_ended`].
    pub async fn wait(&mut self) -> Result<Exit, TerminalError> {
        Ok(self.process.wait().await?)
    }

    /// Waits until the host read the whole output, so that a snapshot, the
    /// screen or the scrollback asked for afterwards holds all of it.
    ///
    /// It returns once the child was reaped and no other process holds the
    /// PTY, or once reading the PTY failed.
    pub async fn output_ended(&self) {
        self.emulator.ended().await;
    }

    /// Kills the child with `SIGKILL` unless it already ended, reaps it and
    /// closes the PTY, and returns how the child ended.
    pub async fn shutdown(self) -> Result<Exit, TerminalError> {
        let Self {
            process, emulator, ..
        } = self;
        let exit = process.shutdown().await;
        emulator.shutdown().await;
        Ok(exit?)
    }

    /// A snapshot of the terminal, with all the output the host read before
    /// the call, at the offset it holds the output up to.
    pub async fn snapshot(&self) -> Result<At<Snapshot>, TerminalError> {
        Ok(self.emulator.snapshot().await?)
    }

    /// What the terminal shows, with all the output the host read before the
    /// call, at the offset it holds the output up to.
    pub async fn screen(&self) -> Result<At<Screen>, TerminalError> {
        Ok(self.emulator.screen().await?)
    }

    /// How many scrollback rows the terminal keeps, at the offset it holds
    /// the output up to.
    pub async fn scrollback_rows(&self) -> Result<At<usize>, TerminalError> {
        let At { offset, value } = self.emulator.scrollback(0).await?;
        Ok(At::new(offset, value.rows))
    }

    /// How many scrollback rows the terminal keeps and the text of the
    /// newest `max_rows` of them, at the offset it holds the output up to.
    pub async fn scrollback(&self, max_rows: usize) -> Result<At<Scrollback>, TerminalError> {
        Ok(self.emulator.scrollback(max_rows).await?)
    }
}
