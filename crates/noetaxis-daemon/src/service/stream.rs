//! The event stream of a workspace: a subscription replays the events after
//! a cursor from the store and then follows the workspace live, with no
//! transport.
//!
//! # Pull from the store
//!
//! A subscription never receives an event from the code that committed it.
//! Its feeder task reads the events after its cursor with
//! [`Store::events_after`], on a blocking thread, and forwards them in
//! sequence order through a bounded queue; the transport takes them from
//! the queue with [`Subscription::next`].
//! So every event a subscriber receives was read from the committed store,
//! and the boundary between replay and live events can neither drop nor
//! repeat one: there is one cursor, and the next read starts after it.
//!
//! The feeder reads again as soon as a read returned events, and otherwise
//! waits for one of:
//!
//! - the advanced signal of the workspace ([`Service::watch_advanced`]),
//!   which this process raises after each commit;
//! - the periodic check, every [`EXTERNAL_COMMIT_CHECK`], which finds the
//!   events committed by another process, such as the administrative
//!   commands of `noetaxisd` beside the running daemon;
//! - the end of the subscription.
//!
//! The signal is marked seen before each read, so a commit signalled during
//! a read wakes the next wait.
//!
//! # Subscribing
//!
//! [`Service::subscribe`] decides before any event is sent: a cursor older
//! than the retained events, or beyond the latest sequence number, is
//! answered with [`SubscribeAnswer::ResnapshotRequired`]; any other cursor
//! starts a [`Subscription`] whose `latest_seq` is the workspace's latest
//! sequence number at that moment.
//!
//! # Slow subscribers
//!
//! The queue holds at most the service's event buffer, [`EVENT_BUFFER`]
//! unless `noetaxisd run` sets another.
//! Until the subscriber has taken its backlog, the feeder waits for room in
//! the queue, so a subscriber replays at its own pace:
//!
//! - The feeder has caught up once a read returned no event or reached the
//!   workspace's latest sequence number in that read; events committed
//!   while it replays are backlog too, not only those up to `latest_seq`.
//! - The events it queued before catching up are still backlog while the
//!   subscriber has not taken them all.
//!   They are taken first, so with `live` events queued since the catch-up
//!   and `queued` events in the queue, `queued - live` of them remain.
//!
//! Once no backlog event remains queued, the subscriber is live: an event
//! that finds the queue full, which then holds only events committed after
//! the catch-up, ends the subscription with [`StreamEnd::SlowConsumer`]
//! instead of holding the daemon back; the subscriber reconnects and
//! replays from its cursor.
//!
//! # Going away
//!
//! When the service moves to [`Phase::GoingAway`] on shutdown (see
//! "Shutting down" in the [service](super) documentation), each feeder reads
//! the store until a read that started after the move returns no event,
//! queues every event it read, waiting for room as it does for the backlog,
//! and ends the subscription with [`StreamEnd::GoingAway`].
//! Unlike every other end, this one does not win over the events still
//! queued: [`Subscription::next`] yields them all first, so a subscriber
//! receives every event committed before the shutdown, the `interrupted`
//! ones included, and then the end.

use std::num::{NonZeroU64, NonZeroUsize};
use std::sync::Arc;
use std::time::Duration;

use noetaxis_protocol::{self as protocol, DisconnectReason, ErrorBody, ResnapshotRequired};
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::{self, JoinHandle};
use tokio::time::{self, MissedTickBehavior};

use super::{Lifecycle, Phase, Service, internal, parse_workspace_id, protocol_event, store_error};
use crate::id::WorkspaceId;
use crate::store::{EventsAfter, Store};

/// How many events the queue of one subscription holds by default.
pub const EVENT_BUFFER: NonZeroUsize = match NonZeroUsize::new(1024) {
    Some(buffer) => buffer,
    None => NonZeroUsize::MIN,
};

/// The environment variable that sets the event buffer of `noetaxisd run`
/// when its `--event-buffer` flag is absent.
pub const EVENT_BUFFER_VAR: &str = "NOETAXIS_EVENT_BUFFER";

