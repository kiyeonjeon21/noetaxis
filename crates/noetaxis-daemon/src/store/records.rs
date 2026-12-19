//! The records the store keeps, workspaces, sessions, blocks, sources,
//! queries, artifacts and events, and how a block's configuration is written
//! as JSON in the `config` column and read back.
//! The records of terminals and of Agent blocks, whose blocks have tables of
//! their own, are in the `terminals` and `agents` submodules; a terminal
//! block's configuration ([`TerminalBlock`]) is here with the other
//! configurations, and an Agent block has none ([`BlockConfig::Agent`]).
//!
//! Every text a record is stored as is checked when it is read: an unknown
//! block type, lifecycle state, session state, source kind, execution state
//! or event kind, a malformed ID, a source credential reference, a query
//! error or an artifact's JSON column that is not JSON of its shape, or a
//! configuration that does not fit the block's type is reported as a corrupt
//! store, never guessed at.

use std::fmt;

use noetaxis_core::Engine;
use serde_json::{Map, Value, json};

use crate::id::{ArtifactId, BlockId, EventId, QueryId, SessionId, SourceId, WorkspaceId};

/// A workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    /// Its ID, minted when it was created and never changed.
    pub id: WorkspaceId,
    /// Its display name; several workspaces may share one.
    pub name: String,
    /// When it was created, in Unix milliseconds.
    pub created_at: i64,
    /// When its name last changed, in Unix milliseconds.
    pub updated_at: i64,
    /// The sequence number of its latest event; its first event is 1.
    pub last_seq: u64,
}

/// Whether a session is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SessionState {
    /// Open: blocks can be created in it.
    Open,
    /// Closed by an explicit close; it stays recorded.
    Closed,
}

impl SessionState {
    /// The state as the store writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
        }
    }

    /// The state the store wrote as `text`.
    pub fn parse(text: &str) -> Option<Self> {
        [Self::Open, Self::Closed]
            .into_iter()
            .find(|state| state.as_str() == text)
    }
}

impl fmt::Display for SessionState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A session of a workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// Its ID, minted when it was created and never changed.
    pub id: SessionId,
    /// The workspace it belongs to for its whole life.
    pub workspace_id: WorkspaceId,
    /// Whether it is open or closed.
    pub state: SessionState,
    /// When it was created, in Unix milliseconds.
    pub created_at: i64,
    /// When it was closed, in Unix milliseconds, if it is closed.
    pub closed_at: Option<i64>,
}

/// The type of a block, fixed when the block is created.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlockType {
    /// An SQL statement over a source.
    Sql,
    /// A table result, held in an artifact.
    Table,
    /// A process on a pseudo-terminal that the daemon runs; its block is a
    /// row of the `terminals` table, not of `blocks`.
    Terminal,
    /// A Claude Code session that the daemon runs headless; its block is a
    /// row of the `agents` table, not of `blocks`.
    Agent,
}

impl BlockType {
    /// Every type, in declaration order.
    pub const ALL: [Self; 4] = [Self::Sql, Self::Table, Self::Terminal, Self::Agent];

    /// The type as the store writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sql => "sql",
            Self::Table => "table",
            Self::Terminal => "terminal",
            Self::Agent => "agent",
        }
    }

    /// The type the store wrote as `text`.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|block_type| block_type.as_str() == text)
    }
}

impl fmt::Display for BlockType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The lifecycle state of a block.
///
/// A new SQL or Table block is [`BlockLifecycle::Draft`], and the store
/// records any move of one between states and enforces no order among them.
/// A terminal block's lifecycle is its terminal's state: it is created
/// [`BlockLifecycle::Running`] and leaves it once, to
/// [`BlockLifecycle::Exited`] or [`BlockLifecycle::Interrupted`].
/// An Agent block's lifecycle is its Agent block's state: it is created
/// [`BlockLifecycle::Running`], and each turn ends in
/// [`BlockLifecycle::Idle`] or [`BlockLifecycle::Failed`], or is ended by a
/// stop of the daemon in [`BlockLifecycle::Interrupted`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlockLifecycle {
    /// Created or edited, not yet run.
    Draft,
    /// Waiting to run.
    Queued,
    /// Running.
    Running,
    /// Ran to completion.
    Completed,
    /// Ran and failed.
    Failed,
    /// Cancelled before it completed.
    Cancelled,
    /// A terminal block whose process ended and was reaped.
    Exited,
    /// Was running when the daemon stopped.
    Interrupted,
    /// An Agent block whose last turn ended with Claude Code's result.
    Idle,
}

impl BlockLifecycle {
    /// Every state, in declaration order.
    pub const ALL: [Self; 9] = [
        Self::Draft,
        Self::Queued,
        Self::Running,
        Self::Completed,
        Self::Failed,
        Self::Cancelled,
        Self::Exited,
        Self::Interrupted,
        Self::Idle,
    ];

    /// The state as the store writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Exited => "exited",
            Self::Interrupted => "interrupted",
            Self::Idle => "idle",
        }
    }

    /// The state the store wrote as `text`.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.as_str() == text)
    }
}

impl fmt::Display for BlockLifecycle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The limits an SQL block runs with, as the core's query options name them;
/// an absent limit takes the core's default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BlockLimits {
    /// The most rows of the whole result.
    pub max_rows: Option<u64>,
    /// The most rows of one batch.
    pub max_batch_rows: Option<u64>,
    /// How long the statement may run, in milliseconds.
    pub statement_timeout_ms: Option<u64>,
}

