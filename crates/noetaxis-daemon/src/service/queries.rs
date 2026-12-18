//! The query operations of the service: creating SQL blocks, executing them,
//! showing and cancelling their queries, and the driver that runs each query
//! to one terminal state and keeps a completed result as an artifact.
//!
//! # Executing a block
//!
//! An execute request reads the SQL block and its source, then commits the
//! new query in the `queued` state with its `query.queued` event as a keyed
//! write, and answers it; a retry of the key answers the first response and
//! starts nothing.
//! Only a request that committed spawns the query's driver, a task of its
//! own that outlives the request.
//!
//! # The driver
//!
//! The driver resolves the block's source to the core configurations, as
//! discovery does, reading its credential through the secret backend on a
//! blocking thread, and submits the statement with the block's limits as
//! [`QueryOptions`] to the [`ExecutionHost`].
//! A source that cannot be resolved ends the query `failed` with
//! `source_unavailable` or `secret_unavailable`; a source that resolves into
//! the daemon's state directory is one that cannot, and no connector is
//! built for it (see "The state directory" in the sources module).
//!
//! The driver records `running` only once the host reports that the
//! statement was handed to the engine ([`Execution::executing`]): the
//! execution left its queue, the source opened and the connector's check
//! accepted the statement.
//! An execution that ends before that never ran its statement, and its query
//! goes from `queued` straight to its terminal state, with no `running`
//! state, no `query.running` event and no `started_at`: `failed` with
//! `source_unavailable` for a source that does not open, `read_only` for a
//! write or several statements, or `query_failed` for a statement the
//! connector cannot parse or prepare, or for routing; `cancelled` or
//! `interrupted` for a cancel or a shutdown, by the stop reason.
//! A refusal that only the engine makes while the statement executes, such
//! as PostgreSQL's read-only transaction refusing a write the client-side
//! check let through, still passes through `running`.
//!
//! Once `running` is recorded, the driver pulls the batches with
//! [`Execution::next_batch`] and writes each through an [`ArtifactWriter`]
//! on a blocking thread, so no connector call and no file write runs on an
//! async worker thread.
//! The end of the execution is recorded as one terminal state:
//!
//! - the whole result read: the file is finished (synced and renamed), then
//!   [`Store::complete_query`] records the query `completed` with its
//!   artifact and Table block, within the workspace quota;
//! - a cap of the writer reached: the driver stops reading, cancels the
//!   execution and completes the query the same way, with `truncated` true;
//! - the quota refused: the file is removed and the query ends `failed` with
//!   `quota_exceeded`, whose message names the quota;
//! - a core error: `failed` with `read_only`, `row_limit`,
//!   `statement_timeout`, `source_unavailable` for a source that does not
//!   open, or `query_failed` for anything else, and the partial file is
//!   removed;
//! - a cancel: `cancelled`, and the partial file is removed;
//! - a shutdown: `interrupted`, and the partial file is removed.
//!
//! The advanced signal of the workspace is raised after every commit, with
//! the sequence number of the last event the commit recorded.
//!
//! # Cancelling
//!
//! A cancel request commits `cancelled` first, as a keyed write, and then
//! sets the stop reason of the live execution and cancels it; a query that
//! already ended is answered as it stands and nothing changes.
//! The store's transition table settles every race: a driver whose
//! transition is refused because the query already ended stops, cancels its
//! execution and removes any file it wrote, so a query has exactly one
//! terminal state and a cancelled query keeps no artifact.
//!
//! # Agent queries
//!
//! An agent query request ([`Service::agent_query`]) is an SQL block and its
//! execution in one: it creates an SQL block and queues its query in one
//! keyed write, then runs the query with the same driver as an execute
//! request; there is no other execution path.
//! Every request of the operation is an agent request, whoever sends it, so
//! no flag of the request can leave it out of the attribution or the
//! policy.
//!
//! The request is checked as the creation of an SQL block is, and decided
//! by the query policy of its workspace ([`QueryPolicy::decide`]) before
//! anything is written; see the `policy` module for what it allows and the
//! limits it answers.
//! The policy is read from the store at each request, after the key was
//! looked up, so a change applies to the next request without a restart,
//! and a replayed request is answered as it was the first time, whatever
//! the policy says now; a workspace without a policy of its own runs under
//! the default policy.
//! A refusal, `policy_denied` for a source the policy does not allow,
//! writes nothing and stores no key.
//! [`Service::show_query_policy`] answers the policy in effect; no
//! operation of the protocol changes it.
//! The block takes the policy's statement timeout and no row limit, and
//! the driver writes the artifact within the policy's caps, so a long
//! result is kept up to the cap and completes with `truncated` true.
//! A write or a text of several statements ends `failed` with `read_only`
//! by the connector's check, as for every query, with no artifact and no
//! Table block.
//!
//! The daemon records who asked: an attribution, the JSON form of the
//! protocol's `Attribution`, with the principal the transport
//! authenticated (the local owner or the enrolled device), the workspace
//! and the session of the request, and the client label of the body marked
//! as reported by the client.
//! The store keeps it with the query, copies it to the artifact and puts it
//! in the payload of every event of the query; the fingerprint of the
//! request holds the principal, so a key one principal used is refused to
//! another as reused.
//!
//! A request made by the MCP server of an Agent block names the block as
//! its `agent_block_id`: the store checks, in the write that queues the
//! query, that it is an Agent block of the request's session, and refuses
//! it with `unknown_agent_block` otherwise, an Agent block of another
//! session told apart from no Agent block in no way; the query keeps the
//! block as its origin, and its artifact and the artifact's
//! `artifact.created` event name it as `origin_block_id`.
//! A request that names no block records none.
//!
//! [`QueryPolicy::decide`]: crate::policy::QueryPolicy::decide
//!
//! # Shutting down
//!
//! An execute request is admitted work ([`Service::admit`]): it is refused
//! with `shutting_down` once the service stops serving, and the driver it
//! starts holds the ticket until its query reached a terminal state, so the
//! shutdown waits for it.
//! When the service stops serving, [`QueryHost::stop_all`] sets the stop
//! reason of every live execution to shutdown and cancels it, and each
//! driver, which also watches the service's phase at every wait on its
//! execution, stops waiting at once and records its query `interrupted`:
//! the store transition does not wait for the engine's thread, which the
//! cancel interrupts on its own.
//! A driver that had not submitted its execution yet records `interrupted`
//! without submitting it.
//! A query whose result was already read in full is still completed.
//!
//! # Secrets
//!
//! No query record, event, artifact metadata or log line holds the
//! statement's credentials: a PostgreSQL source's password lives only in the
//! core configuration the driver hands to the host, the core never formats a
//! credential into an error, and the provenance of an artifact holds the
//! source's ID, name, kind and engine only.
//! The log names a query by its ID and state, never by its statement.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use noetaxis_core::{QueryOptions, Schema};
use noetaxis_protocol::{
    self as protocol, AGENT_ATTRIBUTION, AgentQueryRequest, AgentQueryResponse, ArtifactColumn,
    ArtifactExecution, ArtifactSource, Attribution, CancelQueryResponse, ClientLabel,
    CreateSqlBlockRequest, CreateSqlBlockResponse, ErrorBody, ErrorCode, ExecuteBlockResponse,
    IdempotencyKey, Principal, REPORTED_BY_CLIENT, ReportedClient, ShowQueryPolicyResponse,
    ShowQueryResponse,
};
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio::task;