/// How many of the latest events of each workspace `noetaxisd run` keeps by
/// default.
pub const DEFAULT_EVENT_RETENTION: NonZeroU64 = match NonZeroU64::new(100_000) {
    Some(retention) => retention,
    None => NonZeroU64::MIN,
};

/// The environment variable that sets the event retention of `noetaxisd
/// run` when its `--event-retention` flag is absent.
pub const EVENT_RETENTION_VAR: &str = "NOETAXIS_EVENT_RETENTION";

/// How often an idle feeder reads the store for events another process
/// committed; the longest such an event waits before a live stream gets it.
pub const EXTERNAL_COMMIT_CHECK: Duration = Duration::from_millis(250);

/// The most events one store read of a feeder returns.
const READ_PAGE: usize = 256;

/// The answer to a subscription.
#[derive(Debug)]
pub enum SubscribeAnswer {
    /// The cursor can be followed.
    Following(Subscription),
    /// The cursor is outside the retained events; nothing was sent.
    ResnapshotRequired(ResnapshotRequired),
}

/// Why a subscription ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEnd {
    /// The subscriber was live and its queue was full of events committed
    /// after its backlog when a new event was to be queued.
    SlowConsumer,
    /// Retention deleted events after the feeder's cursor before it read
    /// them.
    ResnapshotRequired(ResnapshotRequired),
    /// The store could not be read.
    Failed(ErrorBody),
    /// The daemon is shutting down, and every event committed before was
    /// sent.
    GoingAway,
}

impl StreamEnd {
    /// The protocol's reason for closing the stream.
    pub fn reason(&self) -> DisconnectReason {
        match self {
            Self::SlowConsumer => DisconnectReason::SlowConsumer,
            Self::ResnapshotRequired(_) => DisconnectReason::ResnapshotRequired,
            Self::Failed(_) => DisconnectReason::Internal,
            Self::GoingAway => DisconnectReason::GoingAway,
        }
    }
}

/// What [`Subscription::next`] yields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    /// The event after the previous one.
    Event(protocol::Event),
    /// The subscription ended; it yields nothing more.
    End(StreamEnd),
}

/// The events of one workspace after a cursor, replayed and then live.
///
/// Dropping it stops its feeder.
#[derive(Debug)]
pub struct Subscription {
    after: u64,
    latest_seq: u64,
    events: mpsc::Receiver<protocol::Event>,
    end: Option<oneshot::Receiver<StreamEnd>>,
    /// Whether the feeder ended with [`StreamEnd::GoingAway`], whose queued
    /// events still go out before the end.
    going_away: bool,
    feeder: JoinHandle<()>,
}

impl Subscription {
    /// The cursor the subscription started after.
    pub fn after(&self) -> u64 {
        self.after
    }

    /// The workspace's latest sequence number when the subscription was
    /// accepted: the events up to it are replay; the later ones are live
    /// once the subscriber has taken its backlog (see "Slow subscribers" in
    /// the module documentation).
    pub fn latest_seq(&self) -> u64 {
        self.latest_seq
    }

    /// The next event in sequence order, or how the subscription ended.
    ///
    /// The end wins over the events still queued, except
    /// [`StreamEnd::GoingAway`], which comes after them (see "Going away" in
    /// the module documentation). It is cancel safe.
    pub async fn next(&mut self) -> Next {
        if !self.going_away {
            let Self { events, end, .. } = self;
            let Some(ending) = end.as_mut() else {
                return Next::End(ended_before());
            };
            let next = tokio::select! {
                biased;
                ended = ending => {
                    *end = None;
                    Err(ended.unwrap_or_else(|_| feeder_gone()))
                }
                event = events.recv() => Ok(event),
            };
            let ended = match next {
                Ok(Some(event)) => return Next::Event(event),
                // The feeder settles the end before it drops the queue.
                Ok(None) => self.settled().await,
                Err(ended) => ended,
            };
            if ended != StreamEnd::GoingAway {
                return Next::End(ended);
            }
            self.going_away = true;
        }
        // The feeder is done, so the queue ends once it is empty.
        match self.events.recv().await {
            Some(event) => Next::Event(event),
            None => Next::End(StreamEnd::GoingAway),
        }
    }