/// The configuration of an SQL block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlBlock {
    /// The statement.
    pub statement: String,
    /// The registered source it reads, if one is chosen.
    pub source_id: Option<SourceId>,
    /// The engine it runs on, if one is chosen.
    pub route: Option<Engine>,
    /// Its limits.
    pub limits: BlockLimits,
}

/// One column of a table block's schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableColumn {
    /// The column name.
    pub name: String,
    /// The column's data type, as the result reported it.
    pub data_type: String,
}

/// The configuration of a table block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableBlock {
    /// The artifact that holds the table.
    pub artifact_id: ArtifactId,
    /// The table's columns, in order.
    pub schema: Vec<TableColumn>,
    /// How many rows it has, when known.
    pub row_count: Option<u64>,
    /// Whether its artifact can still be read: `false` once the artifact
    /// was deleted.
    /// A stored configuration without the field was written before
    /// artifacts could be deleted and reads as `true`.
    pub artifact_available: bool,
}

/// The configuration of a terminal block: what its terminal runs, fixed
/// when it is created.
///
/// It is read from the terminal's row of the `terminals` table, never from
/// a `config` column; its JSON form is the block's `config` on the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalBlock {
    /// The program it runs.
    pub command: String,
    /// The program's arguments.
    pub args: Vec<String>,
    /// The absolute directory the program started in.
    pub working_directory: String,
    /// The names of the environment variables the program was given besides
    /// `TERM`, in the order of the request; never their values.
    pub env_names: Vec<String>,
    /// The most bytes of history the terminal keeps.
    pub scrollback_max_bytes: u64,
}

/// The configuration of a block; its variant is the block's type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockConfig {
    /// An SQL block.
    Sql(SqlBlock),
    /// A table block.
    Table(TableBlock),
    /// A terminal block, which only [`Store::create_terminal_keyed`]
    /// creates.
    ///
    /// [`Store::create_terminal_keyed`]: super::Store::create_terminal_keyed
    Terminal(TerminalBlock),
    /// An Agent block, which only [`Store::create_agent_keyed`] creates;
    /// its configuration is empty, and its status and transcript are read
    /// from its Agent block.
    ///
    /// [`Store::create_agent_keyed`]: super::Store::create_agent_keyed
    Agent,
}

impl BlockConfig {
    /// The type of block this configuration belongs to.
    pub fn block_type(&self) -> BlockType {
        match self {
            Self::Sql(_) => BlockType::Sql,
            Self::Table(_) => BlockType::Table,
            Self::Terminal(_) => BlockType::Terminal,
            Self::Agent => BlockType::Agent,
        }
    }

    /// The registered source the block reads, if any.
    pub(super) fn source_id(&self) -> Option<&str> {
        match self {
            Self::Sql(sql) => sql.source_id.as_ref().map(SourceId::as_str),
            Self::Table(_) | Self::Terminal(_) | Self::Agent => None,
        }
    }

    /// The artifact the block shows, if any.
    pub(super) fn artifact_id(&self) -> Option<&str> {
        match self {
            Self::Sql(_) | Self::Terminal(_) | Self::Agent => None,
            Self::Table(table) => Some(table.artifact_id.as_str()),
        }
    }

    /// The configuration as the JSON text of the `config` column.
    pub(super) fn to_json(&self) -> String {
        self.to_value().to_string()
    }

    /// The configuration as the JSON object of the `config` column, which is
    /// also its form on the wire.
    pub fn to_value(&self) -> Value {
        match self {
            Self::Sql(sql) => json!({
                "statement": sql.statement,
                "source_id": sql.source_id.as_ref().map(SourceId::as_str),
                "route": sql.route.map(engine_name),
                "max_rows": sql.limits.max_rows,
                "max_batch_rows": sql.limits.max_batch_rows,
                "statement_timeout_ms": sql.limits.statement_timeout_ms,
            }),
            Self::Table(table) => json!({
                "artifact_id": table.artifact_id.as_str(),
                "schema": table
                    .schema
                    .iter()
                    .map(|column| json!({"name": column.name, "data_type": column.data_type}))
                    .collect::<Vec<_>>(),
                "row_count": table.row_count,
                "artifact_available": table.artifact_available,
            }),
            Self::Terminal(terminal) => json!({
                "command": terminal.command,
                "args": terminal.args,
                "working_directory": terminal.working_directory,
                "env_names": terminal.env_names,
                "scrollback_max_bytes": terminal.scrollback_max_bytes,
            }),
            Self::Agent => json!({}),
        }
    }