use super::sources::{engine_of, parse_source_id, source_configs};
use super::{
    Admitted, Lifecycle, Phase, Service, Signals, block, event_seq, fingerprint, internal, lock,
    parse_session_id, render, store_error,
};
use crate::artifact::{
    ArtifactDir, ArtifactError, ArtifactWriter, Caps, FILE_CONTENT_TYPE, FinishedArtifact,
};
use crate::execution::{Execution, ExecutionCancel, ExecutionHost, QueryRequest};
use crate::id::{BlockId, QueryId};
use crate::secret::Resolver;
use crate::store::{
    self, BlockConfig, BlockLimits, Committed, ExecutionState as QueryState, KeyedWrite,
    NewAgentQuery, NewArtifact, QueryError, SqlBlock, Store, StoreError, TableColumn,
    engine_from_name, engine_name,
};

/// The retention policy of every artifact: it is kept until a delete
/// request.
pub const RETENTION: &str = "keep_until_deleted";

/// What the query operations need beside the store: the execution host, the
/// artifact directory, the caps of one artifact, the quota of a workspace and
/// the executions that are live.
#[derive(Debug)]
pub struct QueryHost {
    execution: ExecutionHost,
    pub(super) artifacts: ArtifactDir,
    caps: Caps,
    quota: u64,
    live: Arc<Mutex<HashMap<QueryId, Live>>>,
}

impl QueryHost {
    /// The host that runs queries on `execution`, writes their artifacts to
    /// `artifacts` within `caps`, and keeps the artifacts of one workspace
    /// within `workspace_quota` bytes.
    pub fn new(
        execution: ExecutionHost,
        artifacts: ArtifactDir,
        caps: Caps,
        workspace_quota: u64,
    ) -> Self {
        Self {
            execution,
            artifacts,
            caps,
            quota: workspace_quota,
            live: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Sets the stop reason of every live execution to shutdown and cancels
    /// it, and answers how many there were; see "Shutting down" in the
    /// module documentation.
    ///
    /// Cancelling makes no connector call, so it does not block.
    pub fn stop_all(&self) -> usize {
        let live: Vec<Live> = lock(&self.live).values().cloned().collect();
        for execution in &live {
            let _ = execution.stop.set(Stop::Shutdown);
            execution.cancel.cancel();
        }
        live.len()
    }
}

/// Why a live execution was stopped from outside its driver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// A cancel request, which already recorded `cancelled`.
    Cancelled,
    /// The shutdown of the daemon, which records `interrupted`.
    Shutdown,
}

/// A live execution: its cancel handle and the reason it was stopped, once
/// it was.
#[derive(Debug, Clone)]
struct Live {
    cancel: ExecutionCancel,
    stop: Arc<OnceLock<Stop>>,
}

/// Removes a live execution from the registry when its driver ends, on
/// every path.
struct Registered {
    live: Arc<Mutex<HashMap<QueryId, Live>>>,
    id: QueryId,
}

impl Drop for Registered {
    fn drop(&mut self) {
        lock(&self.live).remove(&self.id);
    }
}

/// How the execution of a query ended, as its driver saw it.
enum End {
    /// The result, whole or cut by a cap, is a finished file to record.
    Finished {
        artifact: FinishedArtifact,
        started_at: i64,
        finished_at: i64,
    },
    /// It failed with this error.
    Failed(QueryError),
    /// It was stopped for this reason.
    Stopped(Stop),
    /// The query was ended by someone else, or could not be recorded: there
    /// is nothing more to record.
    Settled,
}

/// What the driver of one query needs, owned so it outlives the request.
struct Driver {
    store: Arc<Store>,
    signals: Signals,
    secrets: Resolver,
    /// The state directory, into which no source may resolve.
    state_dir: PathBuf,
    execution: ExecutionHost,
    artifacts: ArtifactDir,
    caps: Caps,
    quota: u64,
    live: Arc<Mutex<HashMap<QueryId, Live>>>,
    /// The phase of the service, watched at every wait on the execution.
    phase: watch::Receiver<Phase>,
    /// The ticket of the query's work, dropped once the driver ends.
    _admitted: Admitted,
}

impl Service {
    /// Creates an SQL block in the open session `session_id` under the
    /// idempotency key `key`.
    pub async fn create_sql_block(
        &self,
        session_id: &str,
        key: &IdempotencyKey,
        request: CreateSqlBlockRequest,
    ) -> Result<CreateSqlBlockResponse, ErrorBody> {
        let session = parse_session_id(session_id)?;
        let fingerprint = fingerprint(
            "create_sql_block",
            json!({ "session_id": session.as_str(), "body": super::to_value(&request)? }),
        );
        let key = key.as_str().to_owned();
        let CreateSqlBlockRequest {
            statement,
            source_id,
            route,
            max_rows,
            statement_timeout_ms,
        } = request;
        check_statement(&statement)?;
        if max_rows == Some(0) {
            return Err(invalid("the row limit of an SQL block must be at least 1"));
        }
        if statement_timeout_ms == Some(0) {
            return Err(invalid(
                "the statement timeout of an SQL block must be at least 1 ms",
            ));
        }
        let route = route
            .map(|name| {
                engine_from_name(&name).ok_or_else(|| {
                    invalid("the route of an SQL block is one of sqlite, duckdb and postgres")
                })
            })
            .transpose()?;
        let source = parse_source_id(&source_id)?;
        let written = self
            .blocking(move |store| {
                if let Some(response) = store
                    .keyed_response(&key, &fingerprint)
                    .map_err(store_error)?
                {
                    return Ok(KeyedWrite::Replayed { response });
                }
                // A source of another workspace is refused by the write as
                // unknown, before its kind is told.
                let workspace_id = store.session(&session).map_err(store_error)?.workspace_id;
                let registered = store.source(&source).map_err(store_error)?;
                if let Some(route) = route
                    && registered.workspace_id == workspace_id
                    && route != engine_of(registered.kind)
                {
                    return Err(invalid(format!(
                        "source {} is a {} source, which runs on {}, not on {}",
                        registered.name,
                        registered.kind,
                        engine_name(engine_of(registered.kind)),
                        engine_name(route)
                    )));
                }
                let sql = SqlBlock {
                    statement,
                    source_id: Some(source),
                    route,
                    limits: BlockLimits {
                        max_rows,
                        max_batch_rows: None,
                        statement_timeout_ms,
                    },
                };
                store
                    .create_block_keyed(&session, sql, &key, &fingerprint, |committed| {
                        render(&CreateSqlBlockResponse {
                            block: block(&committed.record),
                            seq: event_seq(committed)?,
                        })
                    })
                    .map_err(store_error)
            })
            .await?;
        self.answer(&written)
    }