    /// Waits for the end of the subscription, without taking events.
    ///
    /// [`StreamEnd::GoingAway`] is not answered here, as the events queued
    /// before it are still to be taken with [`Subscription::next`]: once the
    /// feeder ended with it, this waits forever.
    /// It is cancel safe.
    pub async fn ended(&mut self) -> StreamEnd {
        if !self.going_away {
            match self.settled().await {
                StreamEnd::GoingAway => self.going_away = true,
                ended => return ended,
            }
        }
        std::future::pending().await
    }

    /// The end the feeder settled, once it did.
    async fn settled(&mut self) -> StreamEnd {
        let Some(ending) = self.end.as_mut() else {
            return ended_before();
        };
        let ended = ending.await.unwrap_or_else(|_| feeder_gone());
        self.end = None;
        ended
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.feeder.abort();
    }
}

fn ended_before() -> StreamEnd {
    StreamEnd::Failed(internal("the subscription has already ended".to_owned()))
}

fn feeder_gone() -> StreamEnd {
    StreamEnd::Failed(internal(
        "the event feeder stopped without an answer".to_owned(),
    ))
}

impl Service {
    /// Subscribes to the events of the workspace `workspace_id` after the
    /// cursor `after`, or answers that the cursor needs a new snapshot; see
    /// "Subscribing" in the module documentation.
    pub async fn subscribe(
        &self,
        workspace_id: &str,
        after: u64,
    ) -> Result<SubscribeAnswer, ErrorBody> {
        let id = parse_workspace_id(workspace_id)?;
        // Watched before the first read, so no later commit goes unseen.
        let advanced = self.watch_advanced(&id);
        let probe = id.clone();
        let range = self
            .blocking(move |store| store.events_after(&probe, after, 0).map_err(store_error))
            .await?;
        let latest = match range {
            EventsAfter::TooOld {
                first_retained,
                latest,
                ..
            } => {
                return Ok(SubscribeAnswer::ResnapshotRequired(ResnapshotRequired {
                    first_available_seq: first_retained,
                    latest_seq: latest,
                }));
            }
            EventsAfter::Events {
                first_retained,
                latest,
                ..
            } => {
                if after > latest {
                    return Ok(SubscribeAnswer::ResnapshotRequired(ResnapshotRequired {
                        first_available_seq: first_retained,
                        latest_seq: latest,
                    }));
                }
                latest
            }
        };

        let phase = self.lifecycle.phase.subscribe();
        let (sender, events) = mpsc::channel(self.event_buffer.get());
        let (settle, end) = oneshot::channel();
        let feeder = Feeder {
            store: Arc::clone(&self.store),
            workspace_id: id,
            cursor: after,
            live: None,
            page: READ_PAGE.min(self.event_buffer.get()),
            events: sender,
            advanced,
            phase,
        };
        Ok(SubscribeAnswer::Following(Subscription {
            after,
            latest_seq: latest,
            events,
            end: Some(end),
            going_away: false,
            feeder: tokio::spawn(feeder.run(settle)),
        }))
    }
}

/// The task that reads one subscription's events from the store and queues
/// them.
struct Feeder {
    store: Arc<Store>,
    workspace_id: WorkspaceId,
    /// The sequence number of the last event queued.
    cursor: u64,
    /// How many events were queued since the feeder caught up with the
    /// store, or `None` while it has not.
    live: Option<usize>,
    page: usize,
    events: mpsc::Sender<protocol::Event>,
    advanced: watch::Receiver<u64>,
    /// The phase of the service; see "Going away" in the module
    /// documentation.
    phase: watch::Receiver<Phase>,
}

impl Feeder {
    async fn run(mut self, settle: oneshot::Sender<StreamEnd>) {
        if let Some(ended) = self.feed().await {
            // When the subscription is gone, nobody waits for the answer.
            let _ = settle.send(ended);
        }
    }

