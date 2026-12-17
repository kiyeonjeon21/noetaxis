//! The records the store keeps, workspaces, sessions, blocks, sources and
//! events, and how a block's configuration is written as JSON in the
//! `config` column and read back.
//!
//! Every text a record is stored as is checked when it is read: an unknown
//! block type, lifecycle state, session state, source kind or event kind, a
//! malformed ID, a source credential reference that is not JSON or a
//! configuration that does not fit the block's type is reported as a corrupt
//! store, never guessed at.

use std::fmt;

use noetaxis_core::Engine;
use serde_json::{Map, Value, json};

use crate::id::{ArtifactId, BlockId, EventId, SessionId, SourceId, WorkspaceId};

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
}

impl BlockType {
    /// The type as the store writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sql => "sql",
            Self::Table => "table",
        }
    }

    /// The type the store wrote as `text`.
    pub fn parse(text: &str) -> Option<Self> {
        [Self::Sql, Self::Table]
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
/// A new block is [`BlockLifecycle::Draft`]; this milestone records any move
/// between states and enforces no order among them.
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
    /// Was running when the daemon stopped.
    Interrupted,
}

impl BlockLifecycle {
    /// Every state, in declaration order.
    pub const ALL: [Self; 7] = [
        Self::Draft,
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
            Self::Draft => "draft",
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
}

/// The configuration of a block; its variant is the block's type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockConfig {
    /// An SQL block.
    Sql(SqlBlock),
    /// A table block.
    Table(TableBlock),
}

impl BlockConfig {
    /// The type of block this configuration belongs to.
    pub fn block_type(&self) -> BlockType {
        match self {
            Self::Sql(_) => BlockType::Sql,
            Self::Table(_) => BlockType::Table,
        }
    }

    /// The registered source the block reads, if any.
    pub(super) fn source_id(&self) -> Option<&str> {
        match self {
            Self::Sql(sql) => sql.source_id.as_ref().map(SourceId::as_str),
            Self::Table(_) => None,
        }
    }

    /// The artifact the block shows, if any.
    pub(super) fn artifact_id(&self) -> Option<&str> {
        match self {
            Self::Sql(_) => None,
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
            }),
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
                }))
            }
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
}

impl EventKind {
    /// Every kind, in declaration order.
    pub const ALL: [Self; 10] = [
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
    /// The ID of the workspace, session, block or source the transition
    /// changed.
    pub subject_id: String,
    /// The details of the transition, a small JSON object.
    pub payload: Value,
    /// When it was recorded, in Unix milliseconds.
    pub recorded_at: i64,
}

/// What a write committed: the record as it stands after the write, and the
/// event of its transition.
///
/// `event` is `None` only when the write changed nothing, such as a rename to
/// the same name or setting a block's state to the one it has; such a write
/// commits nothing and records no event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Committed<T> {
    /// The record after the write.
    pub record: T,
    /// The event of the transition, if there was one.
    pub event: Option<Event>,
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

/// A workspace with its sessions, blocks and sources, read in one read
/// transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// The workspace; its `last_seq` is the sequence number the snapshot
    /// reflects.
    pub workspace: Workspace,
    /// Every session of the workspace, open and closed, in the order they
    /// were created.
    pub sessions: Vec<Session>,
    /// Every block of the workspace, in the order they were created.
    pub blocks: Vec<Block>,
    /// Every source registered in the workspace and not removed, in the
    /// order they were registered.
    pub sources: Vec<Source>,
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

fn engine_name(engine: Engine) -> &'static str {
    match engine {
        Engine::Sqlite => "sqlite",
        Engine::DuckDb => "duckdb",
        Engine::Postgres => "postgres",
    }
}

fn engine_from_name(name: &str) -> Option<Engine> {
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
        })
    }

    #[test]
    fn configurations_round_trip_through_json() {
        for config in [sql(), table()] {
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
        for block_type in [BlockType::Sql, BlockType::Table] {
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
    }
}