    /// Reads the configuration of a block of `block_type` from the JSON text
    /// of its `config` column, or says what is wrong with it.
    pub(super) fn from_json(block_type: BlockType, text: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(text)
            .map_err(|error| format!("the block configuration is not JSON: {error}"))?;
        let object = value
            .as_object()
            .ok_or("the block configuration is not a JSON object")?;
        match block_type {
            BlockType::Sql => {
                let route = optional_string(object, "route")?
                    .map(|name| {
                        engine_from_name(name).ok_or(format!("the route `{name}` is unknown"))
                    })
                    .transpose()?;
                Ok(Self::Sql(SqlBlock {
                    statement: required_string(object, "statement")?.to_owned(),
                    source_id: optional_string(object, "source_id")?
                        .map(SourceId::parse)
                        .transpose()
                        .map_err(|error| error.to_string())?,
                    route,
                    limits: BlockLimits {
                        max_rows: optional_u64(object, "max_rows")?,
                        max_batch_rows: optional_u64(object, "max_batch_rows")?,
                        statement_timeout_ms: optional_u64(object, "statement_timeout_ms")?,
                    },
                }))
            }
            BlockType::Table => {
                let schema = object
                    .get("schema")
                    .and_then(Value::as_array)
                    .ok_or("the table schema is not a JSON array")?
                    .iter()
                    .map(|column| {
                        let column = column
                            .as_object()
                            .ok_or("a table column is not a JSON object")?;
                        Ok(TableColumn {
                            name: required_string(column, "name")?.to_owned(),
                            data_type: required_string(column, "data_type")?.to_owned(),
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                Ok(Self::Table(TableBlock {
                    artifact_id: ArtifactId::parse(required_string(object, "artifact_id")?)
                        .map_err(|error| error.to_string())?,
                    schema,
                    row_count: optional_u64(object, "row_count")?,
                    artifact_available: optional_bool(object, "artifact_available")?
                        .unwrap_or(true),
                }))
            }
            BlockType::Terminal => Ok(Self::Terminal(TerminalBlock {
                command: required_string(object, "command")?.to_owned(),
                args: required_strings(object, "args")?,
                working_directory: required_string(object, "working_directory")?.to_owned(),
                env_names: required_strings(object, "env_names")?,
                scrollback_max_bytes: optional_u64(object, "scrollback_max_bytes")?
                    .ok_or("`scrollback_max_bytes` is not a whole number")?,
            })),
            BlockType::Agent if object.is_empty() => Ok(Self::Agent),
            BlockType::Agent => Err("an Agent block's configuration is not empty".to_owned()),
        }
    }
}

/// A block of a workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    /// Its ID, minted when it was created and never changed.
    pub id: BlockId,
    /// The workspace it belongs to.
    pub workspace_id: WorkspaceId,
    /// The session it was created in.
    pub session_id: SessionId,
    /// Its configuration, whose variant is its type.
    pub config: BlockConfig,
    /// Its lifecycle state.
    pub lifecycle: BlockLifecycle,
    /// Its version: 1 at creation, one more for every change of its
    /// configuration or lifecycle state.
    pub version: u64,
    /// When it was created, in Unix milliseconds.
    pub created_at: i64,
    /// When it last changed, in Unix milliseconds.
    pub updated_at: i64,
}

impl Block {
    /// The block's type, fixed at creation.
    pub fn block_type(&self) -> BlockType {
        self.config.block_type()
    }
}

/// The kind of a registered source, fixed when it is registered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceKind {
    /// A SQLite database file.
    Sqlite,
    /// A DuckDB database file.
    DuckDb,
    /// CSV files.
    Csv,
    /// Parquet files.
    Parquet,
    /// JSON files.
    Json,
    /// A PostgreSQL database.
    Postgres,
}

impl SourceKind {
    /// Every kind, in declaration order.
    pub const ALL: [Self; 6] = [
        Self::Sqlite,
        Self::DuckDb,
        Self::Csv,
        Self::Parquet,
        Self::Json,
        Self::Postgres,
    ];

    /// The kind as the store writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sqlite => "sqlite",
            Self::DuckDb => "duckdb",
            Self::Csv => "csv",
            Self::Parquet => "parquet",
            Self::Json => "json",
            Self::Postgres => "postgres",
        }
    }

    /// The kind the store wrote as `text`.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == text)
    }
}

impl fmt::Display for SourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A source to register in a workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSource {
    /// Its name, unique within the workspace.
    pub name: String,
    /// Its kind.
    pub kind: SourceKind,
    /// Where it is read from, without any password.
    pub location: String,
    /// The reference to the secret it connects with, if it needs one, as a
    /// JSON value the store keeps as given; never the secret itself.
    pub credential: Option<Value>,
}

/// A source registered in a workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// Its ID, minted when it was registered and never reused.
    pub id: SourceId,
    /// The workspace it belongs to for its whole life.
    pub workspace_id: WorkspaceId,
    /// Its name, unique within the workspace.
    pub name: String,
    /// Its kind, fixed at registration.
    pub kind: SourceKind,
    /// Where it is read from, without any password.
    pub location: String,
    /// The reference to the secret it connects with, if it needs one.
    pub credential: Option<Value>,
    /// When it was registered, in Unix milliseconds.
    pub created_at: i64,
    /// When it last changed, in Unix milliseconds.
    pub updated_at: i64,
}

/// What a discovery run on a source recorded, as its event tells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceDiscovery {
    /// The revision of the source's graph the run recorded.
    pub revision: u64,
    /// How many tables the run recorded.
    pub tables: u64,
    /// How many relationships the run recorded.
    pub relationships: u64,
}

/// The execution state of a query.
///
/// A query starts [`ExecutionState::Queued`] and moves only as
/// [`ExecutionState::can_move_to`] allows; the transition table is in the
/// documentation of the store's query writes (`store/queries.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExecutionState {
    /// Recorded and waiting for the execution host to run it.
    Queued,
    /// Running on its engine.
    Running,
    /// Ran to completion; its result is an artifact.
    Completed,
    /// Ended with an error, recorded with the query.
    Failed,
    /// Cancelled before it completed.
    Cancelled,
    /// Queued or running when the daemon stopped; never run again.
    Interrupted,
}

impl ExecutionState {
    /// Every state, in declaration order.
    pub const ALL: [Self; 6] = [
        Self::Queued,
        Self::Running,
        Self::Completed,
        Self::Failed,
        Self::Cancelled,
        Self::Interrupted,
    ];

    /// The state as the store writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }

