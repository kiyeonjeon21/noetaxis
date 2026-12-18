//! The PTY host and its terminal emulation.
//!
//! A [`TerminalHost`] runs one child process on a pseudo-terminal and keeps
//! the screen that child draws in a libghostty-vt terminal:
//!
//! - [`pty`]: the PTY and the child process on it: spawn, write, resize,
//!   signal, wait and reap, shut down, and kill and reap on drop.
//! - [`emulator`]: the libghostty-vt terminal, on a thread of its own, fed by
//!   the host's own read task, and the output that readers subscribe to.
//! - [`snapshot`]: snapshots of that terminal, restored from their bytes
//!   alone, and [`Screen`], a plain value of what a terminal shows, for
//!   comparing two terminals cell by cell.
//!
//! # Readers
//!
//! The host reads the PTY itself, with one task that owns the read half: each
//! chunk it reads goes to the emulator first and then to the readers that
//! subscribed ([`TerminalHost::subscribe`]).
//! So the emulator follows the child's output whether or not anyone reads
//! it, a reader that subscribes, reads and goes away changes nothing the
//! emulator sees, and a snapshot taken after a reader saw some output holds
//! that output.
//!
//! # Lifecycle
//!
//! [`TerminalHost::wait`] reaps a child that ends on its own;
//! [`TerminalHost::shutdown`] kills a running child with `SIGKILL`, reaps it
//! and closes the PTY before it returns.
//! A host dropped while its child runs kills the child at once and reaps it
//! on the runtime, and closes the PTY, so neither a zombie nor a descriptor
//! outlives it.
//!
//! Nothing here is wired into the service, the protocol, the store or
//! `noetaxisd` yet: this module is the foundation the terminal blocks of the
//! daemon will stand on.

pub mod emulator;
pub mod pty;
pub mod snapshot;

use std::sync::Arc;

use tokio::sync::broadcast;

use emulator::{Emulator, EmulatorError};
use pty::{Exit, PtyCommand, PtyError, PtyProcess, Signal};
use snapshot::{Screen, Snapshot};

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

/// Everything that can go wrong with a [`TerminalHost`].
#[derive(Debug, thiserror::Error)]
pub enum TerminalError {
    /// The PTY or the child process failed.
    #[error(transparent)]
    Pty(#[from] PtyError),

    /// The terminal emulator failed.
    #[error(transparent)]
    Emulator(#[from] EmulatorError),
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
    /// same size and the task that feeds it.
    ///
    /// It must run on a tokio runtime with its I/O and process drivers
    /// enabled.
    pub async fn spawn(command: PtyCommand) -> Result<Self, TerminalError> {
        let size = command.size();
        let (process, reader) = PtyProcess::spawn(command)?;
        // A failure here drops `process`, which kills and reaps the child.
        let emulator = Emulator::start(size, reader).await?;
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
    /// behind loses the oldest ones and is told how many
    /// ([`broadcast::error::RecvError::Lagged`]); the emulator never does.
    /// It fails once the child's output ended.
    pub fn subscribe(&self) -> Result<broadcast::Receiver<Chunk>, TerminalError> {
        Ok(self.emulator.subscribe()?)
    }

    /// Writes `bytes` to the PTY, as if typed on the terminal.
    pub async fn write(&mut self, bytes: &[u8]) -> Result<(), TerminalError> {
        Ok(self.process.write(bytes).await?)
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
        if let Err(error) = self.process.resize(size) {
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
    pub async fn wait(&mut self) -> Result<Exit, TerminalError> {
        Ok(self.process.wait().await?)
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
    /// the call.
    pub async fn snapshot(&self) -> Result<Snapshot, TerminalError> {
        Ok(self.emulator.snapshot().await?)
    }

    /// What the terminal shows, with all the output the host read before the
    /// call.
    pub async fn screen(&self) -> Result<Screen, TerminalError> {
        Ok(self.emulator.screen().await?)
    }
}
