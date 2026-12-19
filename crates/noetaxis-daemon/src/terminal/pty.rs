//! The PTY and the child process on it.
//!
//! [`PtyProcess::spawn`] opens a PTY pair with pty-process, sets its size,
//! and spawns the child as the leader of a new session with the PTY as its
//! controlling terminal and as its stdin, stdout and stderr, so the kernel
//! sends it `SIGWINCH` when [`PtyProcess::resize`] changes the size.
//! The child is a [`tokio::process::Child`]: [`PtyProcess::wait`] awaits it
//! without blocking a runtime worker, and reaps it.
//! The read half of the PTY is handed out as a [`PtyReader`], which the
//! terminal host's read task owns; the write half is a [`PtyWriter`], which
//! the process shares with the task that writes the terminal's replies.
//!
//! # Reading to the end
//!
//! macOS discards what the child wrote and the daemon has not read yet once
//! the last descriptor of the PTY's terminal side closes, and a read then
//! answers the end of the file: probed on macOS 26 with Python's
//! `pty.openpty`, a byte written right before the terminal side closed was
//! never read, and `FIONREAD` on the controlling side answered 0 while bytes
//! waited.
//! A child that prints and ends before the read task reads would so lose its
//! output, as `/usr/bin/env` did in `tests/terminal.rs` under load before
//! the reader kept that descriptor; the test
//! `the_whole_output_of_a_child_that_ends_at_once_is_read_once_it_was_reaped`
//! guards it.
//! So [`PtyProcess::spawn`] keeps a descriptor of the terminal side in the
//! [`PtyReader`] until the child was reaped and its output read, on every
//! platform; on Linux the end of the output is `EIO`.
//! Once [`PtyProcess::wait`] reaped the child, or the process was shut down
//! or dropped, every byte the child wrote is in the PTY's queue; the reader
//! then reads the queue without waiting, through a descriptor of the
//! controlling side that shares its open file and so its `O_NONBLOCK`, until
//! the kernel answers that it is empty, and only then closes its terminal
//! side.
//! A later read answers the end of the output as soon as no other process,
//! such as a child's own background child, holds the terminal side.
//! So the output of a child ends only once someone reaped it.
//!
//! # Writing
//!
//! Every write to the PTY, whether input or a reply of the terminal, takes
//! the [`PtyWriter`]'s lock for the whole of its bytes, so the writes reach
//! the child whole and in the order they took the lock, never interleaved
//! inside one write.
//! A write waits while the PTY's input buffer is full, that is while the
//! child does not read its input, and holds the lock meanwhile, so the
//! writes after it wait as well.
//! A write, waiting for the lock or for room in the buffer, ends once the
//! child was reaped (or its process shut down or dropped) and answers
//! [`PtyError::Reaped`], with as many of its bytes written as the buffer
//! took: input to a child that is gone has nowhere to go, and so a write to
//! a child that never reads ends when a signal or the shutdown ends the
//! child.
//! Once the child ended, the kernel may answer the write `EIO` before the
//! child is reaped, as macOS 26 does when the session leader exits; that
//! write answers [`PtyError::Closed`].
//! Linux 6 answers `EAGAIN` instead, even once no process holds the terminal
//! side, and reports a hangup on the controlling side, which tokio takes for
//! room to write: the write then tries again at once, every time, until
//! tokio's cooperative budget runs out.
//! That budget also bounds the wait for the reap, so the write waits for the
//! reap outside the budget ([`tokio::task::unconstrained`]); within the
//! budget, the write's own retries would leave none for it, and the write
//! would never end.
//! `a_resize_and_a_signal_do_not_wait_for_a_write_the_child_leaves_unread` in
//! `tests/terminal.rs` hung that way on Linux under CPU load (ADR 0040,
//! "Evidence").
//!
//! # Size
//!
//! [`PtyProcess::resize`] sets the size with `TIOCSWINSZ` on the PTY's
//! controlling side (rustix's `tcsetwinsize`, as pty-process's own `resize`
//! does, `pty-process-0.5.4/src/sys.rs`, lines 29 to 34), through the
//! descriptor the reader also reads from without waiting, never through the
//! write half's lock.
//! So a resize never waits for a write: before, a resize waited behind an
//! input the child left unread, and with it the task that served the
//! terminal's every other request.
//!
//! # Environment and working directory
//!
//! The child's environment is exactly the pairs of its [`PtyCommand`]: the
//! command clears the environment first (`env_clear` of pty-process's
//! `Command`, which is tokio's), so nothing of the daemon's own environment
//! reaches the child, not even `PATH`, `HOME` or `TERM`.
//! It runs in the command's working directory, or in the daemon's when the
//! command names none.
//!
//! The child's standard input, output and error are the PTY's terminal side,
//! which pty-process opens for the spawn alone and closes in the daemon once
//! the child is spawned; every other descriptor of the daemon has
//! `FD_CLOEXEC` when the child is spawned (see "Descriptors and fork"
//! below), so no descriptor but the PTY reaches the child.
//!
//! # Ending the child
//!
//! [`PtyProcess::shutdown`] sends `SIGKILL` to a child that has not ended,
//! awaits it and so reaps it.
//! Dropping a [`PtyProcess`] whose child was not reaped sends `SIGKILL` at
//! once and hands the child to a task on the current runtime that reaps it;
//! without a runtime, tokio's `kill_on_drop` and its orphan queue are the
//! last resort.
//! The PTY's file descriptors close once the reader, with its two
//! duplicates, and every [`PtyWriter`], which shares the controlling
//! duplicate with the reader, are dropped.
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
//! The daemon's only other children, the Claude Code processes of Agent
//! blocks, are spawned under the same guard
//! ([`AgentProcess::spawn`](crate::agent::process::AgentProcess::spawn)):
//! on macOS the standard library also creates their pipes first and sets
//! `FD_CLOEXEC` on them with a second call, so without it a terminal's
//! child could keep a Claude Code process's pipe, and a Claude Code process
//! a terminal's controlling side.
//!
//! A descriptor the daemon inherited from whatever started it is another
//! matter: the daemon did not open it, so nothing set `FD_CLOEXEC` on it,
//! and a child would keep it, as the terminal test binary's children kept two
//! descriptors that `cargo test` on the GitHub runner handed it.
//! Safe Rust cannot reach a descriptor it does not own, so every spawn, with
//! [`SPAWNING`] held, first marks every descriptor of the process from 3 up
//! `FD_CLOEXEC` ([`close_inherited_on_exec`]), which closes none of them.