    /// Feeds the queue until the subscription ends, answering why, or until
    /// the subscriber is gone, answering `None`.
    async fn feed(&mut self) -> Option<StreamEnd> {
        let mut check = time::interval(EXTERNAL_COMMIT_CHECK);
        check.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            self.advanced.borrow_and_update();
            // Read before the store, so a read that finds no event after the
            // move has seen every event committed before it.
            let going_away = *self.phase.borrow_and_update() >= Phase::GoingAway;
            let (events, latest) = match self.read().await {
                Ok(EventsAfter::Events { events, latest, .. }) => (events, latest),
                Ok(EventsAfter::TooOld {
                    first_retained,
                    latest,
                    ..
                }) => {
                    return Some(StreamEnd::ResnapshotRequired(ResnapshotRequired {
                        first_available_seq: first_retained,
                        latest_seq: latest,
                    }));
                }
                Err(error) => return Some(StreamEnd::Failed(error)),
            };
            if events.is_empty() {
                if going_away {
                    return Some(StreamEnd::GoingAway);
                }
                self.caught_up();
                tokio::select! {
                    changed = self.advanced.changed() => {
                        if changed.is_err() {
                            return Some(StreamEnd::Failed(internal(
                                "the daemon no longer signals this workspace".to_owned(),
                            )));
                        }
                    }
                    _ = check.tick() => {}
                    () = Lifecycle::reached(&mut self.phase, Phase::GoingAway) => {}
                    () = self.events.closed() => return None,
                }
                continue;
            }
            for event in events {
                let seq = event.seq;
                if seq != self.cursor.saturating_add(1) {
                    return Some(StreamEnd::Failed(internal(format!(
                        "the store answered event {seq} after event {}",
                        self.cursor
                    ))));
                }
                let event = protocol_event(&event);
                if going_away || self.backlog_queued() {
                    if self.events.send(event).await.is_err() {
                        return None;
                    }
                } else {
                    match self.events.try_send(event) {
                        Ok(()) => {}
                        Err(TrySendError::Full(_)) => return Some(StreamEnd::SlowConsumer),
                        Err(TrySendError::Closed(_)) => return None,
                    }
                }
                if let Some(live) = self.live.as_mut() {
                    *live = live.saturating_add(1);
                }
                self.cursor = seq;
            }
            if self.cursor >= latest {
                self.caught_up();
            }
        }
    }

    /// Marks the feeder as caught up with the store, once.
    fn caught_up(&mut self) {
        self.live.get_or_insert(0);
    }

    /// Whether the queue may still hold an event of the backlog, so the next
    /// event waits for room; see "Slow subscribers" in the module
    /// documentation.
    fn backlog_queued(&self) -> bool {
        let queued = self
            .events
            .max_capacity()
            .saturating_sub(self.events.capacity());
        self.live.is_none_or(|live| queued > live)
    }

    /// The next page of events after the cursor, read on a blocking thread.
    async fn read(&self) -> Result<EventsAfter, ErrorBody> {
        let store = Arc::clone(&self.store);
        let workspace_id = self.workspace_id.clone();
        let (after, page) = (self.cursor, self.page);
        task::spawn_blocking(move || {
            store
                .events_after(&workspace_id, after, page)
                .map_err(store_error)
        })
        .await
        .map_err(|error| internal(format!("a store task failed: {error}")))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_documented_defaults_hold() {
        assert_eq!(EVENT_BUFFER.get(), 1024);
        assert_eq!(DEFAULT_EVENT_RETENTION.get(), 100_000);
        assert_eq!(EXTERNAL_COMMIT_CHECK, Duration::from_millis(250));
    }

    #[test]
    fn each_end_closes_the_stream_with_its_reason() {
        let answer = ResnapshotRequired {
            first_available_seq: 4,
            latest_seq: 9,
        };
        for (end, reason) in [
            (StreamEnd::SlowConsumer, DisconnectReason::SlowConsumer),
            (
                StreamEnd::ResnapshotRequired(answer),
                DisconnectReason::ResnapshotRequired,
            ),
            (
                StreamEnd::Failed(internal("x".to_owned())),
                DisconnectReason::Internal,
            ),
            (StreamEnd::GoingAway, DisconnectReason::GoingAway),
        ] {
            assert_eq!(end.reason(), reason);
        }
    }
}
