//! The store's writes and reads of SQL blocks, queries and artifacts.
//!
//! # Execution states
//!
//! A query is recorded [`ExecutionState::Queued`] and then moves only as
//! this table allows ([`ExecutionState::can_move_to`]):
//!
//! | From          | Allowed next states                         |
//! |---------------|---------------------------------------------|
//! | (new)         | `queued`                                    |
//! | `queued`      | `running`, `failed`, `cancelled`, `interrupted` |
//! | `running`     | `completed`, `failed`, `cancelled`, `interrupted` |
//! | `completed`   | none                                        |
//! | `failed`      | none                                        |
//! | `cancelled`   | none                                        |
//! | `interrupted` | none                                        |
//!
//! Every other pair, staying in a state included, is illegal: the write
//! fails with [`StoreError::IllegalTransition`] and changes nothing, so when
//! two causes race to end a query (a completion and a cancel, say) exactly
//! one terminal state is recorded.
//!
//! Each move is one `BEGIN IMMEDIATE` transaction that updates the query and
//! records one event of the query (`query.queued`, `query.running`,
//! `query.failed`, `query.cancelled` or `query.interrupted`).
//!
//! # The block follows its most recent query
//!
//! An SQL block's lifecycle is the state of its most recently created query,
//! the latest by `created_at` and then by insertion order, the order in which
//! the store lists queries.
//! A move of that query, queueing a new one included, moves the block in the
//! same transaction to the lifecycle state of the same name, with its version
//! advanced by one.
//! A move of an older query of the block leaves the block as it is, its
//! lifecycle and its version: an older query that is cancelled, fails,
//! completes or is interrupted after a newer one was queued never overwrites
//! the newer one's state, so a block whose latest query waits behind an older
//! one stays `queued`, and one whose latest query completed stays
//! `completed`.
//! Every query event's payload carries `block_lifecycle` and
//! `block_version`, the block's lifecycle and version after the transaction,
//! moved or not; the block's change has no event of its own.
//!
//! # Completions and artifacts
//!
//! Completing a query ([`Store::complete_query`]) is the one write with three
//! state changes, each with its event, in one transaction and with
//! consecutive sequence numbers: the query completes (`query.completed`)
//! and keeps the IDs of its artifact and Table block, also after the
//! artifact is deleted, its artifact is recorded (`artifact.created`) and a
//! Table block that shows the artifact is created in the session of the SQL
//! block (`block.created`).
//! It checks the workspace's artifact quota inside the same transaction, so
//! two completions cannot both pass a check that only one of them fits.
//!
//! Deleting an artifact ([`Store::delete_artifact_keyed`]) removes its row
//! and marks its Table block's artifact as no longer available, advancing
//! the block's version, with one `artifact.deleted` event; the caller
//! unlinks the file after the commit, so a record never points at a missing
//! file.
//!
//! # Agent queries
//!
//! Queueing an agent query ([`Store::queue_agent_query_keyed`]) creates its
//! SQL block and queues its query in one keyed transaction, with the two
//! events `block.created` and `query.queued`, so a retry of the key creates
//! neither again.
//! The query keeps the attribution it was queued with, a JSON object the
//! caller builds, and its artifact gets a copy of it when the query
//! completes.
//! Every event of such a query carries the attribution in its payload as
//! `attribution`: the SQL block's `block.created`, each `query.*` event, the
//! `artifact.created` and the Table block's `block.created`.
//! No event of any other query has the field.
//!
//! An agent query that an Agent block's MCP server made names that block
//! ([`NewAgentQuery::origin_block_id`]): it must be an Agent block of the
//! query's session, or the write is refused with
//! [`StoreError::UnknownAgent`] and records nothing.
//! The query keeps it as its `origin_block_id`, its artifact copies it, and
//! the artifact's `artifact.created` event carries it as `origin_block_id`;
//! no event of an artifact without one has the field.
//!
//! No payload holds a result row, a statement or a credential: only IDs,
//! states, counts, an error code, the attribution, whose client label is
//! the one text a client chose, and the ID of an origin Agent block.

use std::fmt;
use std::path::Path;

use noetaxis_core::Engine;
use rusqlite::{Connection, Row, params};
use serde_json::{Value, json};

use super::agents::require_agent;
use super::records::{engine_from_name, engine_name};
use super::{
    AgentQuery, Artifact, Block, BlockConfig, BlockLifecycle, Committed, Event, EventKind,
    ExecutionState, KeyedWrite, NewAgentQuery, NewArtifact, Query, QueryCompletion, QueryError,
    SqlBlock, Store, StoreError, TableBlock, advance_block, at, attributed, corrupt, insert_block,
    mint, query_rows, record_block_created, record_event, require_block, require_open_session,
    require_session, require_source, require_workspace, stored_count, stored_id, stored_name,
    unix_millis,
};
use crate::id::{ArtifactId, BlockId, IdKind, QueryId, SessionId, SourceId, WorkspaceId};