use std::ffi::OsString;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::ExitStatus;
use std::sync::{Arc, Mutex, PoisonError};

use pty_process::{OwnedReadPty, OwnedWritePty};
use rustix::io::Errno;
use rustix::process::{Pid, kill_process};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Child;
use tokio::runtime::Handle;
use tokio::sync::watch;

use super::Size;

/// Held by [`PtyProcess::spawn`] from opening a PTY until its child is
/// spawned, and by every other spawn of the daemon; see "Descriptors and
/// fork" in the module documentation.
pub(crate) static SPAWNING: Mutex<()> = Mutex::new(());

/// Marks every descriptor of this process from 3 up `FD_CLOEXEC`, so the
/// child spawned next keeps none but its standard streams; see "Descriptors
/// and fork" in the module documentation.
///
/// Called with [`SPAWNING`] held, right before a spawn. It closes no
/// descriptor, so every owner of one keeps it; on Linux it is one
/// `close_range` call with `CLOSE_RANGE_CLOEXEC`.
pub(crate) fn close_inherited_on_exec() {
    close_fds::CloseFdsBuilder::new()
        .threadsafe(true)
        .cloexecfrom(3);
}

/// The program a [`PtyProcess`] runs, its arguments, its environment, its
/// working directory and the size of its PTY.
#[derive(Debug, Clone)]
pub struct PtyCommand {
    program: OsString,
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
    current_dir: Option<PathBuf>,
    size: Size,
}

impl PtyCommand {
    /// Runs `program` on a PTY of `size`, with an empty environment, in the
    /// daemon's working directory.
    ///
    /// A `program` without a slash is looked up the way tokio's `Command`
    /// looks it up; an absolute path runs that program whatever the
    /// environment holds.
    pub fn new(program: impl Into<OsString>, size: Size) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            env: Vec::new(),
            current_dir: None,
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

    /// Adds one variable to the child's environment; a later pair of the
    /// same name replaces an earlier one.
    #[must_use]
    pub fn env(mut self, name: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.env.push((name.into(), value.into()));
        self
    }

    /// Adds variables to the child's environment, as [`PtyCommand::env`]
    /// does for each.
    #[must_use]
    pub fn envs<I, N, V>(mut self, pairs: I) -> Self
    where
        I: IntoIterator<Item = (N, V)>,
        N: Into<OsString>,
        V: Into<OsString>,
    {
        self.env.extend(
            pairs
                .into_iter()
                .map(|(name, value)| (name.into(), value.into())),
        );
        self
    }

