//! The PTY and the child process on it.
//!
//! [`PtyProcess::spawn`] opens a PTY pair with pty-process, sets its size,
//! and spawns the child as the leader of a new session with the PTY as its
//! controlling terminal and as its stdin, stdout and stderr, so the kernel
//! sends it `SIGWINCH` when [`PtyProcess::resize`] changes the size.
//! The child is a [`tokio::process::Child`]: [`PtyProcess::wait`] awaits it
//! without blocking a runtime worker, and reaps it.
//! The read half of the PTY is handed out as a [`PtyReader`], which the
//! terminal host's read task owns; the write half stays here.
//!
//! # Ending the child
//!
//! [`PtyProcess::shutdown`] sends `SIGKILL` to a child that has not ended,
//! awaits it and so reaps it.
//! Dropping a [`PtyProcess`] whose child was not reaped sends `SIGKILL` at
//! once and hands the child to a task on the current runtime that reaps it;
//! without a runtime, tokio's `kill_on_drop` and its orphan queue are the
//! last resort.
//! The PTY's file descriptors close when both halves are dropped.
//!
//! # Descriptors and fork
//!
//! pty-process opens the PTY's controlling side without `O_CLOEXEC`, which
//! is not portable, and sets `FD_CLOEXEC` with a second call
//! (`pty-process-0.5.4/src/sys.rs`, lines 10 to 20).
//! A child forked between the two calls would keep that descriptor after
//! `exec`, and with it the other terminal's input and output.
//! [`PtyProcess::spawn`] therefore holds [`SPAWNING`] from opening the PTY
//! until its child is spawned, so no PTY of this module is ever without
//! `FD_CLOEXEC` while another child of this module forks.
//! A fork elsewhere in the process is not covered; the daemon has none.

use std::ffi::OsString;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::process::ExitStatus;
use std::sync::{Mutex, PoisonError};

use pty_process::{OwnedReadPty, OwnedWritePty};
use rustix::process::{Pid, kill_process};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Child;
use tokio::runtime::Handle;

use super::Size;

/// Held by [`PtyProcess::spawn`] from opening a PTY until its child is
/// spawned; see "Descriptors and fork" in the module documentation.
static SPAWNING: Mutex<()> = Mutex::new(());

/// The program a [`PtyProcess`] runs, its arguments and the size of its
/// PTY.
#[derive(Debug, Clone)]
pub struct PtyCommand {
    program: OsString,
    args: Vec<OsString>,
    size: Size,
}

impl PtyCommand {
    /// Runs `program`, found on `PATH` unless it holds a slash, on a PTY of
    /// `size`.
    pub fn new(program: impl Into<OsString>, size: Size) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            size,
        }
    }

    /// Adds arguments.
    #[must_use]
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// The size the PTY starts with.
    pub fn size(&self) -> Size {
        self.size
    }
}

/// A signal [`PtyProcess::signal`] sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// `SIGHUP`.
    Hangup,
    /// `SIGINT`.
    Interrupt,
    /// `SIGTERM`.
    Terminate,
    /// `SIGKILL`.
    Kill,
}

impl Signal {
    /// The signal's number on this platform, as [`Exit::Signal`] reports it.
    pub fn number(self) -> i32 {
        self.to_rustix().as_raw()
    }

    fn to_rustix(self) -> rustix::process::Signal {
        match self {
            Self::Hangup => rustix::process::Signal::HUP,
            Self::Interrupt => rustix::process::Signal::INT,
            Self::Terminate => rustix::process::Signal::TERM,
            Self::Kill => rustix::process::Signal::KILL,
        }
    }
}

/// How a child ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// It exited with this code.
    Code(i32),
    /// A signal with this number ended it.
    Signal(i32),
}

impl Exit {
    fn from_status(status: ExitStatus) -> Result<Self, PtyError> {
        match (status.code(), status.signal()) {
            (Some(code), _) => Ok(Self::Code(code)),
            (None, Some(signal)) => Ok(Self::Signal(signal)),
            (None, None) => Err(PtyError::Status(status)),
        }
    }
}