impl Store {
    /// Creates the SQL block `sql` in the open session `session_id`, in its
    /// workspace, as a keyed write under `key` for the request
    /// `fingerprint`, storing the response `render` makes of what it
    /// committed, and records its [`EventKind::BlockCreated`] event.
    ///
    /// The block must name a source registered in the session's workspace;
    /// it starts [`BlockLifecycle::Draft`] at version 1.
    /// See "Keyed writes" in the store's documentation.
    pub fn create_block_keyed<E: fmt::Display>(
        &self,
        session_id: &SessionId,
        sql: SqlBlock,
        key: &str,
        fingerprint: &str,
        render: impl FnOnce(&Committed<Block>) -> Result<String, E>,
    ) -> Result<KeyedWrite<Block>, StoreError> {
        self.write_keyed(
            key,
            fingerprint,
            |transaction, path| {
                let workspace_id = require_session(transaction, path, session_id)?.workspace_id;
                require_open_session(transaction, path, &workspace_id, session_id)?;
                let source_id = sql
                    .source_id
                    .as_ref()
                    .ok_or(StoreError::SqlBlockWithoutSource)?;
                require_workspace_source(transaction, path, &workspace_id, source_id)?;
                let block = insert_block(
                    transaction,
                    path,
                    &workspace_id,
                    session_id,
                    BlockConfig::Sql(sql),
                    BlockLifecycle::Draft,
                    unix_millis(),
                )?;
                let event = record_block_created(transaction, path, &block, None)?;
                Ok(Committed::one(block, event))
            },
            |block| &block.workspace_id,
            render,
        )
    }

    /// Queues a query of the SQL block `block_id`, as a keyed write under
    /// `key` for the request `fingerprint`, storing the response `render`
    /// makes of what it committed.
    ///
    /// The query copies the block's statement, source and limits, and
    /// records `route`, the engine it is to run on when that is known.
    /// It is inserted [`ExecutionState::Queued`]; the block moves to
    /// [`BlockLifecycle::Queued`] with its version advanced, and one
    /// [`EventKind::QueryQueued`] event is recorded.
    /// A block that is not an SQL block is refused with
    /// [`StoreError::BlockNotSql`], and one whose source is no longer
    /// registered in its workspace with [`StoreError::UnknownSource`].
    pub fn start_query_keyed<E: fmt::Display>(
        &self,
        block_id: &BlockId,
        route: Option<Engine>,
        key: &str,
        fingerprint: &str,
        render: impl FnOnce(&Committed<Query>) -> Result<String, E>,
    ) -> Result<KeyedWrite<Query>, StoreError> {
        self.write_keyed(
            key,
            fingerprint,
            |transaction, path| insert_query(transaction, path, block_id, route, None, None),
            |query| &query.workspace_id,
            render,
        )
    }

    /// Creates the SQL block of `new` in the open session `session_id` and
    /// queues its query with the route and the attribution of `new`, in one
    /// keyed write under `key` for the request `fingerprint`, storing the
    /// response `render` makes of what it committed; see "Agent queries" in
    /// the module documentation.
    ///
    /// The block must name a source registered in the session's workspace,
    /// and an origin Agent block must be an Agent block of the session.
    /// It records two events, the block's [`EventKind::BlockCreated`] and
    /// the query's [`EventKind::QueryQueued`], each with the attribution;
    /// the committed block is the block after the query was queued, in
    /// [`BlockLifecycle::Queued`] at version 2.
    pub fn queue_agent_query_keyed<E: fmt::Display>(
        &self,
        session_id: &SessionId,
        new: NewAgentQuery,
        key: &str,
        fingerprint: &str,
        render: impl FnOnce(&Committed<AgentQuery>) -> Result<String, E>,
    ) -> Result<KeyedWrite<AgentQuery>, StoreError> {
        let NewAgentQuery {
            sql,
            route,
            attribution,
            origin_block_id,
        } = new;
        self.write_keyed(
            key,
            fingerprint,
            |transaction, path| {
                let workspace_id = require_session(transaction, path, session_id)?.workspace_id;
                require_open_session(transaction, path, &workspace_id, session_id)?;
                let source_id = sql
                    .source_id
                    .as_ref()
                    .ok_or(StoreError::SqlBlockWithoutSource)?;
                require_workspace_source(transaction, path, &workspace_id, source_id)?;
                if let Some(origin) = &origin_block_id {
                    let agent = require_agent(transaction, path, origin)?;
                    if agent.session_id != *session_id {
                        // An Agent block of another session is not told
                        // apart from an unknown one.
                        return Err(StoreError::UnknownAgent { id: origin.clone() });
                    }
                }
                let created = insert_block(
                    transaction,
                    path,
                    &workspace_id,
                    session_id,
                    BlockConfig::Sql(sql),
                    BlockLifecycle::Draft,
                    unix_millis(),
                )?;
                let block_created =
                    record_block_created(transaction, path, &created, Some(&attribution))?;
                let queued = insert_query(
                    transaction,
                    path,
                    &created.id,
                    route,
                    Some(attribution),
                    origin_block_id,
                )?;
                let block = require_block(transaction, path, &created.id)?;
                let mut events = vec![block_created];
                events.extend(queued.events);
                Ok(Committed::many(
                    AgentQuery {
                        block,
                        query: queued.record,
                    },
                    events,
                ))
            },
            |agent_query| &agent_query.query.workspace_id,
            render,
        )
    }

