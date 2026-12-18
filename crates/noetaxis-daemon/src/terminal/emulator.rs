//! The libghostty-vt terminal of a PTY host, and the output readers
//! subscribe to.
//!
//! # Threads
//!
//! The libghostty-vt C API is not thread-safe, so every handle of the
//! `ghostty-vt` binding is neither `Send` nor `Sync` (its crate
//! documentation, "Thread safety").
//! An [`Emulator`] therefore creates its terminal on a thread of its own and
//! keeps it there for its whole life; everything else talks to that thread
//! through a bounded channel of requests: feed these bytes, resize, take a
//! snapshot, read the screen.
//! The thread blocks on that channel, never a runtime worker, and ends when
//! the channel closes, that is once the read task ended and the
//! [`Emulator`] was dropped.
//!
//! # Feeding
//!
//! The read task owns the [`PtyReader`]: it sends each chunk it reads to the
//! terminal's thread, waiting while the channel is full, so a terminal that
//! falls behind holds back the reads and, through the PTY, the child, and
//! only then hands the chunk to the readers of [`Emulator::subscribe`].
//! Requests are served in the order they were sent, so a snapshot or a
//! screen asked for after a reader saw a chunk holds that chunk.
//!
//! A read may end in the middle of an escape sequence or of a UTF-8 code
//! point.
//! libghostty-vt encodes a snapshot of a terminal in that state only if it
//! tracked the unfinished bytes (the binding's `snapshot` module
//! documentation), so the terminal tracks up to [`CONTINUATION_BYTES`] of
//! them; a snapshot asked for while a longer sequence is unfinished, such as
//! a large clipboard write split by a read, fails until the sequence ends.
//!
//! The terminal queues what the output asks of its host, such as answers to
//! device attribute queries, a bell or a new title, as events; the thread
//! drains and drops them after each chunk, so the queue stays empty.
//! Writing those answers back to the PTY is left to the milestone that
//! attaches clients.

use std::io;
use std::thread;

use ghostty_vt::{Terminal, TerminalOptions};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;

use super::pty::PtyReader;
use super::snapshot::{Screen, Snapshot, SnapshotError};
use super::{Chunk, Size};

/// How many chunks of output the readers' channel holds before a reader that
/// does not keep up starts to lose the oldest ones.
pub const OUTPUT_CHUNKS: usize = 1024;

/// The most bytes the read task takes from the PTY at once.
pub const READ_CHUNK_BYTES: usize = 16 * 1024;

/// The most bytes of an unfinished escape sequence or code point the
/// terminal keeps for its snapshots.
pub const CONTINUATION_BYTES: usize = 64 * 1024;

/// How many requests wait for the terminal's thread before senders wait.
const REQUESTS: usize = 64;

/// What the terminal's thread is asked to do.
enum Request {
    Feed(Chunk),
    Resize {
        size: Size,
        reply: oneshot::Sender<Result<(), EmulatorError>>,
    },
    Snapshot(oneshot::Sender<Result<Snapshot, SnapshotError>>),
    Screen(oneshot::Sender<Result<Screen, SnapshotError>>),
}

