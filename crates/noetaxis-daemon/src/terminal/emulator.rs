//! The libghostty-vt terminal of a PTY host, the output readers subscribe
//! to, and the replies the terminal writes back to the PTY.
//!
//! # Threads
//!
//! The libghostty-vt C API is not thread-safe, so every handle of the
//! `ghostty-vt` binding is neither `Send` nor `Sync` (its crate
//! documentation, "Thread safety").
//! An [`Emulator`] therefore creates its terminal on a thread of its own and
//! keeps it there for its whole life; everything else talks to that thread
//! through a bounded channel of requests: feed these bytes, resize, take a
//! snapshot, read the screen, read the scrollback.
//! The thread blocks on that channel, never a runtime worker, and ends when
//! the channel closes, that is once the read task ended and the
//! [`Emulator`] was dropped.
//!
//! # Offsets
//!
//! The output is one sequence of bytes, and a byte's offset is the count of
//! output bytes read from the PTY before it, from zero.
//! The read task is the only one that reads the PTY, so it assigns each
//! chunk its starting offset, and the chunk travels with that offset to the
//! terminal's thread and to the readers.
//! The thread keeps the offset of the end of what it was fed, and answers
//! a snapshot, the screen or the scrollback together with that offset
//! ([`At`]): the value holds every output byte before the offset and none at
//! or after it.
//!
//! # Feeding
//!
//! The read task owns the [`PtyReader`]: for each chunk it reads it first
//! appends the chunk to the replay ring (below), then sends it to the
//! terminal's thread, waiting while the channel is full, so a terminal that
//! falls behind holds back the reads and, through the PTY, the child, and
//! only then hands it to the live readers.
//! Requests are served in the order they were sent, so a snapshot or a
//! screen asked for after a reader saw a chunk holds that chunk, and the
//! offset of any answer is never past the end of the ring.
//!
//! A read may end in the middle of an escape sequence or of a UTF-8 code
//! point.
//! libghostty-vt encodes a snapshot of a terminal in that state only if it
//! tracked the unfinished bytes (the binding's `snapshot` module
//! documentation), so the terminal tracks up to [`CONTINUATION_BYTES`] of
//! them; a snapshot asked for while a longer sequence is unfinished, such as
//! a large clipboard write split by a read, fails until the sequence ends.
//!
//! # Replay and readers
//!
//! The emulator keeps the last [`HostOptions::replay_bytes`] output bytes
//! in a ring, with the offset of the first byte it still holds and the
//! total count of bytes read ([`OutputPosition`]); every older byte is
//! dropped, and that count is the drop.
//! [`Emulator::subscribe_from`] answers a [`Subscription`] that yields the
//! retained bytes from the asked offset, then every later chunk as it is
//! read: under the ring's lock it copies the retained bytes and subscribes
//! to the live chunks, and it yields each byte once, at its offset, cutting
//! the bytes it already yielded off a live chunk that the copy also held.
//! So a reader that took a snapshot and subscribes from its offset sees
//! every later byte exactly once, with no gap.
//! An offset older than the ring is refused with [`OutputError::Expired`],
//! one past what was read with [`OutputError::Ahead`].
//!
//! The live chunks go through a `broadcast` channel of [`OUTPUT_CHUNKS`]
//! chunks.
//! A reader that falls further behind loses its place in that channel; it
//! then catches up from the ring the same way, copying the retained bytes
//! from the offset it reached and subscribing to the live chunks again
//! under the ring's lock, so it still sees every byte once.
//! Only a reader that fell behind past the ring, so that the bytes it needs
//! next were dropped, gets [`OutputError::Lagged`] with the offset it
//! reached, then and on every later call, never a chunk after a hole.
//! The terminal itself never misses a chunk.
//!
//! # Scrollback
//!
//! The terminal keeps at most [`HostOptions::scrollback_bytes`] of
//! scrollback, set with `Terminal::set_scrollback_max_bytes` when it is
//! created.
//! The binding documents that cap as "an estimate: libghostty prunes at page
//! granularity (about 400 KiB)" and that "lowering the limit immediately
//! removes eligible complete pages", so the rows kept are the newest ones
//! and their count may run somewhat past the cap.
//! [`Emulator::scrollback`] answers how many scrollback rows the terminal
//! keeps and the text of the newest of them, as many as asked for.
//!
//! # Replies
//!
//! The terminal queues what the output asks of its host as events, such as
//! the answers to device attribute and cursor position queries
//! (`Event::PtyWrite`), a bell or a new title.
//! After each chunk the thread drains them: it hands the bytes of each
//! `Event::PtyWrite` in order to the reply task, which writes them to the
//! PTY through the [`PtyWriter`], so a reply reaches the child whole and in
//! turn with the input written meanwhile; every other event is dropped.
//! The thread never waits for the PTY: the reply task takes at most
//! [`REPLIES`] replies, and while the child leaves its input unread and they
//! wait, a further reply is dropped with a warning instead of stalling the
//! terminal.
//!
//! # Version
//!
//! [`version`] is the version string the linked libghostty-vt reports
//! through the binding's `build_info::version_string`, which a snapshot's
//! format belongs to.
//! The workspace pins `ghostty-vt` `=0.9.0` (`0.9.0+ghostty-vt.1.0.1`),
//! whose `ghostty-vt-sys` records the release vt-1.0.1, version `1.0.1`,
//! in its `GHOSTTY.lock`; the C header it binds documents that "a release
//! returns its version, such as \"1.0.0\"", and its `build.rs` builds the
//! library on Linux with `-Dlib-version-string` read from the release's
//! `LIB_VERSION` (all under `~/.cargo/registry`).
//! The test `the_linked_libghostty_vt_reports_its_version` in
//! `tests/terminal.rs` reads `1.0.1` from the linked library and fails when
//! the library changes.

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use ghostty_vt::{Event, Terminal, TerminalOptions};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use super::pty::{PtyReader, PtyWriter};
use super::snapshot::{Screen, Scrollback, Snapshot, SnapshotError};
use super::{At, Chunk, HostOptions, Offset, Size};