    /// Moves the query `id` to `to`, recording `error` with it when given,
    /// moves its SQL block to the lifecycle state of the same name with its
    /// version advanced when the query is the block's most recent one, and
    /// records the query's one event; see "The block follows its most recent
    /// query" in the module documentation.
    ///
    /// It serves [`ExecutionState::Running`], [`ExecutionState::Failed`],
    /// [`ExecutionState::Cancelled`] and [`ExecutionState::Interrupted`]; a
    /// move the transition table does not allow, and a move to
    /// [`ExecutionState::Completed`], which needs an artifact and goes
    /// through [`Store::complete_query`], fail with
    /// [`StoreError::IllegalTransition`] and change nothing.
    pub fn transition_query(
        &self,
        id: &QueryId,
        to: ExecutionState,
        error: Option<QueryError>,
    ) -> Result<Committed<Query>, StoreError> {
        self.write(|transaction, path| move_query(transaction, path, id, to, error))
    }

    /// Completes the running query `id` with `artifact`, whose file is
    /// already in place, and creates the Table block that shows it, in one
    /// transaction that records three events: [`EventKind::QueryCompleted`],
    /// [`EventKind::ArtifactCreated`] and [`EventKind::BlockCreated`].
    ///
    /// With a `quota`, in bytes, the bytes of the workspace's recorded
    /// artifacts plus the new one's must not exceed it, or the write fails
    /// with [`StoreError::QuotaExceeded`] and changes nothing.
    /// A query that is not running fails with
    /// [`StoreError::IllegalTransition`] and changes nothing.
    pub fn complete_query(
        &self,
        id: &QueryId,
        artifact: NewArtifact,
        quota: Option<u64>,
    ) -> Result<Committed<QueryCompletion>, StoreError> {
        self.write(|transaction, path| insert_completion(transaction, path, id, artifact, quota))
    }

    /// Cancels the query `id`, as a keyed write under `key` for the request
    /// `fingerprint`, storing the response `render` makes of what it
    /// committed.
    ///
    /// A queued or running query moves to [`ExecutionState::Cancelled`] as
    /// [`Store::transition_query`] moves it, with one event.
    /// A query in a terminal state is left as it is: the key is stored with
    /// the response rendered from the unchanged record, and no event is
    /// recorded.
    pub fn cancel_query_keyed<E: fmt::Display>(
        &self,
        id: &QueryId,
        key: &str,
        fingerprint: &str,
        render: impl FnOnce(&Committed<Query>) -> Result<String, E>,
    ) -> Result<KeyedWrite<Query>, StoreError> {
        self.write_keyed(
            key,
            fingerprint,
            |transaction, path| {
                let query = require_query(transaction, path, id)?;
                if query.state.is_terminal() {
                    return Ok(Committed::unchanged(query));
                }
                move_query(transaction, path, id, ExecutionState::Cancelled, None)
            },
            |query| &query.workspace_id,
            render,
        )
    }

    /// Deletes the artifact `id`, as a keyed write under `key` for the
    /// request `fingerprint`, storing the response `render` makes of what it
    /// committed; the committed record is the artifact as it was.
    ///
    /// Its row is deleted, its Table block's configuration marks the
    /// artifact as no longer available with the block's version advanced,
    /// and one [`EventKind::ArtifactDeleted`] event is recorded.
    /// The caller removes the file at the record's `relative_path` after the
    /// commit; its ID stays in the ledger and is never minted again.
    pub fn delete_artifact_keyed<E: fmt::Display>(
        &self,
        id: &ArtifactId,
        key: &str,
        fingerprint: &str,
        render: impl FnOnce(&Committed<Artifact>) -> Result<String, E>,
    ) -> Result<KeyedWrite<Artifact>, StoreError> {
        self.write_keyed(
            key,
            fingerprint,
            |transaction, path| delete_artifact(transaction, path, id),
            |artifact| &artifact.workspace_id,
            render,
        )
    }

