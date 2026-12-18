//! The workspace service: the operations of the session protocol over the
//! store, with no transport.
//!
//! [`Service`] answers every request of protocol version 1: negotiation,
//! listing, showing, creating and renaming workspaces, listing, creating and
//! closing sessions, snapshots, attach and detach, in [`stream`], the
//! subscriptions of the event stream, in [`sources`], registering,
//! listing, showing, removing and discovering the sources of a workspace,
//! in [`knowledge`], reading the schema, the semantic model and the verified
//! knowledge of a discovered source, resolving terms and validating a
//! statement without running it, in [`queries`], creating SQL blocks,
//! executing them, running agent queries under the workspace's query
//! policy, showing that policy and showing and cancelling their queries, in
//! [`artifacts`], showing, paging and
//! deleting the artifacts that completed queries keep, in [`devices`],
//! enrolling, listing, revoking and authenticating the devices of the
//! remote listener, in [`approvals`], proposing semantic corrections,
//! listing, showing and deciding their approvals, showing the approval
//! policy and denying an approval no one decided in time, in
//! [`terminals`], creating terminal blocks, showing them, taking snapshots
//! of their screens, following their output, and sending them input,
//! resizes and signals, and, in [`agents`], creating Agent blocks, showing
//! them, sending them messages, resuming them, reading their transcripts
//! and deciding the tool permissions Claude Code asks for, each turn a
//! Claude Code process the service drives to its end.
//! It takes and returns the types of `noetaxis-protocol` and refuses with
//! its structured [`ErrorBody`]; the transport only carries them.
//!
//! # The store from async code
//!
//! The store is synchronous, so every method that reads or writes it runs
//! the store call on a blocking thread with [`task::spawn_blocking`] and
//! awaits it; no store call runs on an async worker thread.
//! A store error is mapped to the protocol code that names it, and any
//! failure the client cannot fix is [`ErrorCode::Internal`].
//!
//! # Idempotency
//!
//! Each mutation takes an [`IdempotencyKey`] and runs as a keyed write of the
//! store: the fingerprint of the request is the canonical JSON text of the
//! operation's name and its parameters, the path IDs and the request body
//! as the protocol type parsed it (object keys sorted, no whitespace), and
//! the response stored under the key is the serialized protocol response.
//! A retry with the same key and request is answered with that stored text,
//! so it is the first response, unchanged; the same key with another
//! request is refused with [`ErrorCode::IdempotencyKeyReused`].
//!
//! # Attach and detach
//!
//! Attach and detach are presence of one client connection
//! ([`ClientConnection`]), kept in memory and never written to the store, so
//! they change no session and record no event.
//! A connection that ends without detaching is released when its
//! [`ClientConnection`] is dropped.
//!
//! # The advanced signal
//!
//! Each workspace has a signal that holds the highest sequence number this
//! process committed for it and wakes its watchers when it rises
//! ([`Service::watch_advanced`]).
//! It is raised after a commit, never before, by every mutation of this
//! service, by the driver of each query after each of its transitions, by
//! the timeout of each approval that denies it, by the owner of each
//! terminal that records its end, by the driver of each Agent block's turn
//! after each line it records, and by the control lines of
//! `noetaxisd run` ([`Service::advanced`]); it
//! carries no event, so a watcher reads the events from the store, where
//! they already are.
//! The feeders of [`stream`] are its watchers.
//!
//! # Shutting down
//!
//! The service is in one [`Phase`] at a time, which only moves forward:
//! [`Phase::Serving`], then [`Phase::ShuttingDown`], then
//! [`Phase::GoingAway`].
//! Work is admitted only while it serves: the transport takes an
//! [`Admitted`] ticket with [`Service::admit`] for each mutating request,
//! each query's driver holds one until its query reached a terminal state,
//! the owner of each live terminal holds one until it recorded the
//! terminal's end, and the driver of each Agent block's turn holds one until
//! it recorded the turn's end; once the service stops serving,
//! [`Service::admit`]
//! refuses with [`ErrorCode::ShuttingDown`].
//! Each event stream and each terminal output stream holds a [`Streaming`]
//! ticket from [`Service::open_stream`] until its close is written.
//!
//! [`Service::shut_down`], run once on SIGTERM or SIGINT, then:
//!
//! 1. moves to [`Phase::ShuttingDown`], which refuses new work, stops the
//!    transport's accept loop ([`Service::stopping`]) and asks its open
//!    HTTP connections to close once their request is answered;
//! 2. cancels every live execution with the stop reason shutdown; each
//!    driver, which also watches the phase, records its query `interrupted`
//!    at once, without waiting for the engine's thread to end; the timeout
//!    of each pending approval, which watches the phase too, ends without
//!    settling it, so the approval stays pending; the owner of each live
//!    terminal, which watches the phase too, kills its process, reaps it,
//!    persists its final screen, records the terminal `interrupted` with the
//!    reason `daemon_shutdown` and the status it reaped, ends its output
//!    streams with [`OutputEnd::GoingAway`] and closes its PTY (see
//!    "Stopping and restarting" in [`terminals`]); and the driver of each
//!    Agent block's turn, which watches the phase too, kills its Claude Code
//!    process with its process group, reaps it and records the block
//!    `interrupted` with the reason `daemon_shutdown` (see "Stopping and
//!    restarting" in [`agents`]);
//! 3. waits, for at most [`SHUTDOWN_WORK_DEADLINE`], until no admitted work
//!    remains, the owners of the terminals and the drivers of the turns
//!    included;
//! 4. moves to [`Phase::GoingAway`]: each subscription sends every event
//!    committed up to then, the `interrupted` ones included, and ends with
//!    [`StreamEnd::GoingAway`], which the transport closes with the reason
//!    `going_away`, as it closes each terminal output stream;
//! 5. waits, for at most [`SHUTDOWN_STREAM_DEADLINE`], until every stream
//!    wrote its close.