/// How many chunks of output the live readers' channel holds before a
/// reader that does not keep up lags.
pub const OUTPUT_CHUNKS: usize = 1024;

/// The most bytes the read task takes from the PTY at once.
pub const READ_CHUNK_BYTES: usize = 16 * 1024;

/// The most bytes of an unfinished escape sequence or code point the
/// terminal keeps for its snapshots.
pub const CONTINUATION_BYTES: usize = 64 * 1024;

/// How many replies of the terminal wait for the PTY before a further one
/// is dropped.
pub const REPLIES: usize = 64;

/// How many requests wait for the terminal's thread before senders wait.
const REQUESTS: usize = 64;

/// The version string of the linked libghostty-vt, as its build information
/// reports it; see "Version" in the module documentation.
pub fn version() -> Result<&'static str, EmulatorError> {
    ghostty_vt::build_info::version_string().map_err(EmulatorError::Version)
}

/// What the terminal's thread is asked to do.
enum Request {
    Feed(Output),
    Resize {
        size: Size,
        reply: oneshot::Sender<Result<(), EmulatorError>>,
    },
    Snapshot(oneshot::Sender<Result<At<Snapshot>, SnapshotError>>),
    Screen(oneshot::Sender<Result<At<Screen>, SnapshotError>>),
    Scrollback {
        max_rows: usize,
        reply: oneshot::Sender<Result<At<Scrollback>, SnapshotError>>,
    },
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