    /// The state the store wrote as `text`.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.as_str() == text)
    }

    /// Whether the state is final: no transition leaves it.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::Interrupted
        )
    }

    /// Whether a query in this state may move to `to`: queued to running,
    /// failed, cancelled or interrupted, and running to completed, failed,
    /// cancelled or interrupted; every other pair, staying in a state
    /// included, is illegal.
    pub fn can_move_to(self, to: Self) -> bool {
        match self {
            Self::Queued => matches!(
                to,
                Self::Running | Self::Failed | Self::Cancelled | Self::Interrupted
            ),
            Self::Running => matches!(
                to,
                Self::Completed | Self::Failed | Self::Cancelled | Self::Interrupted
            ),
            Self::Completed | Self::Failed | Self::Cancelled | Self::Interrupted => false,
        }
    }

    /// The block lifecycle state an SQL block takes when its query enters
    /// this state.
    pub fn block_lifecycle(self) -> BlockLifecycle {
        match self {
            Self::Queued => BlockLifecycle::Queued,
            Self::Running => BlockLifecycle::Running,
            Self::Completed => BlockLifecycle::Completed,
            Self::Failed => BlockLifecycle::Failed,
            Self::Cancelled => BlockLifecycle::Cancelled,
            Self::Interrupted => BlockLifecycle::Interrupted,
        }
    }
}

impl fmt::Display for ExecutionState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why a query did not complete, as it is recorded with the query: a stable
/// code and a message, neither holding a credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryError {
    /// The stable code, such as `read_only` or `statement_timeout`.
    pub code: String,
    /// What went wrong, for a person.
    pub message: String,
}

impl QueryError {
    /// The error as the JSON text of the `error` column.
    pub(super) fn to_json(&self) -> String {
        json!({ "code": self.code, "message": self.message }).to_string()
    }

    /// Reads the error from the JSON text of the `error` column, or says
    /// what is wrong with it.
    pub(super) fn from_json(text: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(text)
            .map_err(|error| format!("the query error is not JSON: {error}"))?;
        let object = value
            .as_object()
            .ok_or("the query error is not a JSON object")?;
        Ok(Self {
            code: required_string(object, "code")?.to_owned(),
            message: required_string(object, "message")?.to_owned(),
        })
    }
}

/// One execution of an SQL block.
///
/// The statement, source, route and limits are copied from the block when
/// the query is queued, so the record keeps what ran even after the block
/// changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    /// Its ID, minted when it was queued and never changed.
    pub id: QueryId,
    /// The workspace it belongs to.
    pub workspace_id: WorkspaceId,
    /// The session of the SQL block it runs.
    pub session_id: SessionId,
    /// The SQL block it runs.
    pub block_id: BlockId,
    /// The registered source it reads, if the block named one.
    pub source_id: Option<SourceId>,
    /// The statement.
    pub statement: String,
    /// The engine it runs on, if one was chosen.
    pub route: Option<Engine>,
    /// The most rows of its result, if the block set a limit.
    pub max_rows: Option<u64>,
    /// How long its statement may run, in milliseconds, if the block set a
    /// limit.
    pub statement_timeout_ms: Option<u64>,
    /// Its execution state.
    pub state: ExecutionState,
    /// Why it did not complete, if that was recorded.
    pub error: Option<QueryError>,
    /// The artifact it completed with, kept after the artifact is deleted.
    pub artifact_id: Option<ArtifactId>,
    /// The Table block it completed with.
    pub table_block_id: Option<BlockId>,
    /// When it was queued, in Unix milliseconds.
    pub created_at: i64,
    /// When it started running, in Unix milliseconds, if it did.
    pub started_at: Option<i64>,
    /// When it reached a terminal state, in Unix milliseconds, if it did.
    pub finished_at: Option<i64>,
    /// When its state last changed, in Unix milliseconds.
    pub updated_at: i64,
    /// Who asked for it, as the JSON object the service recorded, for a
    /// query of an agent request; `None` for every other query and for every
    /// query recorded before schema version 6.
    /// It is set when the query is queued and never changed.
    pub attribution: Option<Value>,
    /// The Agent block whose MCP server made the agent query; `None` for an
    /// agent query made outside any Agent block, for every other query and
    /// for every query recorded before schema version 10.
    /// It is set when the query is queued and never changed.
    pub origin_block_id: Option<BlockId>,
}

/// An agent query to queue: its SQL block, the engine its query is to run
/// on when that is known, and its attribution, a JSON object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAgentQuery {
    /// The SQL block to create.
    pub sql: SqlBlock,
    /// The engine its query is to run on, if one was chosen.
    pub route: Option<Engine>,
    /// Who asked for it, as the JSON object to keep with the query.
    pub attribution: Value,
    /// The Agent block of the query's session whose MCP server made it, if
    /// one did.
    pub origin_block_id: Option<BlockId>,
}

/// What queueing an agent query committed: its new SQL block, as it stands
/// after the query was queued, and the query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentQuery {
    /// The new SQL block, in [`BlockLifecycle::Queued`].
    pub block: Block,
    /// The new query, in [`ExecutionState::Queued`], with its attribution.
    pub query: Query,
}