/// Everything that can go wrong with an [`Emulator`].
#[derive(Debug, thiserror::Error)]
pub enum EmulatorError {
    /// The terminal's thread could not be started.
    #[error("cannot start the terminal thread: {0}")]
    Thread(#[source] io::Error),

    /// libghostty-vt could not create the terminal.
    #[error("cannot create a terminal of {rows} rows and {cols} columns: {source}")]
    Create {
        /// The rows asked for.
        rows: u16,
        /// The columns asked for.
        cols: u16,
        /// The underlying cause.
        #[source]
        source: ghostty_vt::Error,
    },

    /// libghostty-vt could not resize the terminal.
    #[error("cannot resize the terminal to {rows} rows and {cols} columns: {source}")]
    Resize {
        /// The rows asked for.
        rows: u16,
        /// The columns asked for.
        cols: u16,
        /// The underlying cause.
        #[source]
        source: ghostty_vt::Error,
    },

    /// The terminal's thread ended before it answered.
    #[error("the terminal thread has ended")]
    Stopped,

    /// The child's output ended, so there is nothing left to subscribe to.
    #[error("the output of the PTY has ended")]
    OutputEnded,

    /// A snapshot or the screen could not be read.
    #[error(transparent)]
    Snapshot(#[from] SnapshotError),
}

/// A libghostty-vt terminal fed with the output of one PTY.
#[derive(Debug)]
pub struct Emulator {
    requests: mpsc::Sender<Request>,
    /// Weak, so the readers see the output end when the read task ends.
    output: broadcast::WeakSender<Chunk>,
    /// `None` only once [`Emulator::shutdown`] took it.
    reads: Option<JoinHandle<()>>,
}

impl Emulator {
    /// Starts a terminal of `size` on its own thread and the task that feeds
    /// it from `reader`.
    pub async fn start(size: Size, reader: PtyReader) -> Result<Self, EmulatorError> {
        let (requests, receiver) = mpsc::channel(REQUESTS);
        let (started, started_receiver) = oneshot::channel();
        thread::Builder::new()
            .name("noetaxis-terminal".to_owned())
            .spawn(move || serve(size, receiver, started))
            .map_err(EmulatorError::Thread)?;
        started_receiver
            .await
            .map_err(|_| EmulatorError::Stopped)??;
        let (output, _) = broadcast::channel(OUTPUT_CHUNKS);
        let weak = output.downgrade();
        let reads = tokio::spawn(read(reader, requests.clone(), output));
        Ok(Self {
            requests,
            output: weak,
            reads: Some(reads),
        })
    }

    /// A new reader of the output, from the next chunk read on.
    pub fn subscribe(&self) -> Result<broadcast::Receiver<Chunk>, EmulatorError> {
        self.output
            .upgrade()
            .map(|output| output.subscribe())
            .ok_or(EmulatorError::OutputEnded)
    }

    /// Resizes the terminal.
    pub async fn resize(&self, size: Size) -> Result<(), EmulatorError> {
        let (reply, answer) = oneshot::channel();
        self.ask(Request::Resize { size, reply }).await?;
        answer.await.map_err(|_| EmulatorError::Stopped)?
    }

    /// A snapshot of the terminal, with every chunk read before the call.
    pub async fn snapshot(&self) -> Result<Snapshot, EmulatorError> {
        let (reply, answer) = oneshot::channel();
        self.ask(Request::Snapshot(reply)).await?;
        Ok(answer.await.map_err(|_| EmulatorError::Stopped)??)
    }

    /// What the terminal shows, with every chunk read before the call.
    pub async fn screen(&self) -> Result<Screen, EmulatorError> {
        let (reply, answer) = oneshot::channel();
        self.ask(Request::Screen(reply)).await?;
        Ok(answer.await.map_err(|_| EmulatorError::Stopped)??)
    }

    /// Stops reading the PTY and waits until the read task dropped its read
    /// half; the terminal's thread then ends on its own.
    pub async fn shutdown(mut self) {
        if let Some(reads) = self.reads.take() {
            reads.abort();
            // The task was cancelled or had ended; either way it is gone.
            let _ = reads.await;
        }
    }

    async fn ask(&self, request: Request) -> Result<(), EmulatorError> {
        self.requests
            .send(request)
            .await
            .map_err(|_| EmulatorError::Stopped)
    }
}

impl Drop for Emulator {
    fn drop(&mut self) {
        if let Some(reads) = self.reads.take() {
            reads.abort();
        }
    }
}

/// The read task: each chunk of the PTY goes to the terminal, then to the
/// readers, until the child's side closes, the PTY fails or the terminal's
/// thread is gone.
async fn read(
    mut reader: PtyReader,
    requests: mpsc::Sender<Request>,
    output: broadcast::Sender<Chunk>,
) {
    loop {
        let bytes = match reader.read(READ_CHUNK_BYTES).await {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(error = %error, "the PTY host stopped reading its PTY");
                return;
            }
        };
        let chunk = Chunk::from(bytes);
        if requests
            .send(Request::Feed(Chunk::clone(&chunk)))
            .await
            .is_err()
        {
            return;
        }
        // An error only means that no reader is subscribed.
        let _ = output.send(chunk);
    }
}

/// The terminal's thread: creates the terminal, reports whether that worked,
/// then serves requests until the channel closes.
fn serve(
    size: Size,
    mut requests: mpsc::Receiver<Request>,
    started: oneshot::Sender<Result<(), EmulatorError>>,
) {
    let mut terminal = match create(size) {
        Ok(terminal) => {
            if started.send(Ok(())).is_err() {
                return;
            }
            terminal
        }
        Err(source) => {
            let _ = started.send(Err(EmulatorError::Create {
                rows: size.rows,
                cols: size.cols,
                source,
            }));
            return;
        }
    };
    while let Some(request) = requests.blocking_recv() {
        // A requester that went away no longer needs its answer, so failed
        // replies are ignored.
        match request {
            Request::Feed(chunk) => {
                terminal.vt_write(&chunk);
                terminal.events().for_each(drop);
            }
            Request::Resize { size, reply } => {
                let resized = terminal
                    .resize(size.cols, size.rows, 0, 0)
                    .map_err(|source| EmulatorError::Resize {
                        rows: size.rows,
                        cols: size.cols,
                        source,
                    });
                let _ = reply.send(resized);
            }
            Request::Snapshot(reply) => {
                let _ = reply.send(Snapshot::encode(&terminal));
            }
            Request::Screen(reply) => {
                let _ = reply.send(Screen::read(&terminal));
            }
        }
    }
}

/// A terminal of `size` that tracks unfinished input for its snapshots.
fn create(size: Size) -> Result<Terminal, ghostty_vt::Error> {
    let mut terminal = Terminal::new(TerminalOptions {
        cols: size.cols,
        rows: size.rows,
        ..TerminalOptions::default()
    })?;
    terminal.set_continuation_max_bytes(CONTINUATION_BYTES)?;
    Ok(terminal)
}