pub mod agents;
pub mod approvals;
pub mod artifacts;
pub mod devices;
pub mod knowledge;
pub mod queries;
pub mod sources;
pub mod stream;
pub mod terminals;

use std::collections::{HashMap, HashSet};
use std::future::pending;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use noetaxis_protocol::{
    self as protocol, AttachResponse, CloseSessionResponse, CreateSessionRequest,
    CreateSessionResponse, CreateWorkspaceRequest, CreateWorkspaceResponse, DetachResponse,
    ErrorBody, ErrorCode, EventType, IdempotencyKey, ListSessionsResponse, ListWorkspacesResponse,
    NegotiateRequest, NegotiateResponse, RenameWorkspaceRequest, RenameWorkspaceResponse,
    SUPPORTED_VERSIONS, ShowWorkspaceResponse,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio::{task, time};

use crate::id::{SessionId, WorkspaceId};
use crate::store::{self, Committed, KeyedWrite, SessionState, Store, StoreError};

pub use approvals::Resumed;
pub use queries::{QueryHost, RETENTION};
pub use sources::{ITEM_PREFIX, PrepareError, SourceHost, Swept};
pub use stream::{
    DEFAULT_EVENT_RETENTION, EVENT_BUFFER, EVENT_BUFFER_VAR, EVENT_RETENTION_VAR,
    EXTERNAL_COMMIT_CHECK, Next, StreamEnd, SubscribeAnswer, Subscription,
};
pub use terminals::{
    DEFAULT_SCROLLBACK_BYTES as DEFAULT_TERMINAL_SCROLLBACK_BYTES, FollowAnswer, OutputEnd,
    OutputNext, OutputStream, SCROLLBACK_BYTES_VAR as TERMINAL_SCROLLBACK_BYTES_VAR,
};

/// The session operations of the protocol over one store.
#[derive(Debug)]
pub struct Service {
    store: Arc<Store>,
    advanced: Signals,
    presence: Arc<Presence>,
    event_buffer: NonZeroUsize,
    sources: SourceHost,
    queries: QueryHost,
    lifecycle: Lifecycle,
    revocations: devices::Revocations,
    settling: approvals::Settling,
    terminals: terminals::Terminals,
    agents: agents::Agents,
}

/// How long [`Service::shut_down`] waits for the admitted work, the drivers
/// of the live queries included, to end.
pub const SHUTDOWN_WORK_DEADLINE: Duration = Duration::from_secs(10);

/// How long [`Service::shut_down`] waits for the event streams to write
/// their close.
pub const SHUTDOWN_STREAM_DEADLINE: Duration = Duration::from_secs(5);

/// Where the service is in its life; see "Shutting down" in the module
/// documentation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Phase {
    /// It admits work.
    #[default]
    Serving,
    /// It admits no new work and stops the live queries.
    ShuttingDown,
    /// The work ended; the event streams send what is committed and close.
    GoingAway,
}

/// What [`Service::shut_down`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShutDown {
    /// How many live executions it cancelled.
    pub cancelled: usize,
    /// How many terminals were live when it began, each of which it stops.
    pub terminals: usize,
    /// How many Agent blocks ran a turn when it began, each of which it
    /// stops.
    pub agent_turns: usize,
    /// Whether every admitted work ended within [`SHUTDOWN_WORK_DEADLINE`].
    pub work_ended: bool,
    /// Whether every event stream wrote its close within
    /// [`SHUTDOWN_STREAM_DEADLINE`].
    pub streams_closed: bool,
}

/// The phase of the service and the work and streams it counts.
#[derive(Debug)]
struct Lifecycle {
    phase: watch::Sender<Phase>,
    work: watch::Sender<usize>,
    streams: watch::Sender<usize>,
}

impl Default for Lifecycle {
    fn default() -> Self {
        Self {
            phase: watch::Sender::new(Phase::Serving),
            work: watch::Sender::new(0),
            streams: watch::Sender::new(0),
        }
    }
}

impl Lifecycle {
    /// A ticket of admitted work, or `None` once the service stops serving.
    ///
    /// The phase is read while the work count is held, and
    /// [`Service::shut_down`] moves the phase before it reads the count, so
    /// either the work is refused or the shutdown waits for it.
    fn admit(&self) -> Option<Admitted> {
        let admitted = self.work.send_if_modified(|work| {
            if *self.phase.borrow() != Phase::Serving {
                return false;
            }
            *work = work.saturating_add(1);
            true
        });
        admitted.then(|| Admitted(self.work.clone()))
    }

    /// Resolves once the phase is `phase` or a later one.
    async fn reached(phase: &mut watch::Receiver<Phase>, reached: Phase) {
        if phase.wait_for(|current| *current >= reached).await.is_err() {
            // The service is gone, and its phase can no longer move.
            pending::<()>().await;
        }
    }

    /// Waits until `count` falls to zero, for at most `deadline`, and
    /// answers whether it did.
    async fn drained(count: &watch::Sender<usize>, deadline: Duration) -> bool {
        let mut watcher = count.subscribe();
        time::timeout(deadline, watcher.wait_for(|count| *count == 0))
            .await
            .is_ok_and(|waited| waited.is_ok())
    }
}

/// Admitted work: a mutating request being answered, or a query whose driver
/// has not recorded its terminal state yet.
///
/// [`Service::shut_down`] waits until every ticket is dropped.
#[derive(Debug)]
pub struct Admitted(watch::Sender<usize>);