    /// libghostty-vt could not report its version.
    #[error("cannot read the version of libghostty-vt: {0}")]
    Version(#[source] ghostty_vt::Error),

    /// The terminal's thread ended before it answered.
    #[error("the terminal thread has ended")]
    Stopped,

    /// The child's output ended, so there is nothing left to subscribe to.
    #[error("the output of the PTY has ended")]
    OutputEnded,

    /// A snapshot, the screen or the scrollback could not be read.
    #[error(transparent)]
    Snapshot(#[from] SnapshotError),
}

/// Why a reader cannot have the output from an offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum OutputError {
    /// The ring no longer holds the offset: older bytes were dropped.
    #[error(
        "output offset {offset} is no longer retained; the oldest retained is {first_retained}"
    )]
    Expired {
        /// The offset asked for.
        offset: Offset,
        /// The offset of the oldest byte the ring holds.
        first_retained: Offset,
    },

    /// The offset is past every byte read so far.
    #[error("output offset {offset} is past the {total} bytes read")]
    Ahead {
        /// The offset asked for.
        offset: Offset,
        /// How many bytes were read.
        total: Offset,
    },

    /// The reader fell behind past the replay ring, which dropped the bytes
    /// it needed next; it had every byte before `offset`.
    #[error("the reader fell behind the output at offset {offset}, past the replay ring")]
    Lagged {
        /// The offset of the first byte the reader did not get.
        offset: Offset,
    },
}

/// A chunk of output at its offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    /// The offset of the chunk's first byte.
    pub offset: Offset,
    /// The bytes, never empty.
    pub bytes: Chunk,
}

impl Output {
    /// The offset right after the chunk's last byte.
    pub fn end(&self) -> Offset {
        self.offset.saturating_add(len_offset(self.bytes.len()))
    }
}

/// Where the output stands: how much was read and how much of it the ring
/// still holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputPosition {
    /// How many output bytes were read from the PTY.
    pub total: Offset,
    /// The offset of the oldest byte the ring holds, `total` when it holds
    /// none.
    pub first_retained: Offset,
}

impl OutputPosition {
    /// How many output bytes the ring no longer holds.
    pub fn dropped(&self) -> Offset {
        self.first_retained
    }
}

/// The last bytes of the output, and how many were read.
#[derive(Debug)]
struct Ring {
    bytes: VecDeque<u8>,
    capacity: usize,
    total: Offset,
}

impl Ring {
    fn new(capacity: usize) -> Self {
        Self {
            bytes: VecDeque::new(),
            capacity,
            total: 0,
        }
    }

    fn position(&self) -> OutputPosition {
        OutputPosition {
            total: self.total,
            first_retained: self.total.saturating_sub(len_offset(self.bytes.len())),
        }
    }

    /// Appends `chunk` and drops the oldest bytes past the capacity, and
    /// returns the chunk's offset.
    fn push(&mut self, chunk: &[u8]) -> Offset {
        let offset = self.total;
        let kept = &chunk[chunk.len().saturating_sub(self.capacity)..];
        self.bytes.extend(kept);
        let excess = self.bytes.len().saturating_sub(self.capacity);
        self.bytes.drain(..excess);
        self.total = self.total.saturating_add(len_offset(chunk.len()));
        offset
    }

    /// The retained bytes from `offset` on.
    fn since(&self, offset: Offset) -> Result<Vec<u8>, OutputError> {
        let position = self.position();
        if offset > position.total {
            return Err(OutputError::Ahead {
                offset,
                total: position.total,
            });
        }
        if offset < position.first_retained {
            return Err(OutputError::Expired {
                offset,
                first_retained: position.first_retained,
            });
        }
        let skip = usize::try_from(offset - position.first_retained).unwrap_or(usize::MAX);
        Ok(self.bytes.iter().skip(skip).copied().collect())
    }
}

/// A count of bytes as an offset; a `usize` always fits in a `u64` on the
/// platforms the daemon builds for.
fn len_offset(len: usize) -> Offset {
    Offset::try_from(len).unwrap_or(Offset::MAX)
}

/// A reader of the output from one offset on; see "Replay and readers" in
/// the module documentation.
#[derive(Debug)]
pub struct Subscription {
    shared: Arc<Shared>,
    /// The retained bytes copied when it subscribed or caught up, until
    /// yielded.
    replay: Option<Output>,
    /// `None` when the output had ended before it subscribed.
    live: Option<broadcast::Receiver<Output>>,
    /// The offset of the next byte to yield.
    next: Offset,
    /// Set once it fell behind past the ring: it yields nothing more.
    lagged: bool,
}

impl Subscription {
    /// The offset of the next byte it yields.
    pub fn offset(&self) -> Offset {
        self.next
    }