    /// Executes the SQL block `block_id` under the idempotency key `key`:
    /// commits a new query in the `queued` state, answers it, and runs it in
    /// a driver of its own; see the module documentation.
    pub async fn execute_block(
        &self,
        block_id: &str,
        key: &IdempotencyKey,
    ) -> Result<ExecuteBlockResponse, ErrorBody> {
        let id = parse_block_id(block_id)?;
        // Taken before anything is written, so a query committed here has a
        // driver the shutdown waits for.
        let admitted = self.admit()?;
        let fingerprint = fingerprint("execute_block", json!({ "block_id": id.as_str() }));
        let key = key.as_str().to_owned();
        let written = self
            .blocking(move |store| {
                if let Some(response) = store
                    .keyed_response(&key, &fingerprint)
                    .map_err(store_error)?
                {
                    return Ok((KeyedWrite::Replayed { response }, None));
                }
                let found = store.block(&id).map_err(store_error)?;
                let BlockConfig::Sql(sql) = &found.config else {
                    return Err(store_error(StoreError::BlockNotSql {
                        id: found.id.clone(),
                        block_type: found.block_type(),
                    }));
                };
                let source_id = sql
                    .source_id
                    .as_ref()
                    .ok_or_else(|| store_error(StoreError::SqlBlockWithoutSource))?;
                let source = store.source(source_id).map_err(store_error)?;
                let route = sql.route.unwrap_or_else(|| engine_of(source.kind));
                let limits = sql.limits;
                let written = store
                    .start_query_keyed(&id, Some(route), &key, &fingerprint, |committed| {
                        render(&ExecuteBlockResponse {
                            query: protocol_query(&committed.record)
                                .map_err(|refusal| refusal.message)?,
                            seq: event_seq(committed)?,
                        })
                    })
                    .map_err(store_error)?;
                Ok((written, Some((source, limits))))
            })
            .await?;
        let (written, started) = written;
        if let (
            KeyedWrite::Applied {
                committed: Committed { record, .. },
                ..
            },
            Some((source, limits)),
        ) = (&written, started)
        {
            self.drive(record.clone(), source, limits, self.queries.caps, admitted);
        }
        self.answer(&written)
    }