impl Drop for Admitted {
    fn drop(&mut self) {
        self.0.send_modify(|work| *work = work.saturating_sub(1));
    }
}

/// An open event stream, until its close is written.
///
/// [`Service::shut_down`] waits until every ticket is dropped.
#[derive(Debug)]
pub struct Streaming(watch::Sender<usize>);

impl Drop for Streaming {
    fn drop(&mut self) {
        self.0
            .send_modify(|streams| *streams = streams.saturating_sub(1));
    }
}

/// The advanced signal of every workspace, shared by the service and the
/// drivers of its queries.
#[derive(Debug, Clone, Default)]
struct Signals(Arc<Mutex<HashMap<WorkspaceId, watch::Sender<u64>>>>);

impl Signals {
    /// Raises the signal of `workspace_id` to `seq`; see
    /// [`Service::advanced`].
    fn raise(&self, workspace_id: &WorkspaceId, seq: u64) {
        let mut signals = lock(&self.0);
        let signal = signals
            .entry(workspace_id.clone())
            .or_insert_with(|| watch::channel(0).0);
        raise(signal, seq);
    }

    /// A watcher of the signal of `workspace_id`; see
    /// [`Service::watch_advanced`].
    fn watch(&self, workspace_id: &WorkspaceId) -> watch::Receiver<u64> {
        lock(&self.0)
            .entry(workspace_id.clone())
            .or_insert_with(|| watch::channel(0).0)
            .subscribe()
    }
}

/// Which client connections are attached to which sessions.
#[derive(Debug, Default)]
struct Presence {
    next_connection: AtomicU64,
    attached: Mutex<HashMap<SessionId, HashSet<u64>>>,
}

impl Presence {
    /// Forgets every session the connection `connection` is attached to.
    fn release(&self, connection: u64) {
        lock(&self.attached).retain(|_, connections| {
            connections.remove(&connection);
            !connections.is_empty()
        });
    }
}

/// One client connection, as the transport accepted it.
///
/// Attaching marks the connection present on a session; dropping it, when
/// the connection ends, releases every session it is still attached to.
#[derive(Debug)]
pub struct ClientConnection {
    id: u64,
    presence: Arc<Presence>,
}

impl ClientConnection {
    fn attach(&self, session: &SessionId) {
        lock(&self.presence.attached)
            .entry(session.clone())
            .or_default()
            .insert(self.id);
    }

    fn detach(&self, session: &SessionId) {
        let mut attached = lock(&self.presence.attached);
        if let Some(connections) = attached.get_mut(session) {
            connections.remove(&self.id);
            if connections.is_empty() {
                attached.remove(session);
            }
        }
    }
}

impl Drop for ClientConnection {
    fn drop(&mut self) {
        self.presence.release(self.id);
    }
}

impl Service {
    /// The service over `store`, whose sources open, keep their secrets and
    /// record their graphs through `sources`, whose queries run and keep
    /// their artifacts through `queries`, whose subscriptions queue at most
    /// [`EVENT_BUFFER`] events, and whose terminals keep at most
    /// [`DEFAULT_TERMINAL_SCROLLBACK_BYTES`] of history each and persist
    /// their screens in the state directory of `sources`, and whose Agent
    /// blocks run the default executables of [`crate::agent`] in that state
    /// directory.
    pub fn new(store: Arc<Store>, sources: SourceHost, queries: QueryHost) -> Self {
        let terminals = terminals::Terminals::new(&sources.state_dir());
        let agents = agents::Agents::new(&sources.state_dir());
        Self {
            store,
            advanced: Signals::default(),
            presence: Arc::new(Presence::default()),
            event_buffer: EVENT_BUFFER,
            sources,
            queries,
            lifecycle: Lifecycle::default(),
            revocations: devices::Revocations::default(),
            settling: approvals::Settling::default(),
            terminals,
            agents,
        }
    }

    /// The service with subscriptions that queue at most `event_buffer`
    /// events; see "Slow subscribers" in [`stream`].
    pub fn with_event_buffer(mut self, event_buffer: NonZeroUsize) -> Self {
        self.event_buffer = event_buffer;
        self
    }

    /// A new client connection, with no session attached.
    pub fn connect(&self) -> ClientConnection {
        ClientConnection {
            id: self
                .presence
                .next_connection
                .fetch_add(1, Ordering::Relaxed),
            presence: Arc::clone(&self.presence),
        }
    }

    /// How many client connections are attached to the session `session`.
    pub fn attached_connections(&self, session: &SessionId) -> usize {
        lock(&self.presence.attached)
            .get(session)
            .map_or(0, HashSet::len)
    }

    /// Raises the advanced signal of the workspace `workspace_id` to `seq`,
    /// the sequence number of an event that has committed; a lower or equal
    /// number than the signal holds changes nothing.
    pub fn advanced(&self, workspace_id: &WorkspaceId, seq: u64) {
        self.advanced.raise(workspace_id, seq);
    }

    /// A watcher of the advanced signal of the workspace `workspace_id`: it
    /// sees a change whenever this process commits an event of the
    /// workspace, and its value is the highest such sequence number, 0 for
    /// none yet.
    pub fn watch_advanced(&self, workspace_id: &WorkspaceId) -> watch::Receiver<u64> {
        self.advanced.watch(workspace_id)
    }

    /// The phase the service is in.
    pub fn phase(&self) -> Phase {
        *self.lifecycle.phase.borrow()
    }