/// The result of a query, kept as a file outside the database and recorded
/// here with its metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    /// Its ID, minted when it was recorded and never reused.
    pub id: ArtifactId,
    /// The workspace it belongs to.
    pub workspace_id: WorkspaceId,
    /// The query that produced it.
    pub query_id: QueryId,
    /// The Table block that shows it.
    pub block_id: BlockId,
    /// The media type of its file.
    pub content_type: String,
    /// Where its file is, relative to the state directory.
    pub relative_path: String,
    /// Its schema, as the JSON the daemon described it with.
    pub schema: Value,
    /// How many rows it holds: the sum of `batch_rows`.
    pub row_count: u64,
    /// The size of its file in bytes.
    pub byte_size: u64,
    /// How many rows each record batch of its file holds, in file order.
    pub batch_rows: Vec<u64>,
    /// Whether a cap stopped the result before its end.
    pub truncated: bool,
    /// Its retention policy.
    pub retention: String,
    /// Where its rows came from, without any credential.
    pub provenance: Value,
    /// How the query that produced it ran.
    pub execution: Value,
    /// When it was recorded, in Unix milliseconds.
    pub created_at: i64,
    /// The attribution of the query that produced it, copied from the query
    /// when it was recorded; `None` when the query had none.
    pub attribution: Option<Value>,
    /// The Agent block whose MCP server made the query that produced it,
    /// copied from the query when it was recorded; `None` when the query had
    /// none.
    pub origin_block_id: Option<BlockId>,
}

/// An artifact to record with the completion of its query: its file is
/// written, synced and renamed into place before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewArtifact {
    /// The media type of its file.
    pub content_type: String,
    /// Where its file is, relative to the state directory; no other artifact
    /// may have it.
    pub relative_path: String,
    /// Its schema, as JSON.
    pub schema: Value,
    /// Its columns, in order, as the Table block shows them.
    pub columns: Vec<TableColumn>,
    /// The size of its file in bytes.
    pub byte_size: u64,
    /// How many rows each record batch of its file holds, in file order.
    pub batch_rows: Vec<u64>,
    /// Whether a cap stopped the result before its end.
    pub truncated: bool,
    /// Its retention policy.
    pub retention: String,
    /// Where its rows came from, without any credential.
    pub provenance: Value,
    /// How the query that produced it ran.
    pub execution: Value,
}

impl NewArtifact {
    /// How many rows it holds: the sum of `batch_rows`.
    pub fn row_count(&self) -> u64 {
        self.batch_rows
            .iter()
            .fold(0_u64, |total, rows| total.saturating_add(*rows))
    }
}

/// What completing a query committed: the query, completed, the artifact it
/// produced and the Table block that shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryCompletion {
    /// The query, in [`ExecutionState::Completed`].
    pub query: Query,
    /// The artifact of its result.
    pub artifact: Artifact,
    /// The new Table block that shows the artifact.
    pub table_block: Block,
}

/// What a state transition did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventKind {
    /// A workspace was created; its payload has its `name`.
    WorkspaceCreated,
    /// A workspace was renamed; its payload has the name `from` and `to`.
    WorkspaceRenamed,
    /// A session was created; its payload is empty.
    SessionCreated,
    /// A session was closed; its payload is empty.
    SessionClosed,
    /// A block was created; its payload has its `session_id`, `block_type`,
    /// `lifecycle` and `version`.
    BlockCreated,
    /// A block's configuration changed; its payload has the new `version`.
    BlockConfigUpdated,
    /// A block's lifecycle state changed; its payload has the state `from`
    /// and `to` and the new `version`.
    BlockStateChanged,
    /// A source was registered; its payload has its `name` and `kind`.
    SourceRegistered,
    /// A source was removed; its payload has its `name` and `kind`.
    SourceRemoved,
    /// A discovery run on a source was recorded; its payload has the graph
    /// `revision` it recorded and the counts of `tables` and
    /// `relationships`.
    SourceDiscovered,
    /// A query was queued on an SQL block; its payload has its `block_id`,
    /// `session_id` and `state`, and the block's `block_lifecycle` and
    /// `block_version` after the transaction.
    QueryQueued,
    /// A query started running; its payload has its `block_id`, the state
    /// `from` and the new `state`, and the block's `block_lifecycle` and
    /// `block_version` after the transaction, which only the block's most
    /// recent query moves.
    QueryRunning,
    /// A query completed; its payload has what [`EventKind::QueryRunning`]
    /// has, plus the `artifact_id` and `table_block_id` it produced and the
    /// `row_count` of its result.
    QueryCompleted,
    /// A query failed; its payload has what [`EventKind::QueryRunning`]
    /// has, plus the `error_code`.
    QueryFailed,
    /// A query was cancelled; its payload has what
    /// [`EventKind::QueryRunning`] has.
    QueryCancelled,
    /// A query was interrupted by a stop of the daemon; its payload has what
    /// [`EventKind::QueryRunning`] has.
    QueryInterrupted,
    /// An artifact was recorded; its payload has its `query_id`, the
    /// `block_id` of the Table block that shows it, its `row_count`,
    /// `byte_size` and whether it is `truncated`, and the `origin_block_id`
    /// of an artifact whose query an Agent block made.
    ArtifactCreated,
    /// An artifact was deleted; its payload has its `query_id`, the
    /// `block_id` of its Table block with the block's new `block_version`,
    /// and the `byte_size` it freed.
    ArtifactDeleted,
    /// An approval was requested; its payload has the `approval` as it
    /// was requested, pending, in its form on the wire.
    ApprovalRequested,
    /// An approval was approved; its payload has the `approval` as it is
    /// after the decision, with its decider.
    ApprovalApproved,
    /// An approval was denied, by a person or by its timeout; its payload
    /// has the `approval` as it is after the decision, with its decider.
    ApprovalDenied,
    /// A terminal's process ended and was reaped; its payload has the
    /// terminal's `state`, `exit_status` (the JSON object `{kind, code}` or
    /// `{kind, signal}`), `exit_reason` and final `output_offset`, and its
    /// block's `block_lifecycle` and `block_version` after the transaction.
    TerminalExited,
    /// A stop of the daemon ended a terminal; its payload has what
    /// [`EventKind::TerminalExited`] has, `exit_status` null when the daemon
    /// did not see the process end.
    TerminalInterrupted,
    /// A terminal took a new size; its payload has its `rows` and `cols`.
    TerminalResized,
    /// An Agent block started a turn; its payload has the state it left as
    /// `from`, its `state` and its block's `block_lifecycle` and
    /// `block_version` after the transaction.
    AgentTurnStarted,
    /// An item was appended to an Agent block's transcript; its payload has
    /// the `item` in its form on the wire.
    AgentItemAppended,
    /// The Claude Code session ID of an Agent block was recorded; its
    /// payload has the `claude_code_session_id`.
    AgentSessionRecorded,
    /// An Agent block's turn ended; its payload has `from`, `state`,
    /// `state_reason`, the turn's `result` or null, `block_lifecycle` and
    /// `block_version`.
    AgentTurnEnded,
    /// A stop of the daemon ended an Agent block's turn; its payload has
    /// `from`, `state`, `state_reason`, `block_lifecycle` and
    /// `block_version`.
    AgentInterrupted,
}