    /// Runs the agent query `request` of `principal` in the open session
    /// `session_id` under the idempotency key `key`: decides it by the query
    /// policy, commits its SQL block and its query, attributed, in the
    /// `queued` state, answers both, and runs the query in a driver of its
    /// own; see "Agent queries" in the module documentation.
    pub async fn agent_query(
        &self,
        session_id: &str,
        key: &IdempotencyKey,
        request: AgentQueryRequest,
        principal: Principal,
    ) -> Result<AgentQueryResponse, ErrorBody> {
        let session = parse_session_id(session_id)?;
        let fingerprint = fingerprint(
            "agent_query",
            json!({
                "session_id": session.as_str(),
                "principal": super::to_value(&principal)?,
                "body": super::to_value(&request)?,
            }),
        );
        let key = key.as_str().to_owned();
        let AgentQueryRequest {
            statement,
            source_id,
            client,
            agent_block_id,
        } = request;
        check_statement(&statement)?;
        let origin_block_id = agent_block_id.as_deref().map(parse_origin).transpose()?;
        let client = client
            .map(|label| reported_client(label, "an agent query"))
            .transpose()?;
        let source = parse_source_id(&source_id)?;
        // Taken before anything is written, so a query committed here has a
        // driver the shutdown waits for.
        let admitted = self.admit()?;
        let daemon_caps = self.queries.caps;
        let written = self
            .blocking(move |store| {
                if let Some(response) = store
                    .keyed_response(&key, &fingerprint)
                    .map_err(store_error)?
                {
                    return Ok((KeyedWrite::Replayed { response }, None));
                }
                let workspace_id = store.session(&session).map_err(store_error)?.workspace_id;
                let registered = store.source(&source).map_err(store_error)?;
                let policy = store
                    .query_policy(&workspace_id)
                    .map_err(store_error)?
                    .unwrap_or_default();
                let allowed = policy
                    .decide(&workspace_id, &registered, daemon_caps)
                    .inspect_err(|refusal| {
                        if refusal.code == ErrorCode::PolicyDenied {
                            tracing::info!(
                                workspace_id = %workspace_id,
                                source_id = %registered.id,
                                "agent query denied by the query policy"
                            );
                        }
                    })?;
                let attribution = super::to_value(&Attribution {
                    kind: AGENT_ATTRIBUTION.to_owned(),
                    principal,
                    workspace_id: workspace_id.as_str().to_owned(),
                    session_id: session.as_str().to_owned(),
                    client,
                })?;
                let limits = BlockLimits {
                    max_rows: None,
                    max_batch_rows: None,
                    statement_timeout_ms: Some(allowed.statement_timeout_ms),
                };
                let sql = SqlBlock {
                    statement,
                    source_id: Some(source),
                    route: None,
                    limits,
                };
                let route = engine_of(registered.kind);
                let written = store
                    .queue_agent_query_keyed(
                        &session,
                        NewAgentQuery {
                            sql,
                            route: Some(route),
                            attribution,
                            origin_block_id,
                        },
                        &key,
                        &fingerprint,
                        |committed| {
                            render(&AgentQueryResponse {
                                block: block(&committed.record.block),
                                query: protocol_query(&committed.record.query)
                                    .map_err(|refusal| refusal.message)?,
                                seq: event_seq(committed)?,
                            })
                        },
                    )
                    .map_err(store_error)?;
                Ok((written, Some((registered, limits, allowed.caps))))
            })
            .await?;
        let (written, started) = written;
        if let (KeyedWrite::Applied { committed, .. }, Some((source, limits, caps))) =
            (&written, started)
        {
            self.drive(
                committed.record.query.clone(),
                source,
                limits,
                caps,
                admitted,
            );
        }
        self.answer(&written)
    }

    /// The query policy the agent queries of the workspace `workspace_id`
    /// run under: the one set for it, or the default policy; see "Agent
    /// queries" in the module documentation.
    pub async fn show_query_policy(
        &self,
        workspace_id: &str,
    ) -> Result<ShowQueryPolicyResponse, ErrorBody> {
        let id = super::parse_workspace_id(workspace_id)?;
        self.blocking(move |store| {
            let stored = store.query_policy(&id).map_err(store_error)?;
            let is_default = stored.is_none();
            Ok(ShowQueryPolicyResponse {
                workspace_id: id.as_str().to_owned(),
                policy: stored.unwrap_or_default().to_protocol(),
                is_default,
            })
        })
        .await
    }

    /// Runs `query` of a block with `limits` on `source` in a driver of its
    /// own, which writes its artifact within `caps` and holds `admitted`
    /// until the query reached a terminal state.
    fn drive(
        &self,
        query: store::Query,
        source: store::Source,
        limits: BlockLimits,
        caps: Caps,
        admitted: Admitted,
    ) {
        let driver = Driver {
            store: Arc::clone(&self.store),
            signals: self.advanced.clone(),
            secrets: self.sources.secrets(),
            state_dir: self.sources.state_dir(),
            execution: self.queries.execution.clone(),
            artifacts: self.queries.artifacts.clone(),
            caps,
            quota: self.queries.quota,
            live: Arc::clone(&self.queries.live),
            phase: self.lifecycle.phase.subscribe(),
            _admitted: admitted,
        };
        tracing::info!(
            query_id = %query.id,
            workspace_id = %query.workspace_id,
            block_id = %query.block_id,
            agent = query.attribution.is_some(),
            "query queued"
        );
        tokio::spawn(driver.run(query, source, limits));
    }

    /// The query `query_id` as it stands.
    pub async fn show_query(&self, query_id: &str) -> Result<ShowQueryResponse, ErrorBody> {
        let id = parse_query_id(query_id)?;
        self.blocking(move |store| {
            let query = store.query(&id).map_err(store_error)?;
            Ok(ShowQueryResponse {
                query: protocol_query(&query)?,
            })
        })
        .await
    }