    /// Runs the child in `dir`.
    #[must_use]
    pub fn current_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.current_dir = Some(dir.into());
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

    /// A descriptor of the PTY could not be duplicated for the reader.
    #[error("cannot duplicate a descriptor of the PTY: {0}")]
    Duplicate(#[source] io::Error),

    /// The PTY could not be given a size.
    #[error("cannot set the PTY to {rows} rows and {cols} columns: {source}")]
    Resize {
        /// The rows asked for.
        rows: u16,
        /// The columns asked for.
        cols: u16,
        /// The underlying cause.
        #[source]
        source: io::Error,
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

    /// No process holds the PTY's terminal side any more, or the kernel hung
    /// it up, so no write reaches the child; the PTY answers `EIO`.
    #[error("the terminal side of the PTY is closed")]
    Closed,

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

/// The read half of a PTY; see "Reading to the end" in the module
/// documentation.
#[derive(Debug)]
pub struct PtyReader {
    pty: OwnedReadPty,
    /// The controlling side, for reads that do not wait; the writers set
    /// the PTY's size through it.
    controlling: Arc<OwnedFd>,
    /// The terminal side, kept open until the reaped child's output was
    /// read; `None` from then on.
    terminal: Option<OwnedFd>,
    /// Becomes true, or closes, once the child was reaped.
    reaped: watch::Receiver<bool>,
}

impl PtyReader {
    /// Reads at most `max` bytes, waiting until at least one is available.
    ///
    /// Returns `None` at the end of the output: once the child was reaped,
    /// every byte it wrote was read and no process holds the PTY's terminal
    /// side any more, which Linux reports as `EIO` and macOS as the end of
    /// the file.
    /// It is cancel safe.
    pub async fn read(&mut self, max: usize) -> Result<Option<Vec<u8>>, PtyError> {
        let mut bytes = Vec::with_capacity(max);
        if self.terminal.is_some() {
            tokio::select! {
                biased;
                read = self.pty.read_buf(&mut bytes) => return finish(read, bytes),
                () = reaped(&mut self.reaped) => {}
            }
            bytes.resize(max, 0);
            loop {
                match rustix::io::read(&self.controlling, &mut bytes) {
                    Ok(0) => return Ok(None),
                    Ok(read) => {
                        bytes.truncate(read);
                        return Ok(Some(bytes));
                    }
                    Err(Errno::INTR) => {}
                    // The queue is empty: nothing the child wrote is left.
                    Err(Errno::AGAIN) => break,
                    Err(Errno::IO) => return Ok(None),
                    Err(errno) => return Err(PtyError::Read(errno.into())),
                }
            }
            self.terminal = None;
            bytes.clear();
        }
        finish(self.pty.read_buf(&mut bytes).await, bytes)
    }
}

/// Waits until the child was reaped, or the process that reaps it is gone.
async fn reaped(reaped: &mut watch::Receiver<bool>) {
    // An error means the sender was dropped with the process.
    let _ = reaped.wait_for(|reaped| *reaped).await;
}

/// The answer of a read of the PTY into `bytes`.
fn finish(read: io::Result<usize>, bytes: Vec<u8>) -> Result<Option<Vec<u8>>, PtyError> {
    match read {
        Ok(0) => Ok(None),
        Ok(_) => Ok(Some(bytes)),
        Err(error) if error.raw_os_error() == Some(Errno::IO.raw_os_error()) => Ok(None),
        Err(error) => Err(PtyError::Read(error)),
    }
}

/// The write half of a PTY, shared by the writes of input and of the
/// terminal's replies; see "Writing" and "Size" in the module
/// documentation.
///
/// The PTY's descriptor closes once the [`PtyReader`] and every clone of
/// its writer are dropped.
#[derive(Debug, Clone)]
pub struct PtyWriter {
    pty: Arc<tokio::sync::Mutex<OwnedWritePty>>,
    /// The controlling side the reader shares, which sets the size.
    controlling: Arc<OwnedFd>,
    /// Becomes true, or closes, once the child was reaped.
    reaped: watch::Receiver<bool>,
}

impl PtyWriter {
    /// Writes all of `bytes` to the PTY, under the lock, so no other write
    /// comes between them.
    ///
    /// It answers [`PtyError::Reaped`] once the child was reaped while the
    /// write still waited, for the lock or for the child to read; a write
    /// that can go on is never cut short by the reap.
    pub async fn write(&self, bytes: &[u8]) -> Result<(), PtyError> {
        let mut gone = self.reaped.clone();
        // The wait for the reap is outside tokio's cooperative budget, which
        // the write's own retries may use up; see "Writing" in the module
        // documentation.
        tokio::select! {
            biased;
            written = self.write_whole(bytes) => written,
            () = tokio::task::unconstrained(reaped(&mut gone)) => Err(PtyError::Reaped),
        }
    }

    async fn write_whole(&self, bytes: &[u8]) -> Result<(), PtyError> {
        let mut writer = self.pty.lock().await;
        writer.write_all(bytes).await.map_err(write_error)?;
        writer.flush().await.map_err(write_error)
    }
}

/// The error of a write of the PTY that failed with `error`.
fn write_error(error: io::Error) -> PtyError {
    if error.raw_os_error() == Some(Errno::IO.raw_os_error()) {
        PtyError::Closed
    } else {
        PtyError::Write(error)
    }
}

/// Sets the size of the PTY whose controlling side is `controlling`.
fn set_size(controlling: impl AsFd, size: Size) -> Result<(), PtyError> {
    rustix::termios::tcsetwinsize(
        controlling,
        rustix::termios::Winsize::from(pty_process::Size::new(size.rows, size.cols)),
    )
    .map_err(|errno| PtyError::Resize {
        rows: size.rows,
        cols: size.cols,
        source: errno.into(),
    })
}

/// A child process on a PTY, and the write half of that PTY.
#[derive(Debug)]
pub struct PtyProcess {
    writer: PtyWriter,
    /// `None` only once [`PtyProcess::shutdown`] or drop took it.
    child: Option<Child>,
    pid: u32,
    /// How the child ended, once it was reaped.
    exit: Option<Exit>,
    /// Tells the reader the child was reaped; dropped with the process.
    reaped: watch::Sender<bool>,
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
            env,
            current_dir,
            size,
        } = command;
        // The guard protects no data, so a panic while another spawn held it
        // leaves nothing inconsistent.
        let spawning = SPAWNING.lock().unwrap_or_else(PoisonError::into_inner);
        close_inherited_on_exec();
        let (pty, pts) = pty_process::open().map_err(PtyError::Open)?;
        let duplicate = |errno: Errno| PtyError::Duplicate(errno.into());
        let controlling = Arc::new(rustix::io::fcntl_dupfd_cloexec(&pty, 0).map_err(duplicate)?);
        set_size(&controlling, size)?;
        let terminal = rustix::io::fcntl_dupfd_cloexec(&pts, 0).map_err(duplicate)?;
        let mut spawn = pty_process::Command::new(&program)
            .args(&args)
            .env_clear()
            .envs(env)
            .kill_on_drop(true);
        if let Some(dir) = current_dir {
            spawn = spawn.current_dir(dir);
        }
        let child = spawn.spawn(pts).map_err(|source| PtyError::Spawn {
            program: program.to_string_lossy().into_owned(),
            source,
        })?;
        drop(spawning);
        // Dropping `child` on the error path kills it.
        let pid = child.id().ok_or(PtyError::NoPid)?;
        let (reader, writer) = pty.into_split();
        let (reaped, reaped_receiver) = watch::channel(false);
        let process = Self {
            writer: PtyWriter {
                pty: Arc::new(tokio::sync::Mutex::new(writer)),
                controlling: Arc::clone(&controlling),
                reaped: reaped_receiver.clone(),
            },
            child: Some(child),
            pid,
            exit: None,
            reaped,
        };
        let reader = PtyReader {
            pty: reader,
            controlling,
            terminal: Some(terminal),
            reaped: reaped_receiver,
        };
        Ok((process, reader))
    }

    /// The process ID the child has, or had once it was reaped.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// A writer of the PTY that shares its lock with this process's writes.
    pub fn writer(&self) -> PtyWriter {
        self.writer.clone()
    }

    /// Writes all of `bytes` to the PTY, whole and in turn with every other
    /// write ([`PtyWriter::write`]).
    pub async fn write(&self, bytes: &[u8]) -> Result<(), PtyError> {
        self.writer.write(bytes).await
    }

    /// Sets the PTY's size, which sends `SIGWINCH` to the child's
    /// foreground process group, without waiting for a write (see "Size" in
    /// the module documentation).
    pub fn resize(&self, size: Size) -> Result<(), PtyError> {
        set_size(&self.writer.controlling, size)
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
        self.reaped.send_replace(true);
        let exit = Exit::from_status(status)?;
        self.exit = Some(exit);
        Ok(exit)
    }

    /// Kills the child with `SIGKILL` unless it was reaped, reaps it, drops
    /// this process's writer of the PTY, and returns how the child ended.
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