impl EventKind {
    /// Every kind, in declaration order.
    pub const ALL: [Self; 29] = [
        Self::WorkspaceCreated,
        Self::WorkspaceRenamed,
        Self::SessionCreated,
        Self::SessionClosed,
        Self::BlockCreated,
        Self::BlockConfigUpdated,
        Self::BlockStateChanged,
        Self::SourceRegistered,
        Self::SourceRemoved,
        Self::SourceDiscovered,
        Self::QueryQueued,
        Self::QueryRunning,
        Self::QueryCompleted,
        Self::QueryFailed,
        Self::QueryCancelled,
        Self::QueryInterrupted,
        Self::ArtifactCreated,
        Self::ArtifactDeleted,
        Self::ApprovalRequested,
        Self::ApprovalApproved,
        Self::ApprovalDenied,
        Self::TerminalExited,
        Self::TerminalInterrupted,
        Self::TerminalResized,
        Self::AgentTurnStarted,
        Self::AgentItemAppended,
        Self::AgentSessionRecorded,
        Self::AgentTurnEnded,
        Self::AgentInterrupted,
    ];

    /// The kind as the store writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WorkspaceCreated => "workspace.created",
            Self::WorkspaceRenamed => "workspace.renamed",
            Self::SessionCreated => "session.created",
            Self::SessionClosed => "session.closed",
            Self::BlockCreated => "block.created",
            Self::BlockConfigUpdated => "block.config_updated",
            Self::BlockStateChanged => "block.state_changed",
            Self::SourceRegistered => "source.registered",
            Self::SourceRemoved => "source.removed",
            Self::SourceDiscovered => "source.discovered",
            Self::QueryQueued => "query.queued",
            Self::QueryRunning => "query.running",
            Self::QueryCompleted => "query.completed",
            Self::QueryFailed => "query.failed",
            Self::QueryCancelled => "query.cancelled",
            Self::QueryInterrupted => "query.interrupted",
            Self::ArtifactCreated => "artifact.created",
            Self::ArtifactDeleted => "artifact.deleted",
            Self::ApprovalRequested => "approval.requested",
            Self::ApprovalApproved => "approval.approved",
            Self::ApprovalDenied => "approval.denied",
            Self::TerminalExited => "terminal.exited",
            Self::TerminalInterrupted => "terminal.interrupted",
            Self::TerminalResized => "terminal.resized",
            Self::AgentTurnStarted => "agent.turn_started",
            Self::AgentItemAppended => "agent.item_appended",
            Self::AgentSessionRecorded => "agent.session_recorded",
            Self::AgentTurnEnded => "agent.turn_ended",
            Self::AgentInterrupted => "agent.interrupted",
        }
    }

    /// The kind of the event of a query entering `state`.
    pub fn of_query_state(state: ExecutionState) -> Self {
        match state {
            ExecutionState::Queued => Self::QueryQueued,
            ExecutionState::Running => Self::QueryRunning,
            ExecutionState::Completed => Self::QueryCompleted,
            ExecutionState::Failed => Self::QueryFailed,
            ExecutionState::Cancelled => Self::QueryCancelled,
            ExecutionState::Interrupted => Self::QueryInterrupted,
        }
    }

    /// The kind the store wrote as `text`.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == text)
    }
}

impl fmt::Display for EventKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The record of one state transition of a workspace or of what it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// Its ID.
    pub id: EventId,
    /// The workspace whose sequence it belongs to.
    pub workspace_id: WorkspaceId,
    /// Its sequence number in its workspace: 1 for the workspace's first
    /// event, one more for each next one.
    pub seq: u64,
    /// What the transition did.
    pub kind: EventKind,
    /// The ID of the workspace, session, block, source, query, artifact,
    /// approval, terminal or Agent block the transition changed; a
    /// terminal's and an Agent block's ID is its block's.
    pub subject_id: String,
    /// The details of the transition, a small JSON object.
    pub payload: Value,
    /// When it was recorded, in Unix milliseconds.
    pub recorded_at: i64,
}

/// What a write committed: the record as it stands after the write, and the
/// events of its state changes.
///
/// Every write records one event, except completing a query, which records
/// three in one transaction, and queueing an agent query, which records two,
/// each with consecutive sequence numbers.
/// `event` is the last of `events`, so its sequence number is the position
/// of the whole write.
/// Both are empty only when the write changed nothing, such as a rename to
/// the same name or setting a block's state to the one it has; such a write
/// commits nothing and records no event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Committed<T> {
    /// The record after the write.
    pub record: T,
    /// The last event the write recorded, if it recorded one.
    pub event: Option<Event>,
    /// Every event the write recorded, in sequence order.
    pub events: Vec<Event>,
}