    /// Cancels the query `query_id` under the idempotency key `key`; see
    /// "Cancelling" in the module documentation.
    pub async fn cancel_query(
        &self,
        query_id: &str,
        key: &IdempotencyKey,
    ) -> Result<CancelQueryResponse, ErrorBody> {
        let id = parse_query_id(query_id)?;
        let fingerprint = fingerprint("cancel_query", json!({ "query_id": id.as_str() }));
        let key = key.as_str().to_owned();
        let cancelling = id.clone();
        let written = self
            .blocking(move |store| {
                store
                    .cancel_query_keyed(&cancelling, &key, &fingerprint, |committed| {
                        render(&CancelQueryResponse {
                            query: protocol_query(&committed.record)
                                .map_err(|refusal| refusal.message)?,
                            seq: committed.event.as_ref().map(|event| event.seq),
                        })
                    })
                    .map_err(store_error)
            })
            .await?;
        if let KeyedWrite::Applied {
            committed:
                Committed {
                    record,
                    event: Some(_),
                    ..
                },
            ..
        } = &written
        {
            let live = lock(&self.queries.live).get(&id).cloned();
            if let Some(live) = live {
                let _ = live.stop.set(Stop::Cancelled);
                live.cancel.cancel();
            }
            tracing::info!(
                query_id = %record.id,
                workspace_id = %record.workspace_id,
                state = record.state.as_str(),
                "query cancelled"
            );
        }
        self.answer(&written)
    }
}

impl Driver {
    /// Runs the query `query` of a block with `limits` on `source` to one
    /// terminal state; see "The driver" in the module documentation.
    async fn run(self, query: store::Query, source: store::Source, limits: BlockLimits) {
        let id = query.id.clone();
        let provenance = provenance(&query, &source);
        let (secrets, state_dir) = (self.secrets.clone(), self.state_dir.clone());
        let resolved = off_thread(move || source_configs(&secrets, &state_dir, &source)).await;
        let configs = match resolved {
            Ok(configs) => configs,
            Err(refusal) => {
                self.settle(&query, QueryState::Failed, Some(query_error_of(refusal)))
                    .await;
                return;
            }
        };
        if *self.phase.borrow() != Phase::Serving {
            self.settle(&query, QueryState::Interrupted, None).await;
            return;
        }
        let request = QueryRequest::new(configs, query.statement.clone())
            .with_options(options(&query, &limits));
        let execution = self.execution.submit(request);
        let stop = Arc::new(OnceLock::new());
        lock(&self.live).insert(
            id.clone(),
            Live {
                cancel: execution.cancel_handle(),
                stop: Arc::clone(&stop),
            },
        );
        let registered = Registered {
            live: Arc::clone(&self.live),
            id,
        };
        let end = self.execute(&query, execution, &stop).await;
        drop(registered);
        match end {
            End::Finished {
                artifact,
                started_at,
                finished_at,
            } => {
                let new = new_artifact(
                    &query,
                    artifact,
                    provenance,
                    self.caps,
                    started_at,
                    finished_at,
                );
                self.complete(&query, new).await;
            }
            End::Failed(error) => self.settle(&query, QueryState::Failed, Some(error)).await,
            End::Stopped(Stop::Cancelled) => {
                self.settle(&query, QueryState::Cancelled, None).await;
            }
            End::Stopped(Stop::Shutdown) => {
                self.settle(&query, QueryState::Interrupted, None).await;
            }
            End::Settled => {}
        }
    }

    /// Follows `execution` to its end, recording `running` once its
    /// statement was handed to the engine, and writes its result to an
    /// artifact file; an execution that ended before that ends the query
    /// from `queued`.
    ///
    /// Every wait on the execution ends at once, with [`Stop::Shutdown`],
    /// when the service stops serving.
    /// The execution is dropped, which cancels it if it still runs, when
    /// this returns.
    async fn execute(
        &self,
        query: &store::Query,
        mut execution: Execution,
        stop: &OnceLock<Stop>,
    ) -> End {
        let mut phase = self.phase.clone();
        let reached = tokio::select! {
            biased;
            () = shutting_down(&mut phase) => return End::Stopped(Stop::Shutdown),
            reached = execution.executing() => reached,
        };
        if !execution.executed() {
            // A terminal state, reached before the statement ran.
            return match reached.error() {
                Some(error) => ended_by(&error, stop),
                None => End::Failed(internal_error(
                    "the execution ended without running its statement",
                )),
            };
        }
        let Some(running) = self.transition(query, QueryState::Running, None).await else {
            return End::Settled;
        };
        let started_at = running.started_at.unwrap_or(running.updated_at);
        let schema = tokio::select! {
            biased;
            () = shutting_down(&mut phase) => return End::Stopped(Stop::Shutdown),
            schema = execution.schema() => schema,
        };
        let schema = match schema {
            Ok(schema) => schema,
            Err(error) => return ended_by(&error, stop),
        };
        let artifacts = self.artifacts.clone();
        let (query_id, caps) = (query.id.as_str().to_owned(), self.caps);
        let created = off_thread(move || {
            artifacts
                .create(&query_id, &schema, caps)
                .map_err(|error| artifact_error(&error))
        })
        .await;
        let mut writer = match created {
            Ok(writer) => writer,
            Err(refusal) => return End::Failed(query_error_of(refusal)),
        };
        loop {
            let next = tokio::select! {
                biased;
                () = shutting_down(&mut phase) => {
                    discard(writer).await;
                    return End::Stopped(Stop::Shutdown);
                }
                next = execution.next_batch() => next,
            };
            match next {
                Some(Ok(batch)) => {
                    let written = task::spawn_blocking(move || {
                        let more = writer.write(&batch);
                        (writer, more)
                    })
                    .await;
                    let Ok((back, more)) = written else {
                        // The writer was dropped on its thread, which
                        // removed its temporary file.
                        return End::Failed(internal_error("an artifact writer task failed"));
                    };
                    writer = back;
                    match more {
                        Ok(true) => {}
                        Ok(false) => {
                            // A cap cut the result: no more rows are read.
                            execution.cancel();
                            break;
                        }
                        Err(error) => {
                            discard(writer).await;
                            return End::Failed(query_error_of(artifact_error(&error)));
                        }
                    }
                }
                Some(Err(error)) => {
                    discard(writer).await;
                    return ended_by(&error, stop);
                }
                None => break,
            }
        }
        let finished =
            off_thread(move || writer.finish().map_err(|error| artifact_error(&error))).await;
        match finished {
            Ok(artifact) => End::Finished {
                artifact,
                started_at,
                finished_at: unix_millis(),
            },
            Err(refusal) => End::Failed(query_error_of(refusal)),
        }
    }

