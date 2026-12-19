//! The queue of one client's terminal output, between the feeder that reads
//! the client's subscription and the transport that writes the client's
//! frames; see "Following the output" in the [terminals](super) module
//! documentation.
//!
//! It holds at most [`OUTPUT_QUEUE_CHUNKS`] chunks of at most
//! [`READ_CHUNK_BYTES`] each.
//! A chunk is the bytes of one read of the PTY, a single line when a program
//! prints lines one at a time and the daemon reads as fast, so a queue that
//! counted every read would fill after a few kilobytes of backlog: a moment
//! in which the client's transport is not scheduled would end a stream
//! whose client keeps up.
//! So a chunk pushed behind others joins the last one queued when it starts
//! where that one ends and both fit in [`READ_CHUNK_BYTES`], and the queue
//! is full only once its backlog fills [`OUTPUT_QUEUE_CHUNKS`] chunks that
//! no further chunk can join, about 4 MiB of output for one that keeps
//! coming.
//! The client receives the same bytes at the same offsets either way.
//!
//! [`output_queue`] makes the two ends: the [`QueueSender`] of the feeder,
//! whose [`QueueSender::push`] never waits, and the [`QueueReceiver`] of the
//! stream, whose [`QueueReceiver::recv`] waits for a chunk and answers
//! `None` once the sender is gone and nothing is left.
//! Dropping the receiver closes the queue for the sender.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::Notify;

use super::OUTPUT_QUEUE_CHUNKS;
use crate::terminal::emulator::{Output, READ_CHUNK_BYTES};

/// Why [`QueueSender::push`] did not queue a chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Refused {
    /// The queue holds [`OUTPUT_QUEUE_CHUNKS`] chunks and the chunk cannot
    /// join the last one.
    Full,
    /// The receiver is gone.
    Closed,
}

/// A queued chunk: one read of the PTY, or several that followed each
/// other, joined.
#[derive(Debug)]
enum Queued {
    One(Output),
    Joined { offset: u64, bytes: Vec<u8> },
}

impl Queued {
    fn len(&self) -> usize {
        match self {
            Self::One(output) => output.bytes.len(),
            Self::Joined { bytes, .. } => bytes.len(),
        }
    }

    fn end(&self) -> u64 {
        let offset = match self {
            Self::One(output) => output.offset,
            Self::Joined { offset, .. } => *offset,
        };
        offset.saturating_add(u64::try_from(self.len()).unwrap_or(u64::MAX))
    }

    /// Appends `chunk` when it starts where this one ends and both fit in
    /// [`READ_CHUNK_BYTES`]; otherwise hands it back.
    fn join(&mut self, chunk: Output) -> Option<Output> {
        let fits = self.len().saturating_add(chunk.bytes.len()) <= READ_CHUNK_BYTES;
        if chunk.offset != self.end() || !fits {
            return Some(chunk);
        }
        match self {
            Self::One(first) => {
                let offset = first.offset;
                let mut bytes = Vec::with_capacity(first.bytes.len() + chunk.bytes.len());
                bytes.extend_from_slice(&first.bytes);
                bytes.extend_from_slice(&chunk.bytes);
                *self = Self::Joined { offset, bytes };
            }
            Self::Joined { bytes, .. } => bytes.extend_from_slice(&chunk.bytes),
        }
        None
    }

    fn into_output(self) -> Output {
        match self {
            Self::One(output) => output,
            Self::Joined { offset, bytes } => Output {
                offset,
                bytes: bytes.into(),
            },
        }
    }
}

#[derive(Debug, Default)]
struct State {
    chunks: VecDeque<Queued>,
    sender_gone: bool,
    receiver_gone: bool,
}

#[derive(Debug, Default)]
struct Shared {
    state: Mutex<State>,
    /// Raised for the receiver after a push and when the sender is gone.
    pushed: Notify,
    /// Raised for the sender when the receiver is gone.
    closed: Notify,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        // Every change of the state is one assignment or one queue
        // operation, so a thread that failed while holding the lock left it
        // consistent.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The feeder's end of a queue.
#[derive(Debug)]
pub(super) struct QueueSender(Arc<Shared>);

/// The stream's end of a queue.
#[derive(Debug)]
pub(super) struct QueueReceiver(Arc<Shared>);

/// A new, empty queue.
pub(super) fn output_queue() -> (QueueSender, QueueReceiver) {
    let shared = Arc::new(Shared::default());
    (QueueSender(Arc::clone(&shared)), QueueReceiver(shared))
}

impl QueueSender {
    /// Queues `chunk`, joined to the last chunk queued when it can be, or
    /// answers why it did not, without waiting.
    pub(super) fn push(&self, chunk: Output) -> Result<(), Refused> {
        let mut state = self.0.state();
        if state.receiver_gone {
            return Err(Refused::Closed);
        }
        let chunk = match state.chunks.back_mut() {
            Some(last) => match last.join(chunk) {
                None => return Ok(()),
                Some(chunk) => chunk,
            },
            None => chunk,
        };
        if state.chunks.len() >= OUTPUT_QUEUE_CHUNKS {
            return Err(Refused::Full);
        }
        state.chunks.push_back(Queued::One(chunk));
        drop(state);
        self.0.pushed.notify_one();
        Ok(())
    }