    /// A ticket for one piece of work, held while it runs, or the refusal
    /// [`ErrorCode::ShuttingDown`] once the service stops serving; see
    /// "Shutting down" in the module documentation.
    pub fn admit(&self) -> Result<Admitted, ErrorBody> {
        self.lifecycle.admit().ok_or_else(|| {
            ErrorBody::new(
                ErrorCode::ShuttingDown,
                "the daemon is stopping and accepts no new work",
            )
        })
    }

    /// A ticket for one event stream or terminal output stream, held until
    /// its close is written.
    pub fn open_stream(&self) -> Streaming {
        let streams = &self.lifecycle.streams;
        streams.send_modify(|count| *count = count.saturating_add(1));
        Streaming(streams.clone())
    }

    /// Resolves once the service stopped serving.
    pub async fn stopping(&self) {
        let mut phase = self.lifecycle.phase.subscribe();
        Lifecycle::reached(&mut phase, Phase::ShuttingDown).await;
    }

    /// Stops the service gracefully: refuses new work, records every live
    /// query, every live terminal and every Agent block whose turn runs
    /// `interrupted`, the terminal's and the turn's process killed and
    /// reaped, sends the event streams what is committed and closes them;
    /// see "Shutting down" in the module documentation.
    ///
    /// A second call finds the work already stopped and waits only for what
    /// is left.
    pub async fn shut_down(&self) -> ShutDown {
        self.lifecycle.phase.send_if_modified(|phase| {
            let moves = *phase < Phase::ShuttingDown;
            if moves {
                *phase = Phase::ShuttingDown;
            }
            moves
        });
        let cancelled = self.queries.stop_all();
        // The owner of each live terminal and the driver of each turn watch
        // the phase and stop them.
        let terminals = self.live_terminals();
        let agent_turns = self.live_agent_turns();
        let work_ended = Lifecycle::drained(&self.lifecycle.work, SHUTDOWN_WORK_DEADLINE).await;
        self.lifecycle.phase.send_replace(Phase::GoingAway);
        let streams_closed =
            Lifecycle::drained(&self.lifecycle.streams, SHUTDOWN_STREAM_DEADLINE).await;
        ShutDown {
            cancelled,
            terminals,
            agent_turns,
            work_ended,
            streams_closed,
        }
    }

    /// Chooses the protocol version for the client's offer, or refuses an
    /// offer that shares none with [`SUPPORTED_VERSIONS`].
    pub fn negotiate(&self, request: &NegotiateRequest) -> Result<NegotiateResponse, ErrorBody> {
        protocol::negotiate(&request.versions, SUPPORTED_VERSIONS)
            .map(|version| NegotiateResponse { version })
            .map_err(|refused| refused.to_error_body())
    }

    /// Every workspace, in the order they were created.
    pub async fn list_workspaces(&self) -> Result<ListWorkspacesResponse, ErrorBody> {
        self.blocking(|store| {
            let workspaces = store.workspaces().map_err(store_error)?;
            Ok(ListWorkspacesResponse {
                workspaces: workspaces.iter().map(workspace).collect(),
            })
        })
        .await
    }

    /// The workspace `workspace_id` with its sessions.
    pub async fn show_workspace(
        &self,
        workspace_id: &str,
    ) -> Result<ShowWorkspaceResponse, ErrorBody> {
        let id = parse_workspace_id(workspace_id)?;
        self.blocking(move |store| {
            let snapshot = store.snapshot(&id).map_err(store_error)?;
            Ok(ShowWorkspaceResponse {
                workspace: workspace(&snapshot.workspace),
                sessions: snapshot.sessions.iter().map(session).collect(),
            })
        })
        .await
    }

    /// Creates a workspace under the idempotency key `key`.
    pub async fn create_workspace(
        &self,
        key: &IdempotencyKey,
        request: CreateWorkspaceRequest,
    ) -> Result<CreateWorkspaceResponse, ErrorBody> {
        let fingerprint = fingerprint("create_workspace", json!({ "body": to_value(&request)? }));
        let key = key.as_str().to_owned();
        let written = self
            .blocking(move |store| {
                store
                    .create_workspace_keyed(&request.name, &key, &fingerprint, |committed| {
                        render(&CreateWorkspaceResponse {
                            workspace: workspace(&committed.record),
                            seq: event_seq(committed)?,
                        })
                    })
                    .map_err(store_error)
            })
            .await?;
        self.answer(&written)
    }

    /// Renames the workspace `workspace_id` under the idempotency key `key`.
    pub async fn rename_workspace(
        &self,
        workspace_id: &str,
        key: &IdempotencyKey,
        request: RenameWorkspaceRequest,
    ) -> Result<RenameWorkspaceResponse, ErrorBody> {
        let id = parse_workspace_id(workspace_id)?;
        let fingerprint = fingerprint(
            "rename_workspace",
            json!({ "workspace_id": id.as_str(), "body": to_value(&request)? }),
        );
        let key = key.as_str().to_owned();
        let written = self
            .blocking(move |store| {
                store
                    .rename_workspace_keyed(&id, &request.name, &key, &fingerprint, |committed| {
                        render(&RenameWorkspaceResponse {
                            workspace: workspace(&committed.record),
                            seq: committed.event.as_ref().map(|event| event.seq),
                        })
                    })
                    .map_err(store_error)
            })
            .await?;
        self.answer(&written)
    }

    /// Every session of the workspace `workspace_id`, open and closed.
    pub async fn list_sessions(
        &self,
        workspace_id: &str,
    ) -> Result<ListSessionsResponse, ErrorBody> {
        let id = parse_workspace_id(workspace_id)?;
        self.blocking(move |store| {
            let sessions = store.sessions(&id).map_err(store_error)?;
            Ok(ListSessionsResponse {
                sessions: sessions.iter().map(session).collect(),
            })
        })
        .await
    }