/// Everything that can go wrong with a PTY or its child.
#[derive(Debug, thiserror::Error)]
pub enum PtyError {
    /// The call was made outside a tokio runtime.
    #[error("the PTY host must run on a tokio runtime")]
    NoRuntime,

    /// No PTY pair could be opened.
    #[error("cannot open a PTY: {0}")]
    Open(#[source] pty_process::Error),

    /// The PTY could not be given a size.
    #[error("cannot set the PTY to {rows} rows and {cols} columns: {source}")]
    Resize {
        /// The rows asked for.
        rows: u16,
        /// The columns asked for.
        cols: u16,
        /// The underlying cause.
        #[source]
        source: pty_process::Error,
    },

    /// The child could not be spawned.
    #[error("cannot spawn {program} on a PTY: {source}")]
    Spawn {
        /// The program, lossily converted to UTF-8.
        program: String,
        /// The underlying cause.
        #[source]
        source: pty_process::Error,
    },

    /// The spawned child had no process ID.
    #[error("the child of the PTY has no process ID")]
    NoPid,

    /// Writing to the PTY failed.
    #[error("cannot write to the PTY: {0}")]
    Write(#[source] io::Error),

    /// Reading the PTY failed.
    #[error("cannot read the PTY: {0}")]
    Read(#[source] io::Error),

    /// The child was reaped, so its process ID may belong to another
    /// process and no signal is sent.
    #[error("the child of the PTY was already reaped")]
    Reaped,

    /// Sending a signal failed.
    #[error("cannot send {signal:?} to the child of the PTY: {source}")]
    Signal {
        /// The signal.
        signal: Signal,
        /// The underlying cause.
        #[source]
        source: io::Error,
    },

    /// Killing the child failed.
    #[error("cannot kill the child of the PTY: {0}")]
    Kill(#[source] io::Error),

    /// Waiting for the child failed.
    #[error("cannot wait for the child of the PTY: {0}")]
    Wait(#[source] io::Error),

    /// The child ended with a status that holds neither an exit code nor a
    /// signal.
    #[error("the child of the PTY ended with {0}, neither an exit code nor a signal")]
    Status(ExitStatus),
}

/// The read half of a PTY.
#[derive(Debug)]
pub struct PtyReader(OwnedReadPty);

impl PtyReader {
    /// Reads at most `max` bytes, waiting until at least one is available.
    ///
    /// Returns `None` once the child's side of the PTY is closed: Linux
    /// reports that as `EIO`, macOS as the end of the file.
    pub async fn read(&mut self, max: usize) -> Result<Option<Vec<u8>>, PtyError> {
        let mut bytes = Vec::with_capacity(max);
        match self.0.read_buf(&mut bytes).await {
            Ok(0) => Ok(None),
            Ok(_) => Ok(Some(bytes)),
            Err(error) if error.raw_os_error() == Some(rustix::io::Errno::IO.raw_os_error()) => {
                Ok(None)
            }
            Err(error) => Err(PtyError::Read(error)),
        }
    }
}

/// A child process on a PTY, and the write half of that PTY.
#[derive(Debug)]
pub struct PtyProcess {
    writer: OwnedWritePty,
    /// `None` only once [`PtyProcess::shutdown`] or drop took it.
    child: Option<Child>,
    pid: u32,
    /// How the child ended, once it was reaped.
    exit: Option<Exit>,
}

impl PtyProcess {
    /// Opens a PTY of `command`'s size and spawns `command` on it.
    ///
    /// It must run on a tokio runtime with its I/O and process drivers
    /// enabled.
    pub fn spawn(command: PtyCommand) -> Result<(Self, PtyReader), PtyError> {
        Handle::try_current().map_err(|_| PtyError::NoRuntime)?;
        let PtyCommand {
            program,
            args,
            size,
        } = command;
        // The guard protects no data, so a panic while another spawn held it
        // leaves nothing inconsistent.
        let spawning = SPAWNING.lock().unwrap_or_else(PoisonError::into_inner);
        let (pty, pts) = pty_process::open().map_err(PtyError::Open)?;
        pty.resize(pty_process::Size::new(size.rows, size.cols))
            .map_err(|source| PtyError::Resize {
                rows: size.rows,
                cols: size.cols,
                source,
            })?;
        let child = pty_process::Command::new(&program)
            .args(&args)
            .kill_on_drop(true)
            .spawn(pts)
            .map_err(|source| PtyError::Spawn {
                program: program.to_string_lossy().into_owned(),
                source,
            })?;
        drop(spawning);
        // Dropping `child` on the error path kills it.
        let pid = child.id().ok_or(PtyError::NoPid)?;
        let (reader, writer) = pty.into_split();
        let process = Self {
            writer,
            child: Some(child),
            pid,
            exit: None,
        };
        Ok((process, PtyReader(reader)))
    }

    /// The process ID the child has, or had once it was reaped.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Writes all of `bytes` to the PTY.
    pub async fn write(&mut self, bytes: &[u8]) -> Result<(), PtyError> {
        self.writer
            .write_all(bytes)
            .await
            .map_err(PtyError::Write)?;
        self.writer.flush().await.map_err(PtyError::Write)
    }

    /// Sets the PTY's size, which sends `SIGWINCH` to the child's
    /// foreground process group.
    pub fn resize(&self, size: Size) -> Result<(), PtyError> {
        self.writer
            .resize(pty_process::Size::new(size.rows, size.cols))
            .map_err(|source| PtyError::Resize {
                rows: size.rows,
                cols: size.cols,
                source,
            })
    }

    /// Sends `signal` to the child, unless it was reaped.
    ///
    /// Until it is reaped, a child that ended stays a zombie that holds its
    /// process ID, so the signal never reaches another process.
    pub fn signal(&self, signal: Signal) -> Result<(), PtyError> {
        let pid = self
            .child
            .as_ref()
            .and_then(Child::id)
            .and_then(|pid| i32::try_from(pid).ok())
            .and_then(Pid::from_raw)
            .ok_or(PtyError::Reaped)?;
        kill_process(pid, signal.to_rustix()).map_err(|errno| PtyError::Signal {
            signal,
            source: errno.into(),
        })
    }

    /// Waits for the child to end and reaps it; once reaped, returns how it
    /// ended again.
    pub async fn wait(&mut self) -> Result<Exit, PtyError> {
        if let Some(exit) = self.exit {
            return Ok(exit);
        }
        let child = self.child.as_mut().ok_or(PtyError::Reaped)?;
        let status = child.wait().await.map_err(PtyError::Wait)?;
        let exit = Exit::from_status(status)?;
        self.exit = Some(exit);
        Ok(exit)
    }

    /// Kills the child with `SIGKILL` unless it was reaped, reaps it, closes
    /// the write half of the PTY, and returns how the child ended.
    pub async fn shutdown(mut self) -> Result<Exit, PtyError> {
        if let Some(exit) = self.exit {
            return Ok(exit);
        }
        let mut child = self.child.take().ok_or(PtyError::Reaped)?;
        // A child that ended on its own but was not reaped is a zombie, which
        // takes SIGKILL without effect.
        let status = match child.try_wait().map_err(PtyError::Wait)? {
            Some(status) => status,
            None => {
                child.start_kill().map_err(PtyError::Kill)?;
                child.wait().await.map_err(PtyError::Wait)?
            }
        };
        Exit::from_status(status)
    }
}

impl Drop for PtyProcess {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        if self.exit.is_some() {
            return;
        }
        // An error means the child was reaped already; nothing is left to
        // kill.
        let _ = child.start_kill();
        if let Ok(runtime) = Handle::try_current() {
            runtime.spawn(async move {
                // The child was killed: waiting reaps it, and an error leaves
                // it to tokio's orphan queue.
                let _ = child.wait().await;
            });
        }
    }
}