    /// Records the completion of `query` with the artifact `new`, whose file
    /// is finished, or removes the file when the store refuses it.
    async fn complete(&self, query: &store::Query, new: NewArtifact) {
        let relative_path = new.relative_path.clone();
        let (store, id, quota) = (Arc::clone(&self.store), query.id.clone(), self.quota);
        let completed = task::spawn_blocking(move || store.complete_query(&id, new, Some(quota)))
            .await
            .map_err(|error| internal(format!("a store task failed: {error}")));
        match completed {
            Ok(Ok(committed)) => {
                if let Some(event) = &committed.event {
                    self.signals.raise(&event.workspace_id, event.seq);
                }
                tracing::info!(
                    query_id = %query.id,
                    workspace_id = %query.workspace_id,
                    artifact_id = %committed.record.artifact.id,
                    rows = committed.record.artifact.row_count,
                    bytes = committed.record.artifact.byte_size,
                    truncated = committed.record.artifact.truncated,
                    state = QueryState::Completed.as_str(),
                    "query ended"
                );
            }
            Ok(Err(StoreError::QuotaExceeded {
                workspace,
                quota,
                used,
                needed,
            })) => {
                self.remove(&relative_path).await;
                let error = QueryError {
                    code: ErrorCode::QuotaExceeded.as_str().to_owned(),
                    message: format!(
                        "the artifact of {needed} bytes would take workspace {workspace} past \
                         its artifact quota of {quota} bytes, of which {used} bytes are used"
                    ),
                };
                self.settle(query, QueryState::Failed, Some(error)).await;
            }
            Ok(Err(StoreError::IllegalTransition { .. })) => {
                // The query was ended meanwhile, by a cancel.
                self.remove(&relative_path).await;
            }
            Ok(Err(error)) => {
                self.remove(&relative_path).await;
                let error = internal_error(&format!("the artifact cannot be recorded: {error}"));
                self.settle(query, QueryState::Failed, Some(error)).await;
            }
            Err(refusal) => {
                self.remove(&relative_path).await;
                self.settle(query, QueryState::Failed, Some(query_error_of(refusal)))
                    .await;
            }
        }
    }

    /// Moves `query` to the terminal state `to` with `error`, and logs it.
    async fn settle(&self, query: &store::Query, to: QueryState, error: Option<QueryError>) {
        let code = error.as_ref().map(|error| error.code.clone());
        if self.transition(query, to, error).await.is_some() {
            tracing::info!(
                query_id = %query.id,
                workspace_id = %query.workspace_id,
                state = to.as_str(),
                code = code.as_deref().unwrap_or(""),
                "query ended"
            );
        }
    }

    /// Moves `query` to `to` and raises the advanced signal, answering the
    /// query as it was recorded, or `None` when the store refused the move,
    /// because the query already ended, or failed.
    async fn transition(
        &self,
        query: &store::Query,
        to: QueryState,
        error: Option<QueryError>,
    ) -> Option<store::Query> {
        let (store, id) = (Arc::clone(&self.store), query.id.clone());
        let moved = task::spawn_blocking(move || store.transition_query(&id, to, error)).await;
        match moved {
            Ok(Ok(committed)) => {
                if let Some(event) = &committed.event {
                    self.signals.raise(&event.workspace_id, event.seq);
                }
                Some(committed.record)
            }
            Ok(Err(StoreError::IllegalTransition { .. })) => None,
            Ok(Err(error)) => {
                tracing::warn!(
                    query_id = %query.id,
                    state = to.as_str(),
                    error = %error,
                    "a query transition was not recorded"
                );
                None
            }
            Err(error) => {
                tracing::warn!(
                    query_id = %query.id,
                    state = to.as_str(),
                    error = %error,
                    "a query transition task failed"
                );
                None
            }
        }
    }