    /// Creates an open session in the workspace `workspace_id` under the
    /// idempotency key `key`.
    pub async fn create_session(
        &self,
        workspace_id: &str,
        key: &IdempotencyKey,
        request: CreateSessionRequest,
    ) -> Result<CreateSessionResponse, ErrorBody> {
        let id = parse_workspace_id(workspace_id)?;
        let fingerprint = fingerprint(
            "create_session",
            json!({ "workspace_id": id.as_str(), "body": to_value(&request)? }),
        );
        let key = key.as_str().to_owned();
        let written = self
            .blocking(move |store| {
                store
                    .create_session_keyed(&id, &key, &fingerprint, |committed| {
                        render(&CreateSessionResponse {
                            session: session(&committed.record),
                            seq: event_seq(committed)?,
                        })
                    })
                    .map_err(store_error)
            })
            .await?;
        self.answer(&written)
    }

    /// Closes the open session `session_id` under the idempotency key `key`.
    pub async fn close_session(
        &self,
        session_id: &str,
        key: &IdempotencyKey,
    ) -> Result<CloseSessionResponse, ErrorBody> {
        let id = parse_session_id(session_id)?;
        let fingerprint = fingerprint("close_session", json!({ "session_id": id.as_str() }));
        let key = key.as_str().to_owned();
        let written = self
            .blocking(move |store| {
                store
                    .close_session_keyed(&id, &key, &fingerprint, |committed| {
                        render(&CloseSessionResponse {
                            session: session(&committed.record),
                            seq: event_seq(committed)?,
                        })
                    })
                    .map_err(store_error)
            })
            .await?;
        self.answer(&written)
    }

    /// The snapshot of the workspace `workspace_id`, read in one store read
    /// transaction, with the sequence number it reflects.
    pub async fn snapshot(&self, workspace_id: &str) -> Result<protocol::Snapshot, ErrorBody> {
        let id = parse_workspace_id(workspace_id)?;
        self.blocking(move |store| {
            let snapshot = store.snapshot(&id).map_err(store_error)?;
            protocol_snapshot(&snapshot)
        })
        .await
    }

    /// Attaches `connection` to the open session `session_id` and answers
    /// the session with a snapshot of its workspace; nothing is written.
    pub async fn attach(
        &self,
        connection: &ClientConnection,
        session_id: &str,
    ) -> Result<AttachResponse, ErrorBody> {
        let id = parse_session_id(session_id)?;
        let snapshot = self
            .blocking(move |store| {
                let found = store.session(&id).map_err(store_error)?;
                store.snapshot(&found.workspace_id).map_err(store_error)
            })
            .await?;
        // The session as the snapshot holds it, so the two agree.
        let Some(attached) = snapshot
            .sessions
            .iter()
            .find(|candidate| candidate.id.as_str() == session_id)
        else {
            return Err(ErrorBody::new(
                ErrorCode::Internal,
                format!("session {session_id} is missing from the snapshot of its workspace"),
            ));
        };
        if attached.state == SessionState::Closed {
            return Err(ErrorBody::new(
                ErrorCode::SessionClosed,
                format!(
                    "session {} is closed and cannot be attached to",
                    attached.id
                ),
            ));
        }
        let response = AttachResponse {
            session: session(attached),
            snapshot: protocol_snapshot(&snapshot)?,
        };
        connection.attach(&attached.id);
        Ok(response)
    }

    /// Detaches `connection` from the session `session_id`, open or closed,
    /// and answers the session as it stands; nothing is written.
    pub async fn detach(
        &self,
        connection: &ClientConnection,
        session_id: &str,
    ) -> Result<DetachResponse, ErrorBody> {
        let id = parse_session_id(session_id)?;
        let found = self
            .blocking(move |store| store.session(&id).map_err(store_error))
            .await?;
        connection.detach(&found.id);
        Ok(DetachResponse {
            session: session(&found),
        })
    }

    /// Runs `work` on the store on a blocking thread.
    async fn blocking<T, F>(&self, work: F) -> Result<T, ErrorBody>
    where
        T: Send + 'static,
        F: FnOnce(&Store) -> Result<T, ErrorBody> + Send + 'static,
    {
        let store = Arc::clone(&self.store);
        task::spawn_blocking(move || work(&store))
            .await
            .map_err(|error| internal(format!("a store task failed: {error}")))?
    }

    /// Raises the advanced signal for a keyed write that committed an event,
    /// and answers with the response stored under its key.
    fn answer<T, R: DeserializeOwned>(&self, written: &KeyedWrite<T>) -> Result<R, ErrorBody> {
        if let KeyedWrite::Applied {
            committed: Committed {
                event: Some(event), ..
            },
            ..
        } = written
        {
            self.advanced(&event.workspace_id, event.seq);
        }
        parse_response(written.response())
    }
}

/// The response stored under an idempotency key, as `R`.
fn parse_response<R: DeserializeOwned>(response: &str) -> Result<R, ErrorBody> {
    serde_json::from_str(response)
        .map_err(|error| internal(format!("the stored response does not parse: {error}")))
}

/// The protocol form of a store event.
pub fn protocol_event(event: &store::Event) -> protocol::Event {
    protocol::Event {
        seq: event.seq,
        id: event.id.as_str().to_owned(),
        event_type: EventType::parse(event.kind.as_str()),
        subject_id: event.subject_id.clone(),
        payload: event.payload.clone(),
        recorded_at: event.recorded_at,
    }
}