impl<T> Committed<T> {
    /// A write that recorded the one event `event`.
    pub(super) fn one(record: T, event: Event) -> Self {
        Self::many(record, vec![event])
    }

    /// A write that recorded `events`, in sequence order.
    pub(super) fn many(record: T, events: Vec<Event>) -> Self {
        Self {
            record,
            event: events.last().cloned(),
            events,
        }
    }

    /// A write that changed nothing and recorded no event.
    pub(super) fn unchanged(record: T) -> Self {
        Self {
            record,
            event: None,
            events: Vec::new(),
        }
    }
}

/// What a keyed write returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyedWrite<T> {
    /// This call made the write and stored `response` under its key, in the
    /// same transaction.
    Applied {
        /// What the write committed.
        committed: Committed<T>,
        /// The response rendered from `committed` and stored under the key.
        response: String,
    },
    /// An earlier call with the same key and the same request fingerprint
    /// made the write; this call changed nothing.
    Replayed {
        /// The response the earlier call stored.
        response: String,
    },
}

impl<T> KeyedWrite<T> {
    /// The response of the key: the one this call stored, or the one an
    /// earlier call stored.
    pub fn response(&self) -> &str {
        match self {
            Self::Applied { response, .. } | Self::Replayed { response } => response,
        }
    }
}

/// A workspace with its sessions, blocks, sources, queries and artifacts,
/// read in one read transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// The workspace; its `last_seq` is the sequence number the snapshot
    /// reflects.
    pub workspace: Workspace,
    /// Every session of the workspace, open and closed, in the order they
    /// were created.
    pub sessions: Vec<Session>,
    /// Every block of the workspace, its SQL and Table blocks, its
    /// terminals' blocks, of type [`BlockType::Terminal`], and its Agent
    /// blocks' blocks, of type [`BlockType::Agent`], in the order they were
    /// created: by creation time, and of two created in the same
    /// millisecond, in the order their IDs were minted.
    pub blocks: Vec<Block>,
    /// Every source registered in the workspace and not removed, in the
    /// order they were registered.
    pub sources: Vec<Source>,
    /// Every query of the workspace, in the order they were queued.
    pub queries: Vec<Query>,
    /// Every artifact of the workspace that was not deleted, in the order
    /// they were recorded.
    pub artifacts: Vec<Artifact>,
}

impl Snapshot {
    /// The sequence number the snapshot reflects: every event up to it, and
    /// none after it.
    pub fn seq(&self) -> u64 {
        self.workspace.last_seq
    }
}

/// The events of a workspace after a cursor, as one read transaction saw
/// them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventsAfter {
    /// Every retained event after the cursor, in order, up to the limit.
    Events {
        /// The events with a sequence number above the cursor, in order,
        /// without a gap; at most the limit that was asked for.
        events: Vec<Event>,
        /// The sequence number of the oldest event the store still holds;
        /// one above `latest` when it holds none.
        first_retained: u64,
        /// The sequence number of the workspace's latest event.
        latest: u64,
    },
    /// The cursor is older than the retained range: events right after it
    /// were pruned, so the events from it cannot be read without a gap.
    TooOld {
        /// The cursor that was asked for.
        after: u64,
        /// The sequence number of the oldest event the store still holds.
        first_retained: u64,
        /// The sequence number of the workspace's latest event.
        latest: u64,
    },
}

/// The name of `engine` on the wire and in the store.
pub(crate) fn engine_name(engine: Engine) -> &'static str {
    match engine {
        Engine::Sqlite => "sqlite",
        Engine::DuckDb => "duckdb",
        Engine::Postgres => "postgres",
    }
}

/// The engine named `name` on the wire or in the store.
pub(crate) fn engine_from_name(name: &str) -> Option<Engine> {
    [Engine::Sqlite, Engine::DuckDb, Engine::Postgres]
        .into_iter()
        .find(|engine| engine_name(*engine) == name)
}

fn required_string<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    object
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("`{key}` is not a string"))
}

fn optional_string<'a>(
    object: &'a Map<String, Value>,
    key: &str,
) -> Result<Option<&'a str>, String> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(format!("`{key}` is neither a string nor null")),
    }
}

fn required_strings(object: &Map<String, Value>, key: &str) -> Result<Vec<String>, String> {
    object
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("`{key}` is not a JSON array"))?
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("an item of `{key}` is not a string"))
        })
        .collect()
}

fn optional_bool(object: &Map<String, Value>, key: &str) -> Result<Option<bool>, String> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_bool()
            .map(Some)
            .ok_or_else(|| format!("`{key}` is neither a boolean nor null")),
    }
}