    /// The next bytes of the output, starting at [`Subscription::offset`],
    /// or `None` once the output ended and every byte was yielded.
    ///
    /// Once it answered [`OutputError::Lagged`] it answers it again.
    /// It is cancel safe: a call dropped before it answered loses no byte,
    /// so it may be one branch of a `select!`.
    pub async fn recv(&mut self) -> Result<Option<Output>, OutputError> {
        if self.lagged {
            return Err(OutputError::Lagged { offset: self.next });
        }
        loop {
            let output = match self.replay.take() {
                Some(output) => output,
                None => {
                    let Some(live) = self.live.as_mut() else {
                        return Ok(None);
                    };
                    match live.recv().await {
                        Ok(output) => output,
                        Err(RecvError::Closed) => return Ok(None),
                        Err(RecvError::Lagged(_)) => {
                            self.catch_up()?;
                            continue;
                        }
                    }
                }
            };
            let end = output.end();
            if end <= self.next {
                // Every byte of it was yielded from the replay already.
                continue;
            }
            if output.offset > self.next {
                // A hole: never sent on, whatever its cause.
                self.lagged = true;
                return Err(OutputError::Lagged { offset: self.next });
            }
            let yielded = usize::try_from(self.next - output.offset).unwrap_or(usize::MAX);
            let bytes = match yielded {
                0 => output.bytes,
                _ => Chunk::from(output.bytes.get(yielded..).unwrap_or_default()),
            };
            let offset = self.next;
            self.next = end;
            return Ok(Some(Output { offset, bytes }));
        }
    }

    /// Takes the retained bytes from the next offset and the live chunks
    /// again, after it lost its place among the live chunks.
    fn catch_up(&mut self) -> Result<(), OutputError> {
        let ring = self.shared.ring();
        let Ok(bytes) = ring.since(self.next) else {
            self.lagged = true;
            return Err(OutputError::Lagged { offset: self.next });
        };
        self.live = self.shared.live.upgrade().map(|live| live.subscribe());
        drop(ring);
        self.replay = (!bytes.is_empty()).then(|| Output {
            offset: self.next,
            bytes: Chunk::from(bytes),
        });
        Ok(())
    }
}

/// What the read task and the subscribers share.
#[derive(Debug)]
struct Shared {
    ring: Mutex<Ring>,
    /// Weak, so the readers see the output end when the read task ends.
    live: broadcast::WeakSender<Output>,
}

impl Shared {
    fn ring(&self) -> std::sync::MutexGuard<'_, Ring> {
        // A panic while the lock was held leaves at worst a ring that lost
        // part of a chunk; the offsets stay consistent with its length.
        self.ring.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A libghostty-vt terminal fed with the output of one PTY.
#[derive(Debug)]
pub struct Emulator {
    requests: mpsc::Sender<Request>,
    shared: Arc<Shared>,
    /// Becomes true once the read task ended.
    ended: watch::Receiver<bool>,
    /// `None` only once [`Emulator::shutdown`] took it.
    reads: Option<JoinHandle<()>>,
    /// `None` only once [`Emulator::shutdown`] took it.
    replies: Option<JoinHandle<()>>,
}

impl Emulator {
    /// Starts a terminal of `size` with `options` on its own thread, the task
    /// that feeds it from `reader` and the task that writes its replies with
    /// `writer`.
    pub async fn start(
        size: Size,
        options: HostOptions,
        reader: PtyReader,
        writer: PtyWriter,
    ) -> Result<Self, EmulatorError> {
        let (requests, receiver) = mpsc::channel(REQUESTS);
        let (reply_sender, reply_receiver) = mpsc::channel(REPLIES);
        let (started, started_receiver) = oneshot::channel();
        thread::Builder::new()
            .name("noetaxis-terminal".to_owned())
            .spawn(move || serve(size, options, receiver, reply_sender, started))
            .map_err(EmulatorError::Thread)?;
        started_receiver
            .await
            .map_err(|_| EmulatorError::Stopped)??;
        let replies = tokio::spawn(write_replies(reply_receiver, writer));
        let (live, _) = broadcast::channel(OUTPUT_CHUNKS);
        let shared = Arc::new(Shared {
            ring: Mutex::new(Ring::new(options.replay_bytes)),
            live: live.downgrade(),
        });
        let (ended_sender, ended) = watch::channel(false);
        let reads = tokio::spawn(read(
            reader,
            requests.clone(),
            Arc::clone(&shared),
            live,
            Ended(ended_sender),
        ));
        Ok(Self {
            requests,
            shared,
            ended,
            reads: Some(reads),
            replies: Some(replies),
        })
    }