    /// Resolves once the receiver is gone.
    pub(super) async fn closed(&self) {
        loop {
            let notified = self.0.closed.notified();
            if self.0.state().receiver_gone {
                return;
            }
            notified.await;
        }
    }
}

impl Drop for QueueSender {
    fn drop(&mut self) {
        self.0.state().sender_gone = true;
        self.0.pushed.notify_one();
    }
}

impl QueueReceiver {
    /// The next chunk, waiting for one, or `None` once the sender is gone
    /// and every chunk was taken.
    ///
    /// It is cancel safe.
    pub(super) async fn recv(&mut self) -> Option<Output> {
        loop {
            // A push after the check below stores its notification for this
            // wait, so none is lost.
            let notified = self.0.pushed.notified();
            {
                let mut state = self.0.state();
                if let Some(chunk) = state.chunks.pop_front() {
                    return Some(chunk.into_output());
                }
                if state.sender_gone {
                    return None;
                }
            }
            notified.await;
        }
    }
}

impl Drop for QueueReceiver {
    fn drop(&mut self) {
        self.0.state().receiver_gone = true;
        self.0.closed.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(offset: u64, bytes: &[u8]) -> Output {
        Output {
            offset,
            bytes: bytes.into(),
        }
    }

    fn len(bytes: usize) -> u64 {
        u64::try_from(bytes).unwrap()
    }

    #[tokio::test]
    async fn chunks_behind_others_join_the_last_one_and_come_out_with_the_same_bytes() {
        let (sender, mut receiver) = output_queue();
        // A queue with room for no more chunks still takes every chunk that
        // joins the last one.
        for line in 0..OUTPUT_QUEUE_CHUNKS {
            let offset = len(line * READ_CHUNK_BYTES);
            sender.push(chunk(offset, &[b'x'; 6])).unwrap();
            let rest = vec![b'y'; READ_CHUNK_BYTES - 6];
            sender.push(chunk(offset + 6, &rest)).unwrap();
        }
        let next = len(OUTPUT_QUEUE_CHUNKS * READ_CHUNK_BYTES);
        assert_eq!(sender.push(chunk(next, b"z")), Err(Refused::Full));

        for line in 0..OUTPUT_QUEUE_CHUNKS {
            let taken = receiver.recv().await.unwrap();
            assert_eq!(taken.offset, len(line * READ_CHUNK_BYTES));
            assert_eq!(taken.bytes.len(), READ_CHUNK_BYTES);
            assert_eq!(&taken.bytes[..7], b"xxxxxxy");
        }
        // Taken, the queue has room again, and a chunk that does not follow
        // the last one queued is queued on its own.
        sender.push(chunk(next, b"line 1\r\n")).unwrap();
        sender.push(chunk(next + 8, b"line 2\r\n")).unwrap();
        sender.push(chunk(next + 20, b"apart")).unwrap();
        let joined = receiver.recv().await.unwrap();
        assert_eq!(
            (joined.offset, &*joined.bytes),
            (next, &b"line 1\r\nline 2\r\n"[..])
        );
        let apart = receiver.recv().await.unwrap();
        assert_eq!((apart.offset, &*apart.bytes), (next + 20, &b"apart"[..]));
    }

    #[tokio::test]
    async fn a_full_queue_refuses_a_chunk_that_cannot_join_and_each_end_sees_the_other_go() {
        let (sender, mut receiver) = output_queue();
        for index in 0..OUTPUT_QUEUE_CHUNKS {
            sender
                .push(chunk(len(index * 2 * READ_CHUNK_BYTES), b"a"))
                .unwrap();
        }
        let last = len((OUTPUT_QUEUE_CHUNKS - 1) * 2 * READ_CHUNK_BYTES);
        // The last chunk queued takes what follows it, up to its bound.
        sender.push(chunk(last + 1, b"b")).unwrap();
        let too_long = vec![b'c'; READ_CHUNK_BYTES - 1];
        assert_eq!(sender.push(chunk(last + 2, &too_long)), Err(Refused::Full));
        assert_eq!(sender.push(chunk(last + 5, b"d")), Err(Refused::Full));

        drop(sender);
        let mut taken = 0;
        while let Some(output) = receiver.recv().await {
            taken += 1;
            if output.offset == last {
                assert_eq!(&*output.bytes, b"ab");
            }
        }
        assert_eq!(taken, OUTPUT_QUEUE_CHUNKS);

        let (sender, receiver) = output_queue();
        drop(receiver);
        sender.closed().await;
        assert_eq!(sender.push(chunk(0, b"a")), Err(Refused::Closed));
    }
}