/// The protocol form of a store snapshot, or [`ErrorCode::Internal`] when
/// the JSON the store keeps for an artifact is not of its shape.
pub fn protocol_snapshot(snapshot: &store::Snapshot) -> Result<protocol::Snapshot, ErrorBody> {
    let queries: HashMap<&str, &store::Query> = snapshot
        .queries
        .iter()
        .map(|query| (query.id.as_str(), query))
        .collect();
    let artifacts = snapshot
        .artifacts
        .iter()
        .map(|artifact| {
            let query = queries.get(artifact.query_id.as_str()).ok_or_else(|| {
                internal(format!(
                    "artifact {} names query {}, which is not in its workspace",
                    artifact.id, artifact.query_id
                ))
            })?;
            artifacts::protocol_artifact(artifact, query)
        })
        .collect::<Result<_, _>>()?;
    Ok(protocol::Snapshot {
        seq: snapshot.seq(),
        workspace: workspace(&snapshot.workspace),
        sessions: snapshot.sessions.iter().map(session).collect(),
        blocks: snapshot.blocks.iter().map(block).collect(),
        sources: snapshot
            .sources
            .iter()
            .map(sources::protocol_source)
            .collect(),
        queries: snapshot
            .queries
            .iter()
            .map(queries::protocol_query)
            .collect::<Result<_, _>>()?,
        artifacts,
    })
}

fn workspace(record: &store::Workspace) -> protocol::Workspace {
    protocol::Workspace {
        id: record.id.as_str().to_owned(),
        name: record.name.clone(),
        created_at: record.created_at,
        updated_at: record.updated_at,
        last_seq: record.last_seq,
    }
}

fn session(record: &store::Session) -> protocol::Session {
    protocol::Session {
        id: record.id.as_str().to_owned(),
        workspace_id: record.workspace_id.as_str().to_owned(),
        state: match record.state {
            SessionState::Open => protocol::SessionState::Open,
            SessionState::Closed => protocol::SessionState::Closed,
        },
        created_at: record.created_at,
        closed_at: record.closed_at,
    }
}

fn block(record: &store::Block) -> protocol::Block {
    protocol::Block {
        id: record.id.as_str().to_owned(),
        workspace_id: record.workspace_id.as_str().to_owned(),
        session_id: record.session_id.as_str().to_owned(),
        block_type: record.block_type().as_str().to_owned(),
        config: record.config.to_value(),
        lifecycle: record.lifecycle.as_str().to_owned(),
        version: record.version,
        created_at: record.created_at,
        updated_at: record.updated_at,
    }
}

/// The refusal for a store error: the protocol code that names it, or
/// [`ErrorCode::Internal`].
fn store_error(error: StoreError) -> ErrorBody {
    let code = match &error {
        StoreError::EmptyName => ErrorCode::InvalidRequest,
        StoreError::UnknownWorkspace { .. } => ErrorCode::UnknownWorkspace,
        StoreError::UnknownSession { .. } => ErrorCode::UnknownSession,
        StoreError::SessionClosed { .. } => ErrorCode::SessionClosed,
        StoreError::IdempotencyKeyReused { .. } => ErrorCode::IdempotencyKeyReused,
        StoreError::EmptySourceName => ErrorCode::InvalidRequest,
        StoreError::UnknownSource { .. } => ErrorCode::UnknownSource,
        StoreError::SourceNameTaken { .. } => ErrorCode::SourceNameTaken,
        StoreError::UnknownBlock { .. } => ErrorCode::UnknownBlock,
        StoreError::BlockNotSql { .. } | StoreError::SqlBlockWithoutSource => {
            ErrorCode::InvalidRequest
        }
        StoreError::UnknownQuery { .. } => ErrorCode::UnknownQuery,
        StoreError::UnknownArtifact { .. } => ErrorCode::UnknownArtifact,
        StoreError::QuotaExceeded { .. } => ErrorCode::QuotaExceeded,
        StoreError::InvalidQueryPolicy { .. } => ErrorCode::InvalidRequest,
        StoreError::InvalidApprovalPolicy { .. } => ErrorCode::InvalidRequest,
        StoreError::UnknownApproval { .. } => ErrorCode::UnknownApproval,
        StoreError::EmptyDeviceName => ErrorCode::InvalidRequest,
        StoreError::EnrollmentTokenInvalid => ErrorCode::EnrollmentTokenInvalid,
        StoreError::EnrollmentTokenUsed { .. } => ErrorCode::EnrollmentTokenUsed,
        StoreError::EnrollmentTokenExpired { .. } => ErrorCode::EnrollmentTokenExpired,
        StoreError::UnknownDevice { .. } => ErrorCode::UnknownDevice,
        StoreError::UnknownTerminal { .. } => ErrorCode::UnknownTerminal,
        StoreError::TerminalNotRunning { .. } => ErrorCode::TerminalNotRunning,
        StoreError::InvalidTerminal { .. } => ErrorCode::InvalidRequest,
        StoreError::UnknownAgent { .. } => ErrorCode::UnknownAgentBlock,
        StoreError::AgentBusy { .. } => ErrorCode::AgentBlockBusy,
        StoreError::AgentNotResumable { .. } => ErrorCode::AgentBlockNotResumable,
        StoreError::AgentNotRunning { .. } => ErrorCode::AgentBlockNotRunning,
        StoreError::InvalidAgent { .. } => ErrorCode::InvalidRequest,
        _ => ErrorCode::Internal,
    };
    ErrorBody::new(code, error.to_string())
}

fn internal(message: String) -> ErrorBody {
    ErrorBody::new(ErrorCode::Internal, message)
}