    /// Moves every queued or running query to
    /// [`ExecutionState::Interrupted`], each in its own transaction with its
    /// one event, and returns what each move committed, in the order the
    /// queries were queued.
    ///
    /// Each move follows the rule of [`Store::transition_query`], so an SQL
    /// block ends `interrupted` only when its most recent query was
    /// unfinished, and keeps the state of a most recent query that had
    /// already ended.
    /// A query that reached a terminal state meanwhile is left as it is.
    /// Nothing is run again.
    pub fn interrupt_unfinished(&self) -> Result<Vec<Committed<Query>>, StoreError> {
        let unfinished = self.read(|connection, path| {
            query_rows(
                connection,
                path,
                "read the unfinished queries",
                "SELECT id FROM queries WHERE execution_state IN (?1, ?2) \
                 ORDER BY created_at, rowid",
                params![
                    ExecutionState::Queued.as_str(),
                    ExecutionState::Running.as_str()
                ],
                |row| row.get::<_, String>(0),
                |path, id| stored_id::<QueryId>(path, &id),
            )
        })?;
        let mut interrupted = Vec::with_capacity(unfinished.len());
        for id in unfinished {
            match self.transition_query(&id, ExecutionState::Interrupted, None) {
                Ok(committed) => interrupted.push(committed),
                Err(StoreError::IllegalTransition { .. }) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(interrupted)
    }

    /// The query `id`.
    pub fn query(&self, id: &QueryId) -> Result<Query, StoreError> {
        self.read(|connection, path| require_query(connection, path, id))
    }

    /// The artifact `id`; a deleted artifact is unknown.
    pub fn artifact(&self, id: &ArtifactId) -> Result<Artifact, StoreError> {
        self.read(|connection, path| require_artifact(connection, path, id))
    }

    /// Every artifact of every workspace, in the order they were recorded.
    pub fn artifacts(&self) -> Result<Vec<Artifact>, StoreError> {
        self.read(|connection, path| list_artifacts(connection, path, None))
    }

    /// The bytes the recorded artifacts of the workspace `workspace_id`
    /// take, the measure of its artifact quota.
    pub fn workspace_artifact_bytes(&self, workspace_id: &WorkspaceId) -> Result<u64, StoreError> {
        self.read(|connection, path| {
            require_workspace(connection, path, workspace_id)?;
            workspace_bytes(connection, path, workspace_id)
        })
    }
}

/// Inserts a queued query of the SQL block `block_id` with `attribution`
/// and the Agent block `origin_block_id` it came from, which becomes the block's most recent query, moves the block to
/// [`BlockLifecycle::Queued`] and inserts the [`EventKind::QueryQueued`]
/// event.
fn insert_query(
    transaction: &Connection,
    path: &Path,
    block_id: &BlockId,
    route: Option<Engine>,
    attribution: Option<Value>,
    origin_block_id: Option<BlockId>,
) -> Result<Committed<Query>, StoreError> {
    let block = require_block(transaction, path, block_id)?;
    let BlockConfig::Sql(sql) = &block.config else {
        return Err(StoreError::BlockNotSql {
            id: block.id.clone(),
            block_type: block.block_type(),
        });
    };
    if let Some(source_id) = &sql.source_id {
        require_workspace_source(transaction, path, &block.workspace_id, source_id)?;
    }
    let now = unix_millis();
    let id: QueryId = mint(transaction, path, IdKind::Query, now)?;
    let query = Query {
        id,
        workspace_id: block.workspace_id.clone(),
        session_id: block.session_id.clone(),
        block_id: block.id.clone(),
        source_id: sql.source_id.clone(),
        statement: sql.statement.clone(),
        route,
        max_rows: sql.limits.max_rows,
        statement_timeout_ms: sql.limits.statement_timeout_ms,
        state: ExecutionState::Queued,
        error: None,
        artifact_id: None,
        table_block_id: None,
        created_at: now,
        started_at: None,
        finished_at: None,
        updated_at: now,
        attribution,
        origin_block_id,
    };
    transaction
        .execute(
            &format!(
                "INSERT INTO queries ({QUERY_COLUMNS}) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, NULL, NULL, ?11, NULL, \
                 NULL, ?11, ?12, ?13)"
            ),
            params![
                query.id.as_str(),
                query.workspace_id.as_str(),
                query.session_id.as_str(),
                query.block_id.as_str(),
                query.source_id.as_ref().map(SourceId::as_str),
                query.statement,
                query.route.map(engine_name),
                query.max_rows.map(to_stored),
                query.statement_timeout_ms.map(to_stored),
                query.state.as_str(),
                now,
                query.attribution.as_ref().map(Value::to_string),
                query.origin_block_id.as_ref().map(BlockId::as_str)
            ],
        )
        .map_err(at(path, "insert the query"))?;
    let (block_version, block_lifecycle) = move_block(transaction, path, &query, now)?;
    let event = record_event(
        transaction,
        path,
        &query.workspace_id,
        EventKind::QueryQueued,
        query.id.as_str(),
        attributed(
            json!({
                "block_id": query.block_id.as_str(),
                "session_id": query.session_id.as_str(),
                "state": query.state.as_str(),
                "block_lifecycle": block_lifecycle.as_str(),
                "block_version": block_version,
            }),
            query.attribution.as_ref(),
        ),
        now,
    )?;
    Ok(Committed::one(query, event))
}

/// Moves the query `id` to `to` with `error`, and its SQL block with it
/// when it is the block's most recent query, and inserts the query's event;
/// see "Execution states" and "The block follows its most recent query" in
/// the module documentation.
fn move_query(
    transaction: &Connection,
    path: &Path,
    id: &QueryId,
    to: ExecutionState,
    error: Option<QueryError>,
) -> Result<Committed<Query>, StoreError> {
    let mut query = require_query(transaction, path, id)?;
    let from = query.state;
    if to == ExecutionState::Completed || !from.can_move_to(to) {
        return Err(StoreError::IllegalTransition {
            id: id.clone(),
            from,
            to,
        });
    }
    let now = unix_millis();
    query.state = to;
    if error.is_some() {
        query.error = error;
    }
    if to == ExecutionState::Running {
        query.started_at = Some(now);
    }
    if to.is_terminal() {
        query.finished_at = Some(now);
    }
    query.updated_at = now;
    update_query(transaction, path, &query)?;
    let (block_version, block_lifecycle) = move_block(transaction, path, &query, now)?;
    let mut payload = json!({
        "block_id": query.block_id.as_str(),
        "from": from.as_str(),
        "state": to.as_str(),
        "block_lifecycle": block_lifecycle.as_str(),
        "block_version": block_version,
    });
    if let (Some(error), Some(object)) = (&query.error, payload.as_object_mut()) {
        object.insert("error_code".to_owned(), json!(error.code));
    }
    let event = record_event(
        transaction,
        path,
        &query.workspace_id,
        EventKind::of_query_state(to),
        id.as_str(),
        attributed(payload, query.attribution.as_ref()),
        now,
    )?;
    Ok(Committed::one(query, event))
}

/// Completes the running query `id` with `new`, inserts its artifact and
/// its Table block, and inserts their three events in order.
fn insert_completion(
    transaction: &Connection,
    path: &Path,
    id: &QueryId,
    new: NewArtifact,
    quota: Option<u64>,
) -> Result<Committed<QueryCompletion>, StoreError> {
    let mut query = require_query(transaction, path, id)?;
    let from = query.state;
    let to = ExecutionState::Completed;
    if !from.can_move_to(to) {
        return Err(StoreError::IllegalTransition {
            id: id.clone(),
            from,
            to,
        });
    }
    if let Some(quota) = quota {
        let used = workspace_bytes(transaction, path, &query.workspace_id)?;
        if used.saturating_add(new.byte_size) > quota {
            return Err(StoreError::QuotaExceeded {
                workspace: query.workspace_id.clone(),
                quota,
                used,
                needed: new.byte_size,
            });
        }
    }

    let now = unix_millis();
    query.state = to;
    let (block_version, block_lifecycle) = move_block(transaction, path, &query, now)?;

    let row_count = new.row_count();
    let artifact_id: ArtifactId = mint(transaction, path, IdKind::Artifact, now)?;
    let table_block = insert_block(
        transaction,
        path,
        &query.workspace_id,
        &query.session_id,
        BlockConfig::Table(TableBlock {
            artifact_id: artifact_id.clone(),
            schema: new.columns,
            row_count: Some(row_count),
            artifact_available: true,
        }),
        BlockLifecycle::Completed,
        now,
    )?;
    query.artifact_id = Some(artifact_id.clone());
    query.table_block_id = Some(table_block.id.clone());
    query.finished_at = Some(now);
    query.updated_at = now;
    update_query(transaction, path, &query)?;
    let artifact = Artifact {
        id: artifact_id,
        workspace_id: query.workspace_id.clone(),
        query_id: query.id.clone(),
        block_id: table_block.id.clone(),
        content_type: new.content_type,
        relative_path: new.relative_path,
        schema: new.schema,
        row_count,
        byte_size: new.byte_size,
        batch_rows: new.batch_rows,
        truncated: new.truncated,
        retention: new.retention,
        provenance: new.provenance,
        execution: new.execution,
        created_at: now,
        attribution: query.attribution.clone(),
        origin_block_id: query.origin_block_id.clone(),
    };
    transaction
        .execute(
            &format!(
                "INSERT INTO artifacts ({ARTIFACT_COLUMNS}) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, \
                 ?17)"
            ),
            params![
                artifact.id.as_str(),
                artifact.workspace_id.as_str(),
                artifact.query_id.as_str(),
                artifact.block_id.as_str(),
                artifact.content_type,
                artifact.relative_path,
                artifact.schema.to_string(),
                to_stored(artifact.row_count),
                to_stored(artifact.byte_size),
                json!(artifact.batch_rows).to_string(),
                artifact.truncated,
                artifact.retention,
                artifact.provenance.to_string(),
                artifact.execution.to_string(),
                now,
                artifact.attribution.as_ref().map(Value::to_string),
                artifact.origin_block_id.as_ref().map(BlockId::as_str)
            ],
        )
        .map_err(at(path, "insert the artifact"))?;

    let mut created = json!({
        "query_id": artifact.query_id.as_str(),
        "block_id": artifact.block_id.as_str(),
        "row_count": artifact.row_count,
        "byte_size": artifact.byte_size,
        "truncated": artifact.truncated,
    });
    if let (Some(origin), Some(object)) = (&artifact.origin_block_id, created.as_object_mut()) {
        object.insert("origin_block_id".to_owned(), json!(origin.as_str()));
    }
    let mut events: Vec<Event> = Vec::with_capacity(3);
    events.push(record_event(
        transaction,
        path,
        &query.workspace_id,
        EventKind::QueryCompleted,
        query.id.as_str(),
        attributed(
            json!({
                "block_id": query.block_id.as_str(),
                "from": from.as_str(),
                "state": to.as_str(),
                "block_lifecycle": block_lifecycle.as_str(),
                "block_version": block_version,
                "artifact_id": artifact.id.as_str(),
                "table_block_id": table_block.id.as_str(),
                "row_count": row_count,
            }),
            query.attribution.as_ref(),
        ),
        now,
    )?);
    events.push(record_event(
        transaction,
        path,
        &artifact.workspace_id,
        EventKind::ArtifactCreated,
        artifact.id.as_str(),
        attributed(created, artifact.attribution.as_ref()),
        now,
    )?);
    events.push(record_block_created(
        transaction,
        path,
        &table_block,
        artifact.attribution.as_ref(),
    )?);
    Ok(Committed::many(
        QueryCompletion {
            query,
            artifact,
            table_block,
        },
        events,
    ))
}

/// Deletes the artifact `id`, marks its Table block's artifact as no longer
/// available and inserts the [`EventKind::ArtifactDeleted`] event.
fn delete_artifact(
    transaction: &Connection,
    path: &Path,
    id: &ArtifactId,
) -> Result<Committed<Artifact>, StoreError> {
    let artifact = require_artifact(transaction, path, id)?;
    transaction
        .execute("DELETE FROM artifacts WHERE id = ?1", [id.as_str()])
        .map_err(at(path, "delete the artifact"))?;
    let block = require_block(transaction, path, &artifact.block_id)?;
    let BlockConfig::Table(mut table) = block.config else {
        return Err(corrupt(
            path,
            format!(
                "artifact {id} is shown by block {}, which is not a Table block",
                block.id
            ),
        ));
    };
    table.artifact_available = false;
    let now = unix_millis();
    let block_version = advance_block(
        transaction,
        path,
        "UPDATE blocks SET config = ?2, version = version + 1, updated_at = ?3 \
         WHERE id = ?1 RETURNING version",
        params![block.id.as_str(), BlockConfig::Table(table).to_json(), now],
    )?;
    let event = record_event(
        transaction,
        path,
        &artifact.workspace_id,
        EventKind::ArtifactDeleted,
        id.as_str(),
        json!({
            "query_id": artifact.query_id.as_str(),
            "block_id": artifact.block_id.as_str(),
            "block_version": block_version,
            "byte_size": artifact.byte_size,
        }),
        now,
    )?;
    Ok(Committed::one(artifact, event))
}

/// Writes the state, error and times of `query` to its row.
fn update_query(transaction: &Connection, path: &Path, query: &Query) -> Result<(), StoreError> {
    transaction
        .execute(
            "UPDATE queries SET execution_state = ?2, error = ?3, artifact_id = ?4, \
             table_block_id = ?5, started_at = ?6, finished_at = ?7, updated_at = ?8 \
             WHERE id = ?1",
            params![
                query.id.as_str(),
                query.state.as_str(),
                query.error.as_ref().map(QueryError::to_json),
                query.artifact_id.as_ref().map(ArtifactId::as_str),
                query.table_block_id.as_ref().map(BlockId::as_str),
                query.started_at,
                query.finished_at,
                query.updated_at
            ],
        )
        .map_err(at(path, "update the query"))?;
    Ok(())
}

/// Moves the SQL block of `query` to the lifecycle state of the query's
/// state, advancing its version, when `query` is the block's most recent
/// query, and returns the block's version and lifecycle state after that;
/// the block of an older query is left as it is and returned as it stands.
///
/// See "The block follows its most recent query" in the module
/// documentation.
fn move_block(
    transaction: &Connection,
    path: &Path,
    query: &Query,
    now: i64,
) -> Result<(u64, BlockLifecycle), StoreError> {
    let latest: String = transaction
        .query_row(
            "SELECT id FROM queries WHERE workspace_id = ?1 AND block_id = ?2 \
             ORDER BY created_at DESC, rowid DESC LIMIT 1",
            params![query.workspace_id.as_str(), query.block_id.as_str()],
            |row| row.get(0),
        )
        .map_err(at(path, "read the most recent query of the block"))?;
    if latest != query.id.as_str() {
        let block = require_block(transaction, path, &query.block_id)?;
        return Ok((block.version, block.lifecycle));
    }
    let lifecycle = query.state.block_lifecycle();
    let version = advance_block(
        transaction,
        path,
        "UPDATE blocks SET lifecycle = ?2, version = version + 1, updated_at = ?3 \
         WHERE id = ?1 RETURNING version",
        params![query.block_id.as_str(), lifecycle.as_str(), now],
    )?;
    Ok((version, lifecycle))
}

/// The source `id`, which must be registered in the workspace
/// `workspace_id`; a source of another workspace is unknown to it.
fn require_workspace_source(
    connection: &Connection,
    path: &Path,
    workspace_id: &WorkspaceId,
    id: &SourceId,
) -> Result<(), StoreError> {
    let source = require_source(connection, path, id)?;
    if source.workspace_id != *workspace_id {
        return Err(StoreError::UnknownSource { id: id.clone() });
    }
    Ok(())
}

/// The bytes the recorded artifacts of the workspace `workspace_id` take.
fn workspace_bytes(
    connection: &Connection,
    path: &Path,
    workspace_id: &WorkspaceId,
) -> Result<u64, StoreError> {
    let bytes: i64 = connection
        .query_row(
            "SELECT coalesce(sum(byte_size), 0) FROM artifacts WHERE workspace_id = ?1",
            [workspace_id.as_str()],
            |row| row.get(0),
        )
        .map_err(at(path, "read the artifact bytes of the workspace"))?;
    stored_count(path, "the artifact bytes of a workspace", bytes)
}

/// Every query of the workspace `workspace_id`, in the order they were
/// queued.
pub(super) fn list_queries(
    connection: &Connection,
    path: &Path,
    workspace_id: &WorkspaceId,
) -> Result<Vec<Query>, StoreError> {
    query_rows(
        connection,
        path,
        "read the queries",
        &format!(
            "SELECT {QUERY_COLUMNS} FROM queries \
             WHERE workspace_id = ?1 ORDER BY created_at, rowid"
        ),
        [workspace_id.as_str()],
        query_row,
        query_from,
    )
}

/// Every artifact of the workspace `workspace_id`, or of every workspace
/// with `None`, in the order they were recorded.
pub(super) fn list_artifacts(
    connection: &Connection,
    path: &Path,
    workspace_id: Option<&WorkspaceId>,
) -> Result<Vec<Artifact>, StoreError> {
    select_artifacts(connection, path, workspace_id, ARTIFACT_COLUMNS)
}

/// Every artifact of a database at the schema version `version`, which no
/// migration brought to the current one, in the order they were recorded;
/// one of a version before [`ATTRIBUTION_VERSION`] reads with no
/// attribution, and one of a version before [`ORIGIN_BLOCK_VERSION`] with
/// no origin Agent block.
pub(super) fn list_recorded_artifacts(
    connection: &Connection,
    path: &Path,
    version: i64,
) -> Result<Vec<Artifact>, StoreError> {
    let columns = if version < ATTRIBUTION_VERSION {
        UNATTRIBUTED_ARTIFACT_COLUMNS
    } else if version < ORIGIN_BLOCK_VERSION {
        UNORIGINATED_ARTIFACT_COLUMNS
    } else {
        ARTIFACT_COLUMNS
    };
    select_artifacts(connection, path, None, columns)
}

/// Every artifact of the workspace `workspace_id`, or of every workspace
/// with `None`, read as `columns`, in the order they were recorded.
fn select_artifacts(
    connection: &Connection,
    path: &Path,
    workspace_id: Option<&WorkspaceId>,
    columns: &str,
) -> Result<Vec<Artifact>, StoreError> {
    query_rows(
        connection,
        path,
        "read the artifacts",
        &format!(
            "SELECT {columns} FROM artifacts \
             WHERE ?1 IS NULL OR workspace_id = ?1 ORDER BY created_at, rowid"
        ),
        [workspace_id.map(WorkspaceId::as_str)],
        artifact_row,
        artifact_from,
    )
}

fn require_query(connection: &Connection, path: &Path, id: &QueryId) -> Result<Query, StoreError> {
    query_rows(
        connection,
        path,
        "read the query",
        &format!("SELECT {QUERY_COLUMNS} FROM queries WHERE id = ?1"),
        [id.as_str()],
        query_row,
        query_from,
    )?
    .into_iter()
    .next()
    .ok_or_else(|| StoreError::UnknownQuery { id: id.clone() })
}

fn require_artifact(
    connection: &Connection,
    path: &Path,
    id: &ArtifactId,
) -> Result<Artifact, StoreError> {
    query_rows(
        connection,
        path,
        "read the artifact",
        &format!("SELECT {ARTIFACT_COLUMNS} FROM artifacts WHERE id = ?1"),
        [id.as_str()],
        artifact_row,
        artifact_from,
    )?
    .into_iter()
    .next()
    .ok_or_else(|| StoreError::UnknownArtifact { id: id.clone() })
}

/// A count or size as SQLite stores it; one past `i64::MAX`, which no file
/// or result reaches, is kept as `i64::MAX`.
fn to_stored(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// The schema version whose step added the `attribution` columns of
/// `queries` and `artifacts`.
const ATTRIBUTION_VERSION: i64 = 6;

/// The schema version whose step added the `origin_block_id` columns of
/// `queries` and `artifacts`.
const ORIGIN_BLOCK_VERSION: i64 = 10;

const QUERY_COLUMNS: &str = "id, workspace_id, session_id, block_id, source_id, statement, \
                             route, max_rows, statement_timeout_ms, execution_state, error, \
                             artifact_id, table_block_id, created_at, started_at, finished_at, \
                             updated_at, attribution, origin_block_id";

struct QueryRow {
    id: String,
    workspace_id: String,
    session_id: String,
    block_id: String,
    source_id: Option<String>,
    statement: String,
    route: Option<String>,
    max_rows: Option<i64>,
    statement_timeout_ms: Option<i64>,
    state: String,
    error: Option<String>,
    artifact_id: Option<String>,
    table_block_id: Option<String>,
    created_at: i64,
    started_at: Option<i64>,
    finished_at: Option<i64>,
    updated_at: i64,
    attribution: Option<String>,
    origin_block_id: Option<String>,
}

fn query_row(row: &Row<'_>) -> rusqlite::Result<QueryRow> {
    Ok(QueryRow {
        id: row.get(0)?,
        workspace_id: row.get(1)?,
        session_id: row.get(2)?,
        block_id: row.get(3)?,
        source_id: row.get(4)?,
        statement: row.get(5)?,
        route: row.get(6)?,
        max_rows: row.get(7)?,
        statement_timeout_ms: row.get(8)?,
        state: row.get(9)?,
        error: row.get(10)?,
        artifact_id: row.get(11)?,
        table_block_id: row.get(12)?,
        created_at: row.get(13)?,
        started_at: row.get(14)?,
        finished_at: row.get(15)?,
        updated_at: row.get(16)?,
        attribution: row.get(17)?,
        origin_block_id: row.get(18)?,
    })
}

fn query_from(path: &Path, row: QueryRow) -> Result<Query, StoreError> {
    let error = row
        .error
        .map(|text| {
            QueryError::from_json(&text).map_err(|reason| {
                corrupt(
                    path,
                    format!("query {} has an invalid error: {reason}", row.id),
                )
            })
        })
        .transpose()?;
    let attribution = row
        .attribution
        .map(|text| stored_attribution(path, "query", &row.id, &text))
        .transpose()?;
    Ok(Query {
        id: stored_id(path, &row.id)?,
        workspace_id: stored_id(path, &row.workspace_id)?,
        session_id: stored_id(path, &row.session_id)?,
        block_id: stored_id(path, &row.block_id)?,
        source_id: row.source_id.map(|id| stored_id(path, &id)).transpose()?,
        statement: row.statement,
        route: row
            .route
            .map(|name| stored_name(path, "query route", &name, engine_from_name))
            .transpose()?,
        max_rows: row
            .max_rows
            .map(|value| stored_count(path, "a query row limit", value))
            .transpose()?,
        statement_timeout_ms: row
            .statement_timeout_ms
            .map(|value| stored_count(path, "a query statement timeout", value))
            .transpose()?,
        state: stored_name(
            path,
            "query execution state",
            &row.state,
            ExecutionState::parse,
        )?,
        error,
        artifact_id: row.artifact_id.map(|id| stored_id(path, &id)).transpose()?,
        table_block_id: row
            .table_block_id
            .map(|id| stored_id(path, &id))
            .transpose()?,
        created_at: row.created_at,
        started_at: row.started_at,
        finished_at: row.finished_at,
        updated_at: row.updated_at,
        attribution,
        origin_block_id: row
            .origin_block_id
            .map(|id| stored_id(path, &id))
            .transpose()?,
    })
}

/// The attribution the record `id` of `what` keeps as the text `text`,
/// which must be a JSON object.
fn stored_attribution(path: &Path, what: &str, id: &str, text: &str) -> Result<Value, StoreError> {
    match serde_json::from_str(text) {
        Ok(value @ Value::Object(_)) => Ok(value),
        Ok(_) => Err(corrupt(
            path,
            format!("{what} {id} has an attribution that is not a JSON object"),
        )),
        Err(error) => Err(corrupt(
            path,
            format!("{what} {id} has an attribution that is not JSON: {error}"),
        )),
    }
}

const ARTIFACT_COLUMNS: &str = "id, workspace_id, query_id, block_id, content_type, \
                                relative_path, schema, row_count, byte_size, batch_rows, \
                                truncated, retention, provenance, execution, created_at, \
                                attribution, origin_block_id";

/// [`ARTIFACT_COLUMNS`] of a database before [`ATTRIBUTION_VERSION`], whose
/// artifacts have neither an `attribution` nor an `origin_block_id`
/// column.
const UNATTRIBUTED_ARTIFACT_COLUMNS: &str = "id, workspace_id, query_id, block_id, \
                                             content_type, relative_path, schema, row_count, \
                                             byte_size, batch_rows, truncated, retention, \
                                             provenance, execution, created_at, \
                                             NULL AS attribution, NULL AS origin_block_id";

/// [`ARTIFACT_COLUMNS`] of a database from [`ATTRIBUTION_VERSION`] and
/// before [`ORIGIN_BLOCK_VERSION`], whose artifacts have no
/// `origin_block_id` column.
const UNORIGINATED_ARTIFACT_COLUMNS: &str = "id, workspace_id, query_id, block_id, \
                                             content_type, relative_path, schema, row_count, \
                                             byte_size, batch_rows, truncated, retention, \
                                             provenance, execution, created_at, attribution, \
                                             NULL AS origin_block_id";

struct ArtifactRow {
    id: String,
    workspace_id: String,
    query_id: String,
    block_id: String,
    content_type: String,
    relative_path: String,
    schema: String,
    row_count: i64,
    byte_size: i64,
    batch_rows: String,
    truncated: bool,
    retention: String,
    provenance: String,
    execution: String,
    created_at: i64,
    attribution: Option<String>,
    origin_block_id: Option<String>,
}

fn artifact_row(row: &Row<'_>) -> rusqlite::Result<ArtifactRow> {
    Ok(ArtifactRow {
        id: row.get(0)?,
        workspace_id: row.get(1)?,
        query_id: row.get(2)?,
        block_id: row.get(3)?,
        content_type: row.get(4)?,
        relative_path: row.get(5)?,
        schema: row.get(6)?,
        row_count: row.get(7)?,
        byte_size: row.get(8)?,
        batch_rows: row.get(9)?,
        truncated: row.get(10)?,
        retention: row.get(11)?,
        provenance: row.get(12)?,
        execution: row.get(13)?,
        created_at: row.get(14)?,
        attribution: row.get(15)?,
        origin_block_id: row.get(16)?,
    })
}

fn artifact_from(path: &Path, row: ArtifactRow) -> Result<Artifact, StoreError> {
    let json_column = |column: &str, text: &str| -> Result<Value, StoreError> {
        serde_json::from_str(text).map_err(|error| {
            corrupt(
                path,
                format!(
                    "artifact {} has a {column} that is not JSON: {error}",
                    row.id
                ),
            )
        })
    };
    let batch_rows = json_column("batch_rows", &row.batch_rows)?
        .as_array()
        .and_then(|rows| rows.iter().map(Value::as_u64).collect::<Option<Vec<_>>>())
        .ok_or_else(|| {
            corrupt(
                path,
                format!(
                    "artifact {} has batch_rows that are not an array of row counts",
                    row.id
                ),
            )
        })?;
    let attribution = row
        .attribution
        .as_deref()
        .map(|text| stored_attribution(path, "artifact", &row.id, text))
        .transpose()?;
    Ok(Artifact {
        schema: json_column("schema", &row.schema)?,
        provenance: json_column("provenance", &row.provenance)?,
        execution: json_column("execution", &row.execution)?,
        id: stored_id(path, &row.id)?,
        workspace_id: stored_id(path, &row.workspace_id)?,
        query_id: stored_id(path, &row.query_id)?,
        block_id: stored_id(path, &row.block_id)?,
        content_type: row.content_type,
        relative_path: row.relative_path,
        row_count: stored_count(path, "an artifact row count", row.row_count)?,
        byte_size: stored_count(path, "an artifact byte size", row.byte_size)?,
        batch_rows,
        truncated: row.truncated,
        retention: row.retention,
        created_at: row.created_at,
        attribution,
        origin_block_id: row
            .origin_block_id
            .map(|id| stored_id(path, &id))
            .transpose()?,
    })
}