    /// A new reader of the output, from the next chunk read on.
    ///
    /// It fails once the child's output ended.
    pub fn subscribe(&self) -> Result<Subscription, EmulatorError> {
        let ring = self.shared.ring();
        let live = self
            .shared
            .live
            .upgrade()
            .ok_or(EmulatorError::OutputEnded)?;
        Ok(Subscription {
            shared: Arc::clone(&self.shared),
            replay: None,
            live: Some(live.subscribe()),
            next: ring.total,
            lagged: false,
        })
    }

    /// A new reader of the output from `offset` on: the retained bytes from
    /// there, then every later chunk.
    ///
    /// Once the output ended it yields the retained bytes and then ends.
    pub fn subscribe_from(&self, offset: Offset) -> Result<Subscription, OutputError> {
        let ring = self.shared.ring();
        let bytes = ring.since(offset)?;
        let live = self.shared.live.upgrade().map(|live| live.subscribe());
        drop(ring);
        let replay = (!bytes.is_empty()).then(|| Output {
            offset,
            bytes: Chunk::from(bytes),
        });
        Ok(Subscription {
            shared: Arc::clone(&self.shared),
            replay,
            live,
            next: offset,
            lagged: false,
        })
    }

    /// How many bytes were read and how many the ring still holds.
    pub fn position(&self) -> OutputPosition {
        self.shared.ring().position()
    }

    /// Waits until the read task ended, at the end of the output or because
    /// the PTY failed or the emulator was shut down.
    ///
    /// Every chunk it read was sent to the terminal before, so a snapshot,
    /// the screen or the scrollback asked for afterwards holds the whole
    /// output.
    pub async fn ended(&self) {
        let mut ended = self.ended.clone();
        // An error means the sender is gone, which it is only once the read
        // task ended.
        let _ = ended.wait_for(|ended| *ended).await;
    }

    /// Resizes the terminal.
    pub async fn resize(&self, size: Size) -> Result<(), EmulatorError> {
        let (reply, answer) = oneshot::channel();
        self.ask(Request::Resize { size, reply }).await?;
        answer.await.map_err(|_| EmulatorError::Stopped)?
    }

    /// A snapshot of the terminal, with every chunk read before the call,
    /// and the offset it holds the output up to.
    pub async fn snapshot(&self) -> Result<At<Snapshot>, EmulatorError> {
        let (reply, answer) = oneshot::channel();
        self.ask(Request::Snapshot(reply)).await?;
        Ok(answer.await.map_err(|_| EmulatorError::Stopped)??)
    }

    /// What the terminal shows, with every chunk read before the call, and
    /// the offset it holds the output up to.
    pub async fn screen(&self) -> Result<At<Screen>, EmulatorError> {
        let (reply, answer) = oneshot::channel();
        self.ask(Request::Screen(reply)).await?;
        Ok(answer.await.map_err(|_| EmulatorError::Stopped)??)
    }

    /// How many scrollback rows the terminal keeps and the text of the
    /// newest `max_rows` of them, with every chunk read before the call, and
    /// the offset it holds the output up to.
    pub async fn scrollback(&self, max_rows: usize) -> Result<At<Scrollback>, EmulatorError> {
        let (reply, answer) = oneshot::channel();
        self.ask(Request::Scrollback { max_rows, reply }).await?;
        Ok(answer.await.map_err(|_| EmulatorError::Stopped)??)
    }