/// The workspace ID `text`; a text that is not one names no workspace.
fn parse_workspace_id(text: &str) -> Result<WorkspaceId, ErrorBody> {
    WorkspaceId::parse(text).map_err(|_| {
        ErrorBody::new(
            ErrorCode::UnknownWorkspace,
            format!("no workspace has the ID {text}"),
        )
    })
}

/// The session ID `text`; a text that is not one names no session.
fn parse_session_id(text: &str) -> Result<SessionId, ErrorBody> {
    SessionId::parse(text).map_err(|_| {
        ErrorBody::new(
            ErrorCode::UnknownSession,
            format!("no session has the ID {text}"),
        )
    })
}

/// The sequence number of the event a write that always records one
/// committed.
fn event_seq<T>(committed: &Committed<T>) -> Result<u64, String> {
    committed
        .event
        .as_ref()
        .map(|event| event.seq)
        .ok_or_else(|| "the write recorded no event".to_owned())
}

fn render<T: Serialize>(response: &T) -> Result<String, String> {
    serde_json::to_string(response).map_err(|error| error.to_string())
}

fn to_value<T: Serialize>(request: &T) -> Result<Value, ErrorBody> {
    serde_json::to_value(request)
        .map_err(|error| internal(format!("the request does not serialize: {error}")))
}

/// The fingerprint of the operation `operation` with `parameters`: the
/// canonical JSON text of both.
fn fingerprint(operation: &str, parameters: Value) -> String {
    canonical_json(&json!({ "operation": operation, "parameters": parameters }))
}

/// `value` as JSON text with the keys of every object sorted and no
/// whitespace, so equal values have one text.
fn canonical_json(value: &Value) -> String {
    let mut text = String::new();
    write_canonical(value, &mut text);
    text
}

fn write_canonical(value: &Value, text: &mut String) {
    match value {
        Value::Object(object) => {
            let mut entries: Vec<(&String, &Value)> = object.iter().collect();
            entries.sort_by(|left, right| left.0.cmp(right.0));
            text.push('{');
            for (index, (key, item)) in entries.into_iter().enumerate() {
                if index > 0 {
                    text.push(',');
                }
                text.push_str(&Value::String(key.clone()).to_string());
                text.push(':');
                write_canonical(item, text);
            }
            text.push('}');
        }
        Value::Array(items) => {
            text.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    text.push(',');
                }
                write_canonical(item, text);
            }
            text.push(']');
        }
        scalar => text.push_str(&scalar.to_string()),
    }
}