    /// Removes the finished artifact file at `relative_path`, which no
    /// record points at; a failure leaves a file the next start sweeps.
    async fn remove(&self, relative_path: &str) {
        let (artifacts, relative_path) = (self.artifacts.clone(), relative_path.to_owned());
        let removed = off_thread(move || {
            artifacts
                .remove(&relative_path)
                .map_err(|error| artifact_error(&error))
        })
        .await;
        if let Err(refusal) = removed {
            tracing::warn!(error = %refusal.message, "an unrecorded artifact file was not removed");
        }
    }
}

/// Resolves once the service watched by `phase` stopped serving.
async fn shutting_down(phase: &mut watch::Receiver<Phase>) {
    Lifecycle::reached(phase, Phase::ShuttingDown).await;
}

/// Abandons `writer` and removes its temporary file, on a blocking thread.
async fn discard(writer: ArtifactWriter) {
    let removed = off_thread(move || writer.abort().map_err(|error| artifact_error(&error))).await;
    if let Err(refusal) = removed {
        tracing::warn!(error = %refusal.message, "a partial artifact file was not removed");
    }
}

/// How an execution that ended with `error` ends its query.
fn ended_by(error: &noetaxis_core::Error, stop: &OnceLock<Stop>) -> End {
    match error {
        noetaxis_core::Error::Cancelled => {
            End::Stopped(stop.get().copied().unwrap_or(Stop::Cancelled))
        }
        error => End::Failed(core_error(error)),
    }
}

/// The recorded error of a query that failed with the core error `error`.
fn core_error(error: &noetaxis_core::Error) -> QueryError {
    let code = match error {
        noetaxis_core::Error::ReadOnly { .. } => ErrorCode::ReadOnly,
        noetaxis_core::Error::RowLimit { .. } => ErrorCode::RowLimit,
        noetaxis_core::Error::Timeout { .. } => ErrorCode::StatementTimeout,
        noetaxis_core::Error::Connection { .. } => ErrorCode::SourceUnavailable,
        _ => ErrorCode::QueryFailed,
    };
    QueryError {
        code: code.as_str().to_owned(),
        message: error.to_string(),
    }
}

/// The recorded error of a refusal.
fn query_error_of(refusal: ErrorBody) -> QueryError {
    QueryError {
        code: refusal.code.as_str().to_owned(),
        message: refusal.message,
    }
}

fn internal_error(message: &str) -> QueryError {
    query_error_of(internal(message.to_owned()))
}

fn artifact_error(error: &ArtifactError) -> ErrorBody {
    internal(format!("the artifact file failed: {error}"))
}

/// The options of `query`, whose block has `limits`: its batch size, its
/// row limit and its statement timeout.
fn options(query: &store::Query, limits: &BlockLimits) -> QueryOptions {
    let count = |value: u64| NonZeroUsize::new(usize::try_from(value).unwrap_or(usize::MAX));
    let mut options = limits
        .max_batch_rows
        .and_then(count)
        .map_or_else(QueryOptions::default, QueryOptions::with_max_batch_rows);
    if let Some(max_rows) = query.max_rows.and_then(count) {
        options = options.max_rows(max_rows);
    }
    if let Some(timeout) = query.statement_timeout_ms {
        options = options.statement_timeout(Duration::from_millis(timeout));
    }
    options
}

/// The artifact to record for `query` from the finished file `artifact`,
/// with its `provenance`.
fn new_artifact(
    query: &store::Query,
    artifact: FinishedArtifact,
    provenance: Value,
    caps: Caps,
    started_at: i64,
    finished_at: i64,
) -> NewArtifact {
    let FinishedArtifact {
        relative_path,
        byte_size,
        batch_rows,
        truncated,
        schema,
        ..
    } = artifact;
    let execution = ArtifactExecution {
        started_at,
        finished_at,
        duration_ms: u64::try_from(finished_at.saturating_sub(started_at)).unwrap_or(0),
        max_rows: query.max_rows,
        statement_timeout_ms: query.statement_timeout_ms,
        row_cap: caps.max_rows,
        byte_cap: caps.max_bytes,
    };
    NewArtifact {
        content_type: FILE_CONTENT_TYPE.to_owned(),
        relative_path,
        schema: schema_value(&schema),
        columns: schema
            .fields()
            .iter()
            .map(|field| TableColumn {
                name: field.name().clone(),
                data_type: field.data_type().to_string(),
            })
            .collect(),
        byte_size,
        batch_rows,
        truncated,
        retention: RETENTION.to_owned(),
        provenance,
        execution: serde_json::to_value(execution).unwrap_or(Value::Null),
    }
}

/// `schema` as the artifact's JSON schema, one [`ArtifactColumn`] per field.
fn schema_value(schema: &Schema) -> Value {
    let columns: Vec<ArtifactColumn> = schema
        .fields()
        .iter()
        .map(|field| ArtifactColumn {
            name: field.name().clone(),
            data_type: field.data_type().to_string(),
            nullable: field.is_nullable(),
        })
        .collect();
    serde_json::to_value(columns).unwrap_or(Value::Null)
}

/// The protocol form of a store query, or [`ErrorCode::Internal`] when the
/// attribution the store keeps for it is not of its shape.
pub(super) fn protocol_query(record: &store::Query) -> Result<protocol::Query, ErrorBody> {
    let attribution = record
        .attribution
        .as_ref()
        .map(|value| protocol_attribution(&format!("query {}", record.id), value))
        .transpose()?;
    Ok(protocol::Query {
        id: record.id.as_str().to_owned(),
        workspace_id: record.workspace_id.as_str().to_owned(),
        session_id: record.session_id.as_str().to_owned(),
        block_id: record.block_id.as_str().to_owned(),
        source_id: record
            .source_id
            .as_ref()
            .map(|id| id.as_str().to_owned())
            .unwrap_or_default(),
        statement: record.statement.clone(),
        state: protocol::ExecutionState::parse(record.state.as_str()),
        engine: record.route.map(|engine| engine_name(engine).to_owned()),
        max_rows: record.max_rows,
        statement_timeout_ms: record.statement_timeout_ms,
        error: record
            .error
            .as_ref()
            .map(|error| ErrorBody::new(ErrorCode::parse(&error.code), error.message.clone())),
        artifact_id: record.artifact_id.as_ref().map(|id| id.as_str().to_owned()),
        table_block_id: record
            .table_block_id
            .as_ref()
            .map(|id| id.as_str().to_owned()),
        created_at: record.created_at,
        started_at: record.started_at,
        finished_at: record.finished_at,
        updated_at: record.updated_at,
        attribution,
    })
}

/// The protocol form of the attribution `value` the store keeps for `what`,
/// or [`ErrorCode::Internal`] when it is not of its shape.
pub(super) fn protocol_attribution(what: &str, value: &Value) -> Result<Attribution, ErrorBody> {
    serde_json::from_value(value.clone()).map_err(|error| {
        internal(format!(
            "the attribution of {what} is not of its shape: {error}"
        ))
    })
}

/// Refuses an empty statement, of an SQL block or of an agent query.
fn check_statement(statement: &str) -> Result<(), ErrorBody> {
    if statement.trim().is_empty() {
        return Err(invalid("the statement of an SQL block cannot be empty"));
    }
    Ok(())
}

/// The client label `label` of an agent request, `what` (such as `an agent
/// query`), as its attribution keeps it, marked as reported by the client,
/// or the refusal of a label that is too long, has an empty name or holds a
/// control character ([`ClientLabel::is_valid`]).
pub(super) fn reported_client(label: ClientLabel, what: &str) -> Result<ReportedClient, ErrorBody> {
    if !label.is_valid() {
        return Err(invalid(format!(
            "the client label of {what} is a name of 1 to {max} bytes and a version of at most \
             {max} bytes, without control characters",
            max = ClientLabel::MAX_LEN
        )));
    }
    Ok(ReportedClient {
        name: label.name,
        version: label.version,
        reported_by: REPORTED_BY_CLIENT.to_owned(),
    })
}

/// The provenance of an artifact of `query` read from `source`: its ID,
/// name, kind and engine, never its location or credential.
fn provenance(query: &store::Query, source: &store::Source) -> Value {
    serde_json::to_value(ArtifactSource {
        source_id: source.id.as_str().to_owned(),
        name: source.name.clone(),
        kind: source.kind.as_str().to_owned(),
        engine: query.route.map_or("", engine_name).to_owned(),
    })
    .unwrap_or(Value::Null)
}

/// The block ID `text`; a text that is not one names no block.
fn parse_block_id(text: &str) -> Result<BlockId, ErrorBody> {
    BlockId::parse(text).map_err(|_| {
        ErrorBody::new(
            ErrorCode::UnknownBlock,
            format!("no block has the ID {text}"),
        )
    })
}

/// The query ID `text`; a text that is not one names no query.
fn parse_query_id(text: &str) -> Result<QueryId, ErrorBody> {
    QueryId::parse(text).map_err(|_| {
        ErrorBody::new(
            ErrorCode::UnknownQuery,
            format!("no query has the ID {text}"),
        )
    })
}

fn invalid(message: impl Into<String>) -> ErrorBody {
    ErrorBody::new(ErrorCode::InvalidRequest, message)
}

fn unix_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

/// Runs `work` on a blocking thread.
async fn off_thread<T, F>(work: F) -> Result<T, ErrorBody>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, ErrorBody> + Send + 'static,
{
    task::spawn_blocking(work)
        .await
        .map_err(|error| internal(format!("a query task failed: {error}")))?
}

/// The Agent block `text` an agent query names as its origin; a text that
/// is not a block ID names no Agent block.
fn parse_origin(text: &str) -> Result<BlockId, ErrorBody> {
    BlockId::parse(text).map_err(|_| {
        ErrorBody::new(
            ErrorCode::UnknownAgentBlock,
            format!("no Agent block has the ID {text}"),
        )
    })
}

#[cfg(test)]
mod tests {
    use noetaxis_core::Engine;