    /// Stops reading the PTY and writing replies, and waits until both tasks
    /// dropped their halves of the PTY; the terminal's thread then ends on
    /// its own.
    pub async fn shutdown(mut self) {
        for task in [self.reads.take(), self.replies.take()]
            .into_iter()
            .flatten()
        {
            task.abort();
            // The task was cancelled or had ended; either way it is gone.
            let _ = task.await;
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
        for task in [self.reads.take(), self.replies.take()]
            .into_iter()
            .flatten()
        {
            task.abort();
        }
    }
}

/// Marks the read task ended when it is dropped, however the task ends.
struct Ended(watch::Sender<bool>);

impl Drop for Ended {
    fn drop(&mut self) {
        self.0.send_replace(true);
    }
}

/// The read task: each chunk of the PTY goes to the ring, then to the
/// terminal, then to the live readers, until the output ends, the PTY fails
/// or the terminal's thread is gone.
async fn read(
    mut reader: PtyReader,
    requests: mpsc::Sender<Request>,
    shared: Arc<Shared>,
    live: broadcast::Sender<Output>,
    _ended: Ended,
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
        let offset = shared.ring().push(&bytes);
        let output = Output {
            offset,
            bytes: Chunk::from(bytes),
        };
        if requests.send(Request::Feed(output.clone())).await.is_err() {
            return;
        }
        // An error only means that no reader is subscribed.
        let _ = live.send(output);
    }
}

/// The reply task: writes each reply of the terminal to the PTY, in order,
/// until the terminal's thread is gone or a write fails.
async fn write_replies(mut replies: mpsc::Receiver<Vec<u8>>, writer: PtyWriter) {
    while let Some(reply) = replies.recv().await {
        if let Err(error) = writer.write(&reply).await {
            // The child's side is gone, so no later reply can reach it.
            tracing::debug!(error = %error, "the PTY host stopped writing replies");
            return;
        }
    }
}

/// The terminal's thread: creates the terminal, reports whether that worked,
/// then serves requests until the channel closes.
fn serve(
    size: Size,
    options: HostOptions,
    mut requests: mpsc::Receiver<Request>,
    replies: mpsc::Sender<Vec<u8>>,
    started: oneshot::Sender<Result<(), EmulatorError>>,
) {
    let mut terminal = match create(size, options) {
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
    // The offset right after the last byte fed.
    let mut fed: Offset = 0;
    while let Some(request) = requests.blocking_recv() {
        // A requester that went away no longer needs its answer, so failed
        // replies are ignored.
        match request {
            Request::Feed(output) => {
                terminal.vt_write(&output.bytes);
                fed = output.end();
                forward_replies(&mut terminal, &replies);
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
                let _ = reply.send(Snapshot::encode(&terminal).map(|value| At::new(fed, value)));
            }
            Request::Screen(reply) => {
                let _ = reply.send(Screen::read(&terminal).map(|value| At::new(fed, value)));
            }
            Request::Scrollback { max_rows, reply } => {
                let _ = reply
                    .send(Scrollback::read(&terminal, max_rows).map(|value| At::new(fed, value)));
            }
        }
    }
}

/// Drains the terminal's events: the bytes of each `PtyWrite` go to the
/// reply task without waiting, every other event is dropped.
fn forward_replies(terminal: &mut Terminal, replies: &mpsc::Sender<Vec<u8>>) {
    for event in terminal.events() {
        let Event::PtyWrite(bytes) = event else {
            continue;
        };
        if bytes.is_empty() {
            continue;
        }
        match replies.try_send(bytes) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                tracing::warn!(
                    pending = REPLIES,
                    "the terminal dropped a reply the child left unread"
                );
            }
            // The reply task ended, so nothing writes to the PTY any more.
            Err(mpsc::error::TrySendError::Closed(_)) => {}
        }
    }
}

/// A terminal of `size` with the scrollback cap of `options`, that tracks
/// unfinished input for its snapshots.
fn create(size: Size, options: HostOptions) -> Result<Terminal, ghostty_vt::Error> {
    let mut terminal = Terminal::new(TerminalOptions {
        cols: size.cols,
        rows: size.rows,
        max_scrollback: options.scrollback_bytes,
    })?;
    terminal.set_scrollback_max_bytes(Some(options.scrollback_bytes))?;
    terminal.set_continuation_max_bytes(CONTINUATION_BYTES)?;
    Ok(terminal)
}