/// Raises `signal` to `seq`, waking its watchers, unless it already holds
/// `seq` or a higher number.
fn raise(signal: &watch::Sender<u64>, seq: u64) {
    signal.send_if_modified(|latest| {
        let rises = seq > *latest;
        if rises {
            *latest = seq;
        }
        rises
    });
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // The maps stay consistent at every step, so a thread that failed while
    // holding the lock left nothing half-changed.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_json_sorts_keys_at_every_depth_and_drops_whitespace() {
        let one: Value =
            serde_json::from_str(r#"{ "b": [ {"y": 1, "x": "two words"} ], "a": null }"#).unwrap();
        let two: Value =
            serde_json::from_str(r#"{"a":null,"b":[{"x":"two words","y":1}]}"#).unwrap();
        assert_eq!(canonical_json(&one), canonical_json(&two));
        assert_eq!(
            canonical_json(&one),
            r#"{"a":null,"b":[{"x":"two words","y":1}]}"#
        );
        assert_ne!(
            fingerprint("create_workspace", json!({"body": {"name": "a"}})),
            fingerprint("create_workspace", json!({"body": {"name": "b"}}))
        );
        assert_ne!(
            fingerprint("create_workspace", json!({"body": {"name": "a"}})),
            fingerprint("rename_workspace", json!({"body": {"name": "a"}}))
        );
    }

    #[test]
    fn store_errors_map_to_their_protocol_codes() {
        let workspace = WorkspaceId::mint().unwrap();
        let session = SessionId::mint().unwrap();
        for (error, code) in [
            (StoreError::EmptyName, ErrorCode::InvalidRequest),
            (
                StoreError::UnknownWorkspace { id: workspace },
                ErrorCode::UnknownWorkspace,
            ),
            (
                StoreError::UnknownSession {
                    id: session.clone(),
                },
                ErrorCode::UnknownSession,
            ),
            (
                StoreError::SessionClosed { id: session },
                ErrorCode::SessionClosed,
            ),
            (
                StoreError::IdempotencyKeyReused {
                    key: "k".to_owned(),
                },
                ErrorCode::IdempotencyKeyReused,
            ),
            (StoreError::EmptySourceName, ErrorCode::InvalidRequest),
            (
                StoreError::UnknownSource {
                    id: crate::id::SourceId::mint().unwrap(),
                },
                ErrorCode::UnknownSource,
            ),
            (
                StoreError::SourceNameTaken {
                    workspace: WorkspaceId::mint().unwrap(),
                    name: "ledger".to_owned(),
                },
                ErrorCode::SourceNameTaken,
            ),
            (
                StoreError::MintExhausted {
                    kind: crate::id::IdKind::Workspace,
                    attempts: 8,
                },
                ErrorCode::Internal,
            ),
            (
                StoreError::UnknownBlock {
                    id: crate::id::BlockId::mint().unwrap(),
                },
                ErrorCode::UnknownBlock,
            ),
            (
                StoreError::BlockNotSql {
                    id: crate::id::BlockId::mint().unwrap(),
                    block_type: store::BlockType::Table,
                },
                ErrorCode::InvalidRequest,
            ),
            (StoreError::SqlBlockWithoutSource, ErrorCode::InvalidRequest),
            (
                StoreError::UnknownQuery {
                    id: crate::id::QueryId::mint().unwrap(),
                },
                ErrorCode::UnknownQuery,
            ),
            (
                StoreError::UnknownArtifact {
                    id: crate::id::ArtifactId::mint().unwrap(),
                },
                ErrorCode::UnknownArtifact,
            ),
            (
                StoreError::QuotaExceeded {
                    workspace: WorkspaceId::mint().unwrap(),
                    quota: 10,
                    used: 8,
                    needed: 4,
                },
                ErrorCode::QuotaExceeded,
            ),
            (
                StoreError::IllegalTransition {
                    id: crate::id::QueryId::mint().unwrap(),
                    from: store::ExecutionState::Completed,
                    to: store::ExecutionState::Running,
                },
                ErrorCode::Internal,
            ),
            (StoreError::EmptyDeviceName, ErrorCode::InvalidRequest),
            (
                StoreError::EnrollmentTokenInvalid,
                ErrorCode::EnrollmentTokenInvalid,
            ),
            (
                StoreError::EnrollmentTokenUsed {
                    id: crate::id::EnrollmentTokenId::mint().unwrap(),
                },
                ErrorCode::EnrollmentTokenUsed,
            ),
            (
                StoreError::EnrollmentTokenExpired {
                    id: crate::id::EnrollmentTokenId::mint().unwrap(),
                    expires_at: 5,
                },
                ErrorCode::EnrollmentTokenExpired,
            ),
            (
                StoreError::UnknownDevice {
                    id: crate::id::DeviceId::mint().unwrap(),
                },
                ErrorCode::UnknownDevice,
            ),
            (
                StoreError::UnknownApproval {
                    id: crate::id::ApprovalId::mint().unwrap(),
                },
                ErrorCode::UnknownApproval,
            ),
            (
                StoreError::InvalidApprovalPolicy {
                    reason: "too long".to_owned(),
                },
                ErrorCode::InvalidRequest,
            ),
            (
                StoreError::TimeoutNeverApproves {
                    id: crate::id::ApprovalId::mint().unwrap(),
                },
                ErrorCode::Internal,
            ),
            (
                StoreError::UnknownTerminal {
                    id: crate::id::BlockId::mint().unwrap(),
                },
                ErrorCode::UnknownTerminal,
            ),
            (
                StoreError::TerminalNotRunning {
                    id: crate::id::BlockId::mint().unwrap(),
                    state: store::TerminalState::Exited,
                },
                ErrorCode::TerminalNotRunning,
            ),
            (
                StoreError::InvalidTerminal {
                    reason: "no command".to_owned(),
                },
                ErrorCode::InvalidRequest,
            ),
            (
                StoreError::UnknownAgent {
                    id: crate::id::BlockId::mint().unwrap(),
                },
                ErrorCode::UnknownAgentBlock,
            ),
            (
                StoreError::AgentBusy {
                    id: crate::id::BlockId::mint().unwrap(),
                },
                ErrorCode::AgentBlockBusy,
            ),
            (
                StoreError::AgentNotResumable {
                    id: crate::id::BlockId::mint().unwrap(),
                    state: store::AgentState::Idle,
                    has_session: true,
                },
                ErrorCode::AgentBlockNotResumable,
            ),
            (
                StoreError::AgentNotRunning {
                    id: crate::id::BlockId::mint().unwrap(),
                    state: store::AgentState::Failed,
                },
                ErrorCode::AgentBlockNotRunning,
            ),
            (
                StoreError::InvalidAgent {
                    reason: "too long".to_owned(),
                },
                ErrorCode::InvalidRequest,
            ),
        ] {
            assert_eq!(store_error(error).code, code);
        }
        assert_eq!(
            parse_workspace_id("ses_nope").unwrap_err().code,
            ErrorCode::UnknownWorkspace
        );
        assert_eq!(
            parse_session_id("ws_nope").unwrap_err().code,
            ErrorCode::UnknownSession
        );
        assert_eq!(
            sources::parse_source_id("ses_nope").unwrap_err().code,
            ErrorCode::UnknownSource
        );
    }

    #[test]
    fn the_advanced_signal_only_rises_and_wakes_its_watchers_when_it_does() {
        let (signal, mut watcher) = watch::channel(0);
        raise(&signal, 3);
        assert!(watcher.has_changed().unwrap());
        assert_eq!(*watcher.borrow_and_update(), 3);
        raise(&signal, 2);
        raise(&signal, 3);
        assert!(!watcher.has_changed().unwrap());
        raise(&signal, 4);
        assert!(watcher.has_changed().unwrap());
        assert_eq!(*watcher.borrow_and_update(), 4);
        drop(watcher);
        raise(&signal, 9);
        assert_eq!(*signal.borrow(), 9);
    }

    #[test]
    fn presence_is_released_by_detach_and_by_a_dropped_connection() {
        let presence = Arc::new(Presence::default());
        let connection = |id| ClientConnection {
            id,
            presence: Arc::clone(&presence),
        };
        let count = |session: &SessionId| {
            lock(&presence.attached)
                .get(session)
                .map_or(0, HashSet::len)
        };
        let session = SessionId::mint().unwrap();
        let first = connection(1);
        let second = connection(2);
        first.attach(&session);
        first.attach(&session);
        second.attach(&session);
        assert_eq!(count(&session), 2);
        first.detach(&session);
        assert_eq!(count(&session), 1);
        drop(second);
        assert_eq!(count(&session), 0);
        assert!(lock(&presence.attached).is_empty());
        first.attach(&session);
        drop(first);
        assert!(lock(&presence.attached).is_empty());
    }
}