fn optional_u64(object: &Map<String, Value>, key: &str) -> Result<Option<u64>, String> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("`{key}` is neither a whole number nor null")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sql() -> BlockConfig {
        BlockConfig::Sql(SqlBlock {
            statement: "SELECT 1".to_owned(),
            source_id: Some(SourceId::mint().unwrap()),
            route: Some(Engine::DuckDb),
            limits: BlockLimits {
                max_rows: Some(10),
                max_batch_rows: None,
                statement_timeout_ms: Some(500),
            },
        })
    }

    fn table() -> BlockConfig {
        BlockConfig::Table(TableBlock {
            artifact_id: ArtifactId::mint().unwrap(),
            schema: vec![TableColumn {
                name: "id".to_owned(),
                data_type: "Int64".to_owned(),
            }],
            row_count: Some(3),
            artifact_available: true,
        })
    }

    #[test]
    fn an_agent_configuration_is_empty() {
        assert_eq!(BlockConfig::Agent.to_value(), json!({}));
        assert_eq!(
            BlockConfig::from_json(BlockType::Agent, "{}").unwrap(),
            BlockConfig::Agent
        );
        assert!(BlockConfig::from_json(BlockType::Agent, &sql().to_json()).is_err());
        assert!(BlockConfig::from_json(BlockType::Agent, "[]").is_err());
        assert_eq!(BlockConfig::Agent.block_type(), BlockType::Agent);
        assert_eq!(BlockLifecycle::parse("idle"), Some(BlockLifecycle::Idle));
    }

    fn terminal() -> BlockConfig {
        BlockConfig::Terminal(TerminalBlock {
            command: "/bin/sh".to_owned(),
            args: vec!["-c".to_owned(), "top".to_owned()],
            working_directory: "/home/ada".to_owned(),
            env_names: vec!["PATH".to_owned(), "LANG".to_owned()],
            scrollback_max_bytes: 65_536,
        })
    }

    #[test]
    fn configurations_round_trip_through_json() {
        for config in [sql(), table(), terminal()] {
            let text = config.to_json();
            assert_eq!(
                BlockConfig::from_json(config.block_type(), &text).unwrap(),
                config
            );
        }
    }

    #[test]
    fn a_configuration_of_another_type_is_refused() {
        assert!(BlockConfig::from_json(BlockType::Table, &sql().to_json()).is_err());
        assert!(BlockConfig::from_json(BlockType::Sql, &table().to_json()).is_err());
        assert!(BlockConfig::from_json(BlockType::Terminal, &sql().to_json()).is_err());
        assert!(BlockConfig::from_json(BlockType::Table, &terminal().to_json()).is_err());
        assert!(
            BlockConfig::from_json(
                BlockType::Terminal,
                r#"{"command": "sh", "args": [1], "working_directory": "/",
                    "env_names": [], "scrollback_max_bytes": 1}"#
            )
            .is_err()
        );
        assert!(BlockConfig::from_json(BlockType::Sql, "[]").is_err());
        assert!(BlockConfig::from_json(BlockType::Sql, "not json").is_err());
        assert!(
            BlockConfig::from_json(BlockType::Sql, r#"{"statement": "x", "route": "oracle"}"#)
                .is_err()
        );
    }

    #[test]
    fn stored_names_parse_back() {
        for kind in EventKind::ALL {
            assert_eq!(EventKind::parse(kind.as_str()), Some(kind));
        }
        for state in BlockLifecycle::ALL {
            assert_eq!(BlockLifecycle::parse(state.as_str()), Some(state));
        }
        for block_type in BlockType::ALL {
            assert_eq!(BlockType::parse(block_type.as_str()), Some(block_type));
        }
        for kind in SourceKind::ALL {
            assert_eq!(SourceKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(SourceKind::parse("mysql"), None);
        for state in [SessionState::Open, SessionState::Closed] {
            assert_eq!(SessionState::parse(state.as_str()), Some(state));
        }
        assert_eq!(BlockType::parse("chart"), None);
        for state in ExecutionState::ALL {
            assert_eq!(ExecutionState::parse(state.as_str()), Some(state));
            assert_eq!(state.block_lifecycle().as_str(), state.as_str());
            assert_eq!(
                EventKind::of_query_state(state).as_str(),
                format!("query.{state}")
            );
        }
        assert_eq!(ExecutionState::parse("paused"), None);
    }

    #[test]
    fn the_event_kinds_are_the_protocol_event_types_in_order() {
        let known = noetaxis_protocol::EventType::KNOWN;
        let types: Vec<&str> = known.iter().map(|event_type| event_type.as_str()).collect();
        let kinds: Vec<&str> = EventKind::ALL.iter().map(|kind| kind.as_str()).collect();
        assert_eq!(kinds, types);
    }

    #[test]
    fn a_table_configuration_without_availability_reads_as_available() {
        let BlockConfig::Table(mut stored) = table() else {
            panic!("expected a table configuration");
        };
        let mut value = BlockConfig::Table(stored.clone()).to_value();
        value.as_object_mut().unwrap().remove("artifact_available");
        let read = BlockConfig::from_json(BlockType::Table, &value.to_string()).unwrap();
        assert_eq!(read, BlockConfig::Table(stored.clone()));

        stored.artifact_available = false;
        let config = BlockConfig::Table(stored);
        assert_eq!(
            BlockConfig::from_json(BlockType::Table, &config.to_json()).unwrap(),
            config
        );
    }

    #[test]
    fn the_transition_table_allows_exactly_the_documented_moves() {
        use ExecutionState::{Cancelled, Completed, Failed, Interrupted, Queued, Running};
        let allowed = [
            (Queued, Running),
            (Queued, Failed),
            (Queued, Cancelled),
            (Queued, Interrupted),
            (Running, Completed),
            (Running, Failed),
            (Running, Cancelled),
            (Running, Interrupted),
        ];
        for from in ExecutionState::ALL {
            for to in ExecutionState::ALL {
                assert_eq!(
                    from.can_move_to(to),
                    allowed.contains(&(from, to)),
                    "{from} -> {to}"
                );
            }
            // A terminal state has no way out, and only those have none.
            assert_eq!(
                from.is_terminal(),
                ExecutionState::ALL.iter().all(|to| !from.can_move_to(*to)),
                "{from}"
            );
        }
    }
}