    use super::*;
    use crate::id::SessionId;

    #[test]
    fn core_errors_map_to_the_codes_of_a_failed_query() {
        use noetaxis_core::Error;
        for (error, code) in [
            (
                Error::ReadOnly {
                    message: "a write".to_owned(),
                },
                ErrorCode::ReadOnly,
            ),
            (Error::RowLimit { max_rows: 3 }, ErrorCode::RowLimit),
            (
                Error::Timeout {
                    timeout: Duration::from_millis(5),
                },
                ErrorCode::StatementTimeout,
            ),
            (
                Error::Connection {
                    target: "db:5432/shop".to_owned(),
                    message: "refused".to_owned(),
                    source: None,
                },
                ErrorCode::SourceUnavailable,
            ),
            (
                Error::Query {
                    message: "no such table".to_owned(),
                    source: None,
                },
                ErrorCode::QueryFailed,
            ),
            (
                Error::Routing {
                    message: "two engines".to_owned(),
                },
                ErrorCode::QueryFailed,
            ),
        ] {
            let recorded = core_error(&error);
            assert_eq!(recorded.code, code.as_str());
            assert_eq!(recorded.message, error.to_string());
        }
    }

    #[test]
    fn a_cancel_ends_by_its_stop_reason_and_any_other_error_fails() {
        let stop = OnceLock::new();
        assert!(matches!(
            ended_by(&noetaxis_core::Error::Cancelled, &stop),
            End::Stopped(Stop::Cancelled)
        ));
        stop.set(Stop::Cancelled).unwrap();
        assert!(matches!(
            ended_by(&noetaxis_core::Error::Cancelled, &stop),
            End::Stopped(Stop::Cancelled)
        ));
        let End::Failed(error) = ended_by(&noetaxis_core::Error::RowLimit { max_rows: 1 }, &stop)
        else {
            panic!("a row limit fails the query");
        };
        assert_eq!(error.code, "row_limit");
        let shutdown = OnceLock::new();
        shutdown.set(Stop::Shutdown).unwrap();
        assert!(matches!(
            ended_by(&noetaxis_core::Error::Cancelled, &shutdown),
            End::Stopped(Stop::Shutdown)
        ));
    }

    #[test]
    fn the_options_of_a_query_are_its_block_limits() {
        let query = store::Query {
            id: QueryId::mint().unwrap(),
            workspace_id: crate::id::WorkspaceId::mint().unwrap(),
            session_id: SessionId::mint().unwrap(),
            block_id: BlockId::mint().unwrap(),
            source_id: None,
            statement: "SELECT 1".to_owned(),
            route: Some(Engine::Sqlite),
            max_rows: Some(10),
            statement_timeout_ms: Some(250),
            state: QueryState::Queued,
            error: None,
            artifact_id: None,
            table_block_id: None,
            created_at: 1,
            started_at: None,
            finished_at: None,
            updated_at: 1,
            attribution: None,
            origin_block_id: None,
        };
        let limits = BlockLimits {
            max_rows: Some(10),
            max_batch_rows: Some(100),
            statement_timeout_ms: Some(250),
        };
        let bounded = options(&query, &limits);
        assert_eq!(bounded.max_batch_rows.get(), 100);
        assert_eq!(bounded.max_rows.map(NonZeroUsize::get), Some(10));
        assert_eq!(bounded.statement_timeout, Some(Duration::from_millis(250)));
        let unbounded = store::Query {
            max_rows: None,
            statement_timeout_ms: None,
            ..query
        };
        assert_eq!(
            options(&unbounded, &BlockLimits::default()),
            QueryOptions::default()
        );
    }

    #[test]
    fn engine_names_round_trip() {
        for engine in [Engine::Sqlite, Engine::DuckDb, Engine::Postgres] {
            assert_eq!(engine_from_name(engine_name(engine)), Some(engine));
        }
        assert_eq!(engine_from_name("oracle"), None);
    }
}
