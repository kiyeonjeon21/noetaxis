//! The records and the request and response bodies of the HTTP side of the
//! protocol.
//!
//! IDs are the daemon's opaque strings (`ws_...`, `ses_...`, `blk_...`,
//! `src_...`, `qry_...`, `art_...`, `dev_...`, `apr_...`), sent and compared
//! as given; a client never builds or interprets one.
//! Times are Unix milliseconds.
//! Every mutating request carries an [`IdempotencyKey`] in the
//! [`IDEMPOTENCY_KEY_HEADER`](crate::local::IDEMPOTENCY_KEY_HEADER) header,
//! except enrolling and revoking a device, whose paths in
//! [`remote`](crate::remote) say why.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::agent::BoundedText;
use crate::error::{ErrorBody, ErrorCode};

/// A workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspace {
    /// Its `ws_` ID.
    pub id: String,
    /// Its display name; several workspaces may share one.
    pub name: String,
    /// When it was created.
    pub created_at: i64,
    /// When its name last changed.
    pub updated_at: i64,
    /// The sequence number of its latest event.
    pub last_seq: u64,
}

/// Whether a session is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// Open.
    Open,
    /// Closed by an explicit close; it stays listed.
    Closed,
}

/// A session of a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    /// Its `ses_` ID.
    pub id: String,
    /// The workspace it belongs to.
    pub workspace_id: String,
    /// Whether it is open or closed.
    pub state: SessionState,
    /// When it was created.
    pub created_at: i64,
    /// When it was closed, if it is closed.
    #[serde(default)]
    pub closed_at: Option<i64>,
}

/// A block of a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Block {
    /// Its `blk_` ID.
    pub id: String,
    /// The workspace it belongs to.
    pub workspace_id: String,
    /// The session it was created in.
    pub session_id: String,
    /// Its type, fixed at creation: `sql`, `table`, `terminal` or `agent`.
    #[serde(rename = "type")]
    pub block_type: String,
    /// Its configuration, a JSON object whose keys its type defines.
    pub config: Value,
    /// Its lifecycle state: `draft`, `queued`, `running`, `completed`,
    /// `failed`, `cancelled` or `interrupted`, for a `terminal` block
    /// its [`TerminalState`](crate::terminal::TerminalState), `running`,
    /// `exited` or `interrupted`, and for an `agent` block its
    /// [`AgentState`](crate::agent::AgentState), `running`, `idle`, `failed`
    /// or `interrupted`.
    pub lifecycle: String,
    /// Its version: 1 at creation, one more for every change.
    pub version: u64,
    /// When it was created.
    pub created_at: i64,
    /// When it last changed.
    pub updated_at: i64,
}

/// A data source registered in a workspace.
///
/// It never holds a secret: its location is free of any password and its
/// credential is a reference to where the daemon reads one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    /// Its `src_` ID.
    pub id: String,
    /// The workspace it belongs to for its whole life.
    pub workspace_id: String,
    /// Its name, unique among the workspace's sources.
    pub name: String,
    /// Its kind: `sqlite`, `duckdb`, `csv`, `parquet`, `json` or `postgres`.
    pub kind: String,
    /// Where it is: an absolute file or directory path, or a PostgreSQL URL
    /// without a password.
    pub location: String,
    /// Where the daemon reads its password, if it needs one.
    #[serde(default)]
    pub credential: Option<CredentialRef>,
    /// When it was registered.
    pub created_at: i64,
    /// When it last changed.
    pub updated_at: i64,
}

/// Where the daemon reads a source's password: a reference, never the
/// password itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CredentialRef {
    /// An environment variable of the daemon, read when it connects.
    Env {
        /// The variable's name.
        name: String,
    },
    /// A file only its owner can read, read when the daemon connects.
    File {
        /// The file's absolute path.
        path: String,
    },
    /// The daemon's secret backend, which holds the password the client
    /// supplied at registration.
    Stored {
        /// The backend that holds it: `keychain` or `file`.
        backend: String,
    },
    /// A reference type this crate does not know.
    #[serde(other)]
    Unknown,
}

/// The credential a client supplies when it registers a source.
///
/// The `env` and `file` forms are references the daemon keeps as given; the
/// `password` form carries the password itself, which the daemon moves to its
/// secret backend and keeps only a [`CredentialRef::Stored`] reference to.
/// Its [`Debug`](fmt::Debug) never shows the password.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SourceCredential {
    /// An environment variable of the daemon, read when it connects.
    Env {
        /// The variable's name.
        name: String,
    },
    /// A file only its owner can read, read when the daemon connects.
    File {
        /// The file's absolute path.
        path: String,
    },
    /// The password itself.
    Password {
        /// The password.
        value: String,
    },
}

impl fmt::Debug for SourceCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Env { name } => f.debug_struct("Env").field("name", name).finish(),
            Self::File { path } => f.debug_struct("File").field("path", path).finish(),
            Self::Password { .. } => f
                .debug_struct("Password")
                .field("value", &Redacted)
                .finish(),
        }
    }
}

/// What a [`Debug`](fmt::Debug) shows in place of a value that may hold a
/// secret.
struct Redacted;

impl fmt::Debug for Redacted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// The body of registering a source.
///
/// Its [`Debug`](fmt::Debug) shows a URL location as `[REDACTED]`, since a
/// client may send a PostgreSQL URL with a password in it, and the credential
/// as [`SourceCredential`] shows it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterSourceRequest {
    /// Its name, not empty and unique among the workspace's sources.
    pub name: String,
    /// Its kind: `sqlite`, `duckdb`, `csv`, `parquet`, `json` or `postgres`.
    pub kind: String,
    /// Where it is: an absolute file or directory path, or a PostgreSQL URL.
    pub location: String,
    /// Its credential, if it needs one beyond what the location says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<SourceCredential>,
}

impl fmt::Debug for RegisterSourceRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let location: &dyn fmt::Debug = if self.location.contains("://") {
            &Redacted
        } else {
            &self.location
        };
        f.debug_struct("RegisterSourceRequest")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("location", location)
            .field("credential", &self.credential)
            .finish()
    }
}

/// The answer to registering a source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterSourceResponse {
    /// The new source.
    pub source: Source,
    /// The sequence number of its `source.registered` event.
    pub seq: u64,
}

/// The answer to listing the sources of a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListSourcesResponse {
    /// Its sources, in the order they were registered.
    pub sources: Vec<Source>,
}

/// One table of a source's graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphTable {
    /// The schema it is in, `main` for a source without schemas.
    pub schema: String,
    /// Its name.
    pub name: String,
}

/// One end of a relationship: a column of a table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphEndpoint {
    /// The schema of the table.
    pub schema: String,
    /// The table's name.
    pub table: String,
    /// The column's name.
    pub column: String,
}

/// One relationship of a source's graph, from a referencing column to the
/// key column it refers to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphRelationship {
    /// Its key, `from_table.from_column->to_table.to_column`.
    pub key: String,
    /// The referencing column.
    pub from: GraphEndpoint,
    /// The referenced key column.
    pub to: GraphEndpoint,
    /// How discovery found it: `declared` by the source or `inferred`.
    pub kind: String,
    /// Where it stands: `declared`, `inferred` or `approved`.
    pub status: String,
    /// Discovery's confidence, from 0 to 100, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<u32>,
}

/// The tables and relationships of a source's latest recorded discovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceGraph {
    /// The number of the recorded revision, 1 for the first discovery.
    pub revision: u64,
    /// Its tables.
    pub tables: Vec<GraphTable>,
    /// Its relationships.
    pub relationships: Vec<GraphRelationship>,
}

/// The answer to showing a source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShowSourceResponse {
    /// The source.
    pub source: Source,
    /// Its latest recorded discovery, absent before the first one.
    #[serde(default)]
    pub graph: Option<SourceGraph>,
}

/// The answer to removing a source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoveSourceResponse {
    /// The source as it was before the removal.
    pub source: Source,
    /// The sequence number of its `source.removed` event.
    pub seq: u64,
}

/// The body of discovering a source; it has no field in version 1.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoverSourceRequest {}

/// The answer to discovering a source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoverSourceResponse {
    /// The source discovered.
    pub source_id: String,
    /// The number of the revision the discovery recorded.
    pub revision: u64,
    /// How many tables it recorded.
    pub tables: u64,
    /// How many relationships it recorded.
    pub relationships: u64,
    /// The sequence number of its `source.discovered` event.
    pub seq: u64,
}

/// A constraint a column of a source's schema carries, as discovery recorded
/// it: a foreign key the source declares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnConstraint {
    /// What it is: `foreign_key`.
    #[serde(rename = "type")]
    pub constraint_type: String,
    /// The constraint's name in the source, when the source names it.
    #[serde(default)]
    pub name: Option<String>,
    /// The key column it refers to.
    pub references: GraphEndpoint,
}

/// One column of a table of a source's schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaColumn {
    /// Its name.
    pub name: String,
    /// Its type as the source declares it, such as `INTEGER` or `text`; null
    /// when the source declares none.
    #[serde(default)]
    pub declared_type: Option<String>,
    /// Whether it may hold nulls; null when the metadata does not say.
    #[serde(default)]
    pub nullable: Option<bool>,
    /// Its position in the table, from 0; null when the metadata does not
    /// say.
    #[serde(default)]
    pub ordinal: Option<u64>,
    /// The constraints recorded on it, in the order recorded.
    #[serde(default)]
    pub constraints: Vec<ColumnConstraint>,
}

/// One table of a source's schema, with its columns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaTable {
    /// The schema it is in, `main` for a source without schemas.
    pub schema: String,
    /// Its name.
    pub name: String,
    /// How many rows profiling counted; null when it could not count them.
    #[serde(default)]
    pub row_count: Option<u64>,
    /// Its columns, in the order recorded.
    pub columns: Vec<SchemaColumn>,
}

/// The answer to reading the schema of a source: the tables and columns of
/// its latest recorded discovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSchemaResponse {
    /// The source.
    pub source_id: String,
    /// The number of the recorded revision it reads.
    pub revision: u64,
    /// Its tables, in the order recorded.
    pub tables: Vec<SchemaTable>,
}

/// A dimension of an entity of a semantic model: a column to group or
/// filter by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticDimension {
    /// Its name.
    pub name: String,
    /// The column it is derived from.
    pub column: String,
    /// `categorical` or `time`.
    pub kind: String,
    /// The rollup grain of a time dimension, `day`; null for a categorical
    /// one.
    #[serde(default)]
    pub grain: Option<String>,
    /// The values of a column with few distinct values; null otherwise.
    #[serde(default)]
    pub values: Option<Vec<String>>,
    /// A description, set only by a glossary; null otherwise.
    #[serde(default)]
    pub description: Option<String>,
    /// Other words for it, set only by a glossary.
    #[serde(default)]
    pub synonyms: Vec<String>,
}

/// A measure of an entity of a semantic model: a named aggregation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticMeasure {
    /// Its name.
    pub name: String,
    /// Its aggregation, `count` or `sum`.
    pub agg: String,
    /// The summed column; null for a count.
    #[serde(default)]
    pub column: Option<String>,
    /// The table it is counted once per row of.
    pub grain: String,
    /// A description, set only by a glossary; null otherwise.
    #[serde(default)]
    pub description: Option<String>,
    /// Other words for it, set only by a glossary.
    #[serde(default)]
    pub synonyms: Vec<String>,
}

/// An entity of a semantic model: one table, with its dimensions, measures
/// and associations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticEntity {
    /// Its name.
    pub name: String,
    /// The bare name of the table it describes.
    pub table: String,
    /// A description, set only by a glossary; null otherwise.
    #[serde(default)]
    pub description: Option<String>,
    /// Other words for it.
    #[serde(default)]
    pub synonyms: Vec<String>,
    /// Its dimensions.
    pub dimensions: Vec<SemanticDimension>,
    /// Its measures.
    pub measures: Vec<SemanticMeasure>,
    /// The entities it belongs to.
    #[serde(default)]
    pub belongs_to: Vec<String>,
    /// The entities it has many of.
    #[serde(default)]
    pub has_many: Vec<String>,
    /// The entities it has one of.
    #[serde(default)]
    pub has_one: Vec<String>,
}

/// The answer to reading the semantic model of a source, as its latest
/// recorded discovery built it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticModelResponse {
    /// The source.
    pub source_id: String,
    /// The number of the recorded revision it reads.
    pub revision: u64,
    /// Its entities, in model order.
    pub entities: Vec<SemanticEntity>,
}

/// The most matches a term resolution answers when its request has no
/// `limit`.
pub const DEFAULT_TERM_MATCHES: u64 = 5;

/// The most matches a term resolution answers; a larger `limit` is read as
/// this.
pub const MAX_TERM_MATCHES: u64 = 50;

/// The body of resolving a term against a source's semantic model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolveTermsRequest {
    /// The words to resolve, not empty.
    pub query: String,
    /// The most matches to answer, at least 1; absent,
    /// [`DEFAULT_TERM_MATCHES`], and at most [`MAX_TERM_MATCHES`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
}

/// What a resolved term points at in the semantic model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermTarget {
    /// The entity.
    pub entity: String,
    /// The bare name of the entity's table.
    pub table: String,
    /// The column of a dimension; null otherwise.
    #[serde(default)]
    pub column: Option<String>,
    /// The measure; null otherwise.
    #[serde(default)]
    pub metric: Option<String>,
}

/// One term of the semantic model that matches a query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TermMatch {
    /// The matching term: an entity, dimension or measure name or a synonym.
    pub term: String,
    /// What the term is: `entity`, `synonym`, `dimension` or `measure`.
    pub kind: String,
    /// What it points at.
    pub target: TermTarget,
    /// How well it matches, above 0; a higher score matches better.
    pub score: f64,
}

/// The answer to resolving a term.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolveTermsResponse {
    /// The source.
    pub source_id: String,
    /// The number of the recorded revision whose model it searched.
    pub revision: u64,
    /// The matches, best first; empty when nothing matches.
    pub matches: Vec<TermMatch>,
}

/// The body of validating a statement against a source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidateStatementRequest {
    /// The statement, not empty.
    pub sql: String,
}

/// Where a statement would run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatementRoute {
    /// The engine, `sqlite`, `duckdb` or `postgres`.
    pub engine: String,
    /// The names of the sources it would read.
    pub sources: Vec<String>,
    /// Why that engine, as one sentence.
    pub reason: String,
}

/// The answer to validating a statement: where it would run and whether the
/// source's connector accepts it as one read-only statement.
/// Nothing runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidateStatementResponse {
    /// The source.
    pub source_id: String,
    /// Where it would run.
    pub route: StatementRoute,
    /// Whether the connector accepts it as one read-only statement.
    pub read_only: bool,
    /// Why the connector refuses it: `read_only` for a write or several
    /// statements, `query_failed` for a statement it cannot parse; null
    /// when it accepts it.
    #[serde(default)]
    pub refusal: Option<ErrorBody>,
}

/// One item of a source's graph that is verified: declared by the source or
/// approved by a user's decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnowledgeItem {
    /// Its graph node ID, such as `table:"shop"."main"."users"`.
    pub id: String,
    /// Its kind: `source`, `table`, `column`, `relationship`, `entity`,
    /// `dimension`, `measure`, `glossary-term` or `observation`.
    pub kind: String,
    /// What it names, for a person: a relationship's key, a table's or a
    /// column's qualified name, or a name.
    pub label: String,
    /// `declared` or `approved`.
    pub status: String,
    /// A relationship's confidence from 0 to 100; null otherwise.
    #[serde(default)]
    pub confidence: Option<u32>,
    /// An approved item's decision, `accepted` or `rejected`; null for a
    /// declared one.
    #[serde(default)]
    pub decision: Option<String>,
    /// Who or what recorded the decision, such as `cli`; null for a
    /// declared item.
    #[serde(default)]
    pub decided_by: Option<String>,
    /// When the decision was recorded; null for a declared item.
    #[serde(default)]
    pub decided_at: Option<i64>,
}

/// The answer to reading the verified knowledge of a source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedKnowledgeResponse {
    /// The source.
    pub source_id: String,
    /// The number of the recorded revision it reads.
    pub revision: u64,
    /// Every declared or approved item of the graph, in graph order; no
    /// item of another status.
    pub items: Vec<KnowledgeItem>,
}

/// The body of creating an SQL block in a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSqlBlockRequest {
    /// The statement, one read-only SQL statement, not empty.
    pub statement: String,
    /// The registered source of the session's workspace it reads.
    pub source_id: String,
    /// The engine it has to run on, `sqlite`, `duckdb` or `postgres`; absent,
    /// the daemon routes it to the source's engine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    /// The most rows of its result, at least 1; absent, no bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rows: Option<u64>,
    /// How long its statement may run, in milliseconds, at least 1; absent,
    /// no bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub statement_timeout_ms: Option<u64>,
}

/// The answer to creating an SQL block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSqlBlockResponse {
    /// The new block, in the `draft` lifecycle state.
    pub block: Block,
    /// The sequence number of its `block.created` event.
    pub seq: u64,
}

/// The execution state of a query.
///
/// A state this crate does not know, sent by a newer daemon, deserializes to
/// [`ExecutionState::Unknown`] with its text kept.
/// The allowed transitions are those of
/// [`ExecutionState::can_transition_to`]; every other one is refused.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum ExecutionState {
    /// Recorded and waiting to run.
    Queued,
    /// Running on its engine.
    Running,
    /// Finished with its result kept as an artifact.
    Completed,
    /// Ended with an error.
    Failed,
    /// Stopped by a cancel request.
    Cancelled,
    /// Stopped because the daemon stopped; it is never run again.
    Interrupted,
    /// A state this crate does not know.
    Unknown(String),
}

impl ExecutionState {
    /// Every state this crate knows, in declaration order.
    pub const KNOWN: [Self; 6] = [
        Self::Queued,
        Self::Running,
        Self::Completed,
        Self::Failed,
        Self::Cancelled,
        Self::Interrupted,
    ];

    /// The state as it is written on the wire and in the daemon's store.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
            Self::Unknown(text) => text,
        }
    }

    /// The state written on the wire as `text`, or [`ExecutionState::Unknown`].
    pub fn parse(text: &str) -> Self {
        Self::KNOWN
            .into_iter()
            .find(|state| state.as_str() == text)
            .unwrap_or_else(|| Self::Unknown(text.to_owned()))
    }

    /// Whether this crate knows the state.
    pub fn is_known(&self) -> bool {
        !matches!(self, Self::Unknown(_))
    }

    /// Whether the state is final: `completed`, `failed`, `cancelled` or
    /// `interrupted`.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::Interrupted
        )
    }

    /// Whether a query in this state may move to `next`: `queued` to
    /// `running`, `failed`, `cancelled` or `interrupted`, and `running` to
    /// `completed`, `failed`, `cancelled` or `interrupted`; no other pair.
    pub fn can_transition_to(&self, next: &Self) -> bool {
        matches!(
            (self, next),
            (
                Self::Queued,
                Self::Running | Self::Failed | Self::Cancelled | Self::Interrupted
            ) | (
                Self::Running,
                Self::Completed | Self::Failed | Self::Cancelled | Self::Interrupted
            )
        )
    }
}

impl From<String> for ExecutionState {
    fn from(text: String) -> Self {
        Self::parse(&text)
    }
}

impl From<ExecutionState> for String {
    fn from(state: ExecutionState) -> Self {
        match state {
            ExecutionState::Unknown(text) => text,
            known => known.as_str().to_owned(),
        }
    }
}

impl fmt::Display for ExecutionState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One execution of an SQL block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Query {
    /// Its `qry_` ID.
    pub id: String,
    /// The workspace it belongs to.
    pub workspace_id: String,
    /// The session its block belongs to.
    pub session_id: String,
    /// The SQL block it executes.
    pub block_id: String,
    /// The registered source it reads.
    pub source_id: String,
    /// The statement, as the block held it when the query was created.
    pub statement: String,
    /// Its execution state.
    pub state: ExecutionState,
    /// The engine it runs on, `sqlite`, `duckdb` or `postgres`; null until
    /// the daemon has routed it.
    #[serde(default)]
    pub engine: Option<String>,
    /// The row limit it runs with; null for no bound.
    #[serde(default)]
    pub max_rows: Option<u64>,
    /// The statement timeout it runs with, in milliseconds; null for no
    /// bound.
    #[serde(default)]
    pub statement_timeout_ms: Option<u64>,
    /// Why it failed; null unless it is `failed`.
    #[serde(default)]
    pub error: Option<ErrorBody>,
    /// The artifact of its result; null unless it is `completed`.
    #[serde(default)]
    pub artifact_id: Option<String>,
    /// The table block that shows its result; null unless it is `completed`.
    #[serde(default)]
    pub table_block_id: Option<String>,
    /// When it was created, in the `queued` state.
    pub created_at: i64,
    /// When it started running; null if it never ran.
    #[serde(default)]
    pub started_at: Option<i64>,
    /// When it reached its final state; null until then.
    #[serde(default)]
    pub finished_at: Option<i64>,
    /// When its state last changed.
    pub updated_at: i64,
    /// Who asked for it, as the daemon recorded it, for a query of an agent
    /// request ([`AgentQueryRequest`]); absent from every other query.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution: Option<Attribution>,
}

/// The principal the daemon authenticated for a request: who it is to the
/// daemon, decided by the listener and the credential, never by the body.
///
/// A principal this crate does not know, sent by a newer daemon,
/// deserializes to [`Principal::Unknown`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Principal {
    /// The owner of the daemon's state directory: a client of the local
    /// listener with the local token.
    LocalOwner,
    /// An enrolled device on the remote listener.
    Device {
        /// The device's `dev_` ID.
        device_id: String,
    },
    /// A principal this crate does not know.
    #[serde(other)]
    Unknown,
}

/// The client label of an agent request: the name and version its client
/// reports about itself, unverified.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientLabel {
    /// The client's name, 1 to [`ClientLabel::MAX_LEN`] bytes without a
    /// control character.
    pub name: String,
    /// The client's version, at most [`ClientLabel::MAX_LEN`] bytes without
    /// a control character.
    pub version: String,
}

impl ClientLabel {
    /// The longest name or version, in bytes.
    pub const MAX_LEN: usize = 128;

    /// Whether the daemon takes the label: a name that is not blank, and a
    /// name and a version of at most [`ClientLabel::MAX_LEN`] bytes without a
    /// control character.
    pub fn is_valid(&self) -> bool {
        let fits = |text: &str| text.len() <= Self::MAX_LEN && !text.chars().any(char::is_control);
        !self.name.trim().is_empty() && fits(&self.name) && fits(&self.version)
    }
}

/// The client label of an attribution, kept as the client reported it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportedClient {
    /// The name the client reported.
    pub name: String,
    /// The version the client reported.
    pub version: String,
    /// Who vouches for the label: always [`REPORTED_BY_CLIENT`], the client
    /// itself, so no reader takes it for an identity.
    pub reported_by: String,
}

/// The [`Attribution::kind`] of an agent request.
pub const AGENT_ATTRIBUTION: &str = "agent";

/// The [`ReportedClient::reported_by`] of a label the client reported.
pub const REPORTED_BY_CLIENT: &str = "client";

/// Who asked for a change, as the daemon recorded it.
///
/// The daemon builds it from what it knows of the request, never from what
/// the request claims: the principal from the listener and the credential,
/// the workspace and the session from the path; only the client label comes
/// from the body, and it is marked as reported by the client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attribution {
    /// What kind of request it was: [`AGENT_ATTRIBUTION`] in version 1.
    pub kind: String,
    /// The principal the daemon authenticated.
    pub principal: Principal,
    /// The workspace of the request.
    pub workspace_id: String,
    /// The session of the request.
    pub session_id: String,
    /// The client label the request reported; null when it reported none.
    #[serde(default)]
    pub client: Option<ReportedClient>,
}

/// The body of an agent query: one read-only statement on a source of the
/// session's workspace, run as an agent request under the daemon's query
/// policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentQueryRequest {
    /// The statement, one read-only SQL statement, not empty.
    pub statement: String,
    /// The registered source of the session's workspace it reads.
    pub source_id: String,
    /// The label the client reports about itself; absent, none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<ClientLabel>,
    /// The `blk_` ID of the Agent block of the session whose run-local MCP
    /// server makes the query, which the daemon records as the
    /// `origin_block_id` of the artifact's provenance; absent for a query
    /// made outside any Agent block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_block_id: Option<String>,
}

/// The answer to an agent query: the SQL block it created and its query, in
/// the `queued` state, both carrying the request's attribution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentQueryResponse {
    /// The new SQL block, in the `queued` lifecycle state.
    pub block: Block,
    /// The new query, in the `queued` state, with its attribution.
    pub query: Query,
    /// The sequence number of its `query.queued` event.
    pub seq: u64,
}

/// The query policy of a workspace's agent queries: the bounds every agent
/// query of the workspace runs within and the sources it may read.
///
/// The rows and bytes cap the query's artifact, which keeps the first rows
/// with `truncated` true; the timeout fails a statement that runs longer
/// with `statement_timeout`; a source outside `allowed_source_ids` is
/// refused with `policy_denied` before anything is written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryPolicy {
    /// The most rows the artifact of one agent query keeps.
    pub max_rows: u64,
    /// The most bytes the artifact file of one agent query takes.
    pub max_result_bytes: u64,
    /// How long the statement of one agent query may run, in milliseconds.
    pub statement_timeout_ms: u64,
    /// The `src_` IDs of the sources an agent query may read; null for
    /// every source of the workspace.
    #[serde(default)]
    pub allowed_source_ids: Option<Vec<String>>,
}

/// The answer to showing a workspace's query policy: the policy its agent
/// queries run under.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShowQueryPolicyResponse {
    /// The workspace.
    pub workspace_id: String,
    /// The policy in effect: the one an administrator set, or the daemon's
    /// defaults when none was set.
    pub policy: QueryPolicy,
    /// Whether the policy is the daemon's defaults, as no administrator set
    /// one for the workspace.
    pub is_default: bool,
}

/// The answer to executing an SQL block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecuteBlockResponse {
    /// The new query, in the `queued` state.
    pub query: Query,
    /// The sequence number of its `query.queued` event.
    pub seq: u64,
}

/// The answer to showing a query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShowQueryResponse {
    /// The query.
    pub query: Query,
}

/// The answer to cancelling a query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelQueryResponse {
    /// The query after the cancel.
    pub query: Query,
    /// The sequence number of its `query.cancelled` event, absent when the
    /// query had already reached its final state and nothing changed.
    #[serde(default)]
    pub seq: Option<u64>,
}

/// The source an artifact's result was read from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactSource {
    /// The `src_` ID of the source.
    pub source_id: String,
    /// The source's name when the result was read.
    pub name: String,
    /// The source's kind.
    pub kind: String,
    /// The engine the query ran on: `sqlite`, `duckdb` or `postgres`.
    pub engine: String,
}

/// One column of an artifact's Arrow schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactColumn {
    /// The column name.
    pub name: String,
    /// Its Arrow data type, as Arrow writes it, such as `Int64` or `Utf8`.
    pub data_type: String,
    /// Whether it may hold nulls.
    pub nullable: bool,
}

/// How the query that produced an artifact ran.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactExecution {
    /// When the query started running.
    pub started_at: i64,
    /// When it completed.
    pub finished_at: i64,
    /// How long it ran, in milliseconds.
    pub duration_ms: u64,
    /// The block's row limit; null for no bound.
    #[serde(default)]
    pub max_rows: Option<u64>,
    /// The block's statement timeout, in milliseconds; null for no bound.
    #[serde(default)]
    pub statement_timeout_ms: Option<u64>,
    /// The most rows the daemon keeps of one result.
    pub row_cap: u64,
    /// The most bytes the daemon keeps of one result.
    pub byte_cap: u64,
}

/// Where an artifact came from: the agent that asked for it, if one did,
/// and the session and query that produced it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactProvenance {
    /// The attribution of the agent request that produced it; null for an
    /// artifact of any other query, and for one recorded before the daemon
    /// recorded attributions.
    #[serde(default)]
    pub agent: Option<Attribution>,
    /// The session of the query that produced it.
    pub session_id: String,
    /// The query that produced it.
    pub query_id: String,
    /// The Agent block whose run-local MCP server made the agent query that
    /// produced it; null for an artifact of a query made outside any Agent
    /// block.
    #[serde(default)]
    pub origin_block_id: Option<String>,
}

/// The metadata of an artifact: the kept result of a completed query.
///
/// It never holds a result row; the rows are read by pages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    /// Its `art_` ID.
    pub id: String,
    /// The workspace it belongs to.
    pub workspace_id: String,
    /// The query that produced it.
    pub query_id: String,
    /// The SQL block of that query.
    pub block_id: String,
    /// The content type of the kept result,
    /// [`ARROW_FILE_CONTENT_TYPE`](crate::local::ARROW_FILE_CONTENT_TYPE).
    pub content_type: String,
    /// When it was recorded.
    pub created_at: i64,
    /// The source its rows were read from.
    pub source: ArtifactSource,
    /// The columns of its Arrow schema, in order.
    pub schema: Vec<ArtifactColumn>,
    /// How many rows it holds.
    pub row_count: u64,
    /// How many bytes its kept file takes.
    pub byte_size: u64,
    /// Whether it holds only the first rows of the result, because the result
    /// passed the row cap or the byte cap.
    pub truncated: bool,
    /// How the query ran.
    pub execution: ArtifactExecution,
    /// How long it is kept: `keep_until_deleted`, until a delete request.
    pub retention: String,
    /// Where it came from; the daemon sends it with every artifact, and an
    /// artifact from an earlier daemon, which did not, reads it as absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<ArtifactProvenance>,
}

/// The answer to showing an artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShowArtifactResponse {
    /// The artifact's metadata.
    pub artifact: Artifact,
}

/// The answer to deleting an artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteArtifactResponse {
    /// The deleted artifact.
    pub artifact_id: String,
    /// The sequence number of its `artifact.deleted` event.
    pub seq: u64,
}

/// The state of a workspace at one sequence number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// The sequence number the snapshot reflects: every event up to it is in
    /// the snapshot, none after it.
    pub seq: u64,
    /// The workspace.
    pub workspace: Workspace,
    /// Its sessions, open and closed.
    pub sessions: Vec<Session>,
    /// Its blocks, of every type, Agent blocks included.
    pub blocks: Vec<Block>,
    /// Its registered sources; absent from a snapshot of a daemon without
    /// sources, which reads as none.
    #[serde(default)]
    pub sources: Vec<Source>,
    /// Its queries, in the order they were created; absent from a snapshot
    /// of a daemon without queries, which reads as none.
    #[serde(default)]
    pub queries: Vec<Query>,
    /// Its artifacts not deleted, in the order they were recorded; absent
    /// from a snapshot of a daemon without artifacts, which reads as none.
    #[serde(default)]
    pub artifacts: Vec<Artifact>,
}

/// The answer to listing workspaces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListWorkspacesResponse {
    /// Every workspace.
    pub workspaces: Vec<Workspace>,
}

/// The answer to showing a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShowWorkspaceResponse {
    /// The workspace.
    pub workspace: Workspace,
    /// Its sessions, open and closed.
    pub sessions: Vec<Session>,
}

/// The body of creating a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateWorkspaceRequest {
    /// Its display name, not empty.
    pub name: String,
}

/// The answer to creating a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateWorkspaceResponse {
    /// The new workspace.
    pub workspace: Workspace,
    /// The sequence number of its `workspace.created` event.
    pub seq: u64,
}

/// The body of renaming a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameWorkspaceRequest {
    /// The new display name, not empty.
    pub name: String,
}

/// The answer to renaming a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameWorkspaceResponse {
    /// The workspace after the rename.
    pub workspace: Workspace,
    /// The sequence number of the `workspace.renamed` event, absent when the
    /// name was already the requested one and nothing changed.
    #[serde(default)]
    pub seq: Option<u64>,
}

/// The answer to listing the sessions of a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListSessionsResponse {
    /// Its sessions, open and closed.
    pub sessions: Vec<Session>,
}

/// The body of creating a session; it has no field in version 1.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSessionRequest {}

/// The answer to creating a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSessionResponse {
    /// The new session, open.
    pub session: Session,
    /// The sequence number of its `session.created` event.
    pub seq: u64,
}

/// The answer to closing a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloseSessionResponse {
    /// The session, closed.
    pub session: Session,
    /// The sequence number of its `session.closed` event.
    pub seq: u64,
}

/// The answer to attaching to a session: the session and the snapshot of its
/// workspace to follow from.
///
/// Attaching changes no state and records no event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachResponse {
    /// The session, open.
    pub session: Session,
    /// The snapshot of the session's workspace.
    pub snapshot: Snapshot,
}

/// The answer to detaching from a session.
///
/// Detaching changes no state and records no event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetachResponse {
    /// The session, as it stands.
    pub session: Session,
}

/// The body of enrolling a device, sent to
/// [`ENROLL_PATH`](crate::remote::ENROLL_PATH) on the remote listener.
///
/// Its [`Debug`](fmt::Debug) never shows the token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollRequest {
    /// The enrollment token of the
    /// [`EnrollmentPayload`](crate::remote::EnrollmentPayload), single-use
    /// and valid until its expiry.
    pub token: String,
    /// The device's display name, not empty; several devices may share one.
    pub name: String,
}

impl fmt::Debug for EnrollRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnrollRequest")
            .field("token", &Redacted)
            .field("name", &self.name)
            .finish()
    }
}

/// The answer to enrolling a device: its identity and its secret.
///
/// The daemon keeps only a hash of the secret and never shows it again; the
/// device presents both as `Authorization: Device <device_id>.<secret>`
/// ([`device_authorization`](crate::remote::device_authorization)).
/// Its [`Debug`](fmt::Debug) never shows the secret.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollResponse {
    /// The new device's `dev_` ID.
    pub device_id: String,
    /// The new device's secret.
    pub device_secret: String,
}

impl fmt::Debug for EnrollResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnrollResponse")
            .field("device_id", &self.device_id)
            .field("device_secret", &Redacted)
            .finish()
    }
}

/// An enrolled device.
///
/// It never holds the device's secret or its hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    /// Its `dev_` ID.
    pub id: String,
    /// Its display name, as given at enrollment.
    pub name: String,
    /// When it enrolled.
    pub enrolled_at: i64,
    /// When it was revoked; null while it may still connect.
    #[serde(default)]
    pub revoked_at: Option<i64>,
}

/// The answer to listing the enrolled devices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListDevicesResponse {
    /// Every enrolled device, revoked or not, in the order they enrolled.
    pub devices: Vec<Device>,
}

/// The answer to revoking a device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokeDeviceResponse {
    /// The device after the revoke; a device revoked earlier keeps the
    /// `revoked_at` of its first revoke.
    pub device: Device,
}

/// Where an approval stands.
///
/// A state this crate does not know, sent by a newer daemon, deserializes to
/// [`ApprovalState::Unknown`] with its text kept.
/// An approval is created `pending` and moves exactly once, to `approved` or
/// `denied`, and never leaves the state it moved to.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum ApprovalState {
    /// Waiting for a decision.
    Pending,
    /// Approved by a decision of the local owner or an enrolled device.
    Approved,
    /// Denied by a decision of the local owner or an enrolled device, or by
    /// its timeout.
    Denied,
    /// A state this crate does not know.
    Unknown(String),
}

impl ApprovalState {
    /// Every state this crate knows, in declaration order.
    pub const KNOWN: [Self; 3] = [Self::Pending, Self::Approved, Self::Denied];

    /// The state as it is written on the wire and in the daemon's store.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Denied => "denied",
            Self::Unknown(text) => text,
        }
    }

    /// The state written on the wire as `text`, or [`ApprovalState::Unknown`].
    pub fn parse(text: &str) -> Self {
        Self::KNOWN
            .into_iter()
            .find(|state| state.as_str() == text)
            .unwrap_or_else(|| Self::Unknown(text.to_owned()))
    }

    /// Whether this crate knows the state.
    pub fn is_known(&self) -> bool {
        !matches!(self, Self::Unknown(_))
    }

    /// Whether the approval was decided: `approved` or `denied`.
    pub fn is_settled(&self) -> bool {
        matches!(self, Self::Approved | Self::Denied)
    }
}

impl From<String> for ApprovalState {
    fn from(text: String) -> Self {
        Self::parse(&text)
    }
}

impl From<ApprovalState> for String {
    fn from(state: ApprovalState) -> Self {
        match state {
            ApprovalState::Unknown(text) => text,
            known => known.as_str().to_owned(),
        }
    }
}

impl fmt::Display for ApprovalState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The verdict a semantic correction proposes for a relationship of a
/// source's graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CorrectionVerdict {
    /// The relationship holds.
    Accepted,
    /// The relationship does not hold.
    Rejected,
}

impl CorrectionVerdict {
    /// The verdict as it is written on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
        }
    }
}

impl fmt::Display for CorrectionVerdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What an approval asks to do, tagged by `kind`.
///
/// A kind this crate does not know, sent by a newer daemon, deserializes to
/// [`ApprovalAction::Unknown`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ApprovalAction {
    /// Record a verdict on a relationship of a source's graph, which only an
    /// approving decision writes.
    SemanticCorrection {
        /// The `src_` ID of the discovered source whose graph holds the
        /// relationship.
        source_id: String,
        /// The relationship's key, `from_table.from_column->to_table.to_column`,
        /// as [`GraphRelationship::key`] gives it.
        relationship_key: String,
        /// The proposed verdict.
        verdict: CorrectionVerdict,
        /// Why the agent proposes it, for the person who decides; null when
        /// it gave no reason.
        #[serde(default)]
        reason: Option<String>,
    },
    /// Let Claude Code, running in an Agent block, use a tool, which only an
    /// approving decision allows.
    ClaudeCodeTool {
        /// The tool's name, as Claude Code asked for it.
        tool: String,
        /// The tool's input as JSON text, bounded by
        /// [`MAX_AGENT_TOOL_INPUT_BYTES`](crate::agent::MAX_AGENT_TOOL_INPUT_BYTES).
        input: BoundedText,
        /// The `blk_` ID of the Agent block whose turn asks.
        block_id: String,
    },
    /// A kind this crate does not know.
    #[serde(other)]
    Unknown,
}

/// Who or what decided an approval, tagged by `kind`.
///
/// The daemon records the principal it authenticated for the decision, never
/// anything the body says.
/// A kind this crate does not know, sent by a newer daemon, deserializes to
/// [`ApprovalDecider::Unknown`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ApprovalDecider {
    /// The owner of the daemon's state directory, a client of the local
    /// listener with the local token.
    LocalOwner,
    /// An enrolled device on the remote listener.
    Device {
        /// The device's `dev_` ID.
        device_id: String,
    },
    /// The approval's timeout, which only ever denies.
    Timeout,
    /// A kind this crate does not know.
    #[serde(other)]
    Unknown,
}

/// A request that waits for a person's decision before the daemon does what
/// it asks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    /// Its `apr_` ID.
    pub id: String,
    /// The workspace it belongs to.
    pub workspace_id: String,
    /// The session it was requested in.
    pub session_id: String,
    /// Who asked for it, as the daemon recorded it.
    pub requester: Attribution,
    /// The block it belongs to: the Agent block of a Claude Code tool
    /// permission; null when it belongs to none, as for every semantic
    /// correction.
    #[serde(default)]
    pub block_id: Option<String>,
    /// What it asks to do.
    pub action: ApprovalAction,
    /// Where it stands.
    pub state: ApprovalState,
    /// Who or what decided it; null while it is pending.
    #[serde(default)]
    pub decided_by: Option<ApprovalDecider>,
    /// When it was requested.
    pub requested_at: i64,
    /// When its timeout denies it if no one decided it before.
    pub expires_at: i64,
    /// When it was decided; null while it is pending.
    #[serde(default)]
    pub decided_at: Option<i64>,
}

/// The longest reason of a semantic correction, in bytes.
pub const MAX_CORRECTION_REASON_LEN: usize = 1024;

/// The body of proposing a semantic correction: a verdict on one
/// relationship of a discovered source's graph, which always waits for a
/// decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposeCorrectionRequest {
    /// The discovered source of the session's workspace whose graph holds
    /// the relationship.
    pub source_id: String,
    /// The relationship's key, as [`GraphRelationship::key`] gives it.
    pub relationship_key: String,
    /// The proposed verdict.
    pub verdict: CorrectionVerdict,
    /// Why the agent proposes it, at most [`MAX_CORRECTION_REASON_LEN`]
    /// bytes without a control character; absent, none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The label the client reports about itself; absent, none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<ClientLabel>,
}

/// The answer to proposing a semantic correction: its approval, pending.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposeCorrectionResponse {
    /// The new approval, in the `pending` state.
    pub approval: Approval,
    /// The sequence number of its `approval.requested` event.
    pub seq: u64,
}

/// The answer to listing the approvals of a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListApprovalsResponse {
    /// Its approvals, in the order they were requested.
    pub approvals: Vec<Approval>,
}

/// The answer to showing an approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShowApprovalResponse {
    /// The approval.
    pub approval: Approval,
}

/// A decision on an approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    /// Do what the approval asks.
    Approve,
    /// Do not.
    Deny,
}

impl ApprovalDecision {
    /// The decision as it is written on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Deny => "deny",
        }
    }

    /// The state an approval moves to on this decision.
    pub fn state(self) -> ApprovalState {
        match self {
            Self::Approve => ApprovalState::Approved,
            Self::Deny => ApprovalState::Denied,
        }
    }
}

impl fmt::Display for ApprovalDecision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The body of deciding an approval.
///
/// It names the decision only: the decider is the principal the daemon
/// authenticated for the request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecideApprovalRequest {
    /// The decision.
    pub decision: ApprovalDecision,
}

/// The answer to deciding an approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecideApprovalResponse {
    /// The approval after the decision.
    pub approval: Approval,
    /// The sequence number of its `approval.approved` or `approval.denied`
    /// event; null when the approval had already been settled with the same
    /// decision and nothing changed.
    #[serde(default)]
    pub seq: Option<u64>,
}

/// The approval policy of a workspace: how long an approval waits for a
/// decision, and the rules later kinds of request are decided by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalPolicy {
    /// How long an approval waits for a decision, in milliseconds, before
    /// its timeout denies it.
    pub timeout_ms: u64,
    /// The Claude Code tools whose permission requests from an Agent block
    /// are allowed without an approval; every other tool needs one.
    #[serde(default)]
    pub claude_code_allowed_tools: Vec<String>,
}

/// The answer to showing a workspace's approval policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShowApprovalPolicyResponse {
    /// The workspace.
    pub workspace_id: String,
    /// The policy in effect: the one an administrator set, or the daemon's
    /// defaults when none was set.
    pub policy: ApprovalPolicy,
    /// Whether the policy is the daemon's defaults, as no administrator set
    /// one for the workspace.
    pub is_default: bool,
}

/// A client-chosen key that makes a mutating request safe to retry.
///
/// It is 1 to [`IdempotencyKey::MAX_LEN`] printable ASCII characters
/// without spaces; a client draws a fresh random one per change it means to
/// make and reuses it only to retry that change.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct IdempotencyKey(String);

/// A text that is not a valid idempotency key.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error(
    "an idempotency key is 1 to {max} printable ASCII characters without spaces",
    max = IdempotencyKey::MAX_LEN
)]
pub struct InvalidIdempotencyKey;

impl InvalidIdempotencyKey {
    /// The structured error that refuses a request with this key.
    pub fn to_error_body(&self) -> ErrorBody {
        ErrorBody::new(ErrorCode::MissingIdempotencyKey, self.to_string())
    }
}

impl IdempotencyKey {
    /// The longest key, in bytes.
    pub const MAX_LEN: usize = 128;

    /// `key` as an idempotency key, if it is a valid one.
    pub fn new(key: impl Into<String>) -> Result<Self, InvalidIdempotencyKey> {
        let key = key.into();
        let valid = !key.is_empty()
            && key.len() <= Self::MAX_LEN
            && key.bytes().all(|byte| byte.is_ascii_graphic());
        if valid {
            Ok(Self(key))
        } else {
            Err(InvalidIdempotencyKey)
        }
    }

    /// The key's text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for IdempotencyKey {
    type Error = InvalidIdempotencyKey;

    fn try_from(key: String) -> Result<Self, Self::Error> {
        Self::new(key)
    }
}

impl From<IdempotencyKey> for String {
    fn from(key: IdempotencyKey) -> Self {
        key.0
    }
}

impl fmt::Display for IdempotencyKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use serde::de::DeserializeOwned;
    use serde_json::json;

    use super::*;

    fn workspace() -> Value {
        json!({
            "id": "ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
            "name": "sales",
            "created_at": 1,
            "updated_at": 2,
            "last_seq": 3,
        })
    }

    fn session() -> Value {
        json!({
            "id": "ses_01jfz8m7r1n5c2h3k4p5q6r7s9",
            "workspace_id": "ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
            "state": "closed",
            "created_at": 1,
            "closed_at": 4,
        })
    }

    fn block() -> Value {
        json!({
            "id": "blk_01jfz8m7r1n5c2h3k4p5q6r7sa",
            "workspace_id": "ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
            "session_id": "ses_01jfz8m7r1n5c2h3k4p5q6r7s9",
            "type": "sql",
            "config": {"statement": "SELECT 1"},
            "lifecycle": "draft",
            "version": 1,
            "created_at": 1,
            "updated_at": 1,
        })
    }

    fn source() -> Value {
        json!({
            "id": "src_01jfz8m7r1n5c2h3k4p5q6r7sb",
            "workspace_id": "ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
            "name": "ledger",
            "kind": "postgres",
            "location": "postgresql://reader@db.internal:5432/ledger",
            "credential": {"type": "stored", "backend": "file"},
            "created_at": 1,
            "updated_at": 1,
        })
    }

    fn source_graph() -> Value {
        json!({
            "revision": 2,
            "tables": [
                {"schema": "main", "name": "users"},
                {"schema": "main", "name": "payments"},
            ],
            "relationships": [{
                "key": "payments.user_id->users.id",
                "from": {"schema": "main", "table": "payments", "column": "user_id"},
                "to": {"schema": "main", "table": "users", "column": "id"},
                "kind": "inferred",
                "status": "inferred",
                "confidence": 92,
            }],
        })
    }

    fn query(state: &str) -> Value {
        let completed = state == "completed";
        json!({
            "id": "qry_01jfz8m7r1n5c2h3k4p5q6r7sc",
            "workspace_id": "ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
            "session_id": "ses_01jfz8m7r1n5c2h3k4p5q6r7s9",
            "block_id": "blk_01jfz8m7r1n5c2h3k4p5q6r7sa",
            "source_id": "src_01jfz8m7r1n5c2h3k4p5q6r7sb",
            "statement": "SELECT 1",
            "state": state,
            "engine": "postgres",
            "max_rows": 1000,
            "statement_timeout_ms": null,
            "error": if state == "failed" {
                json!({"code": "read_only", "message": "the statement writes"})
            } else {
                Value::Null
            },
            "artifact_id": if completed { json!("art_01jfz8m7r1n5c2h3k4p5q6r7sd") } else { Value::Null },
            "table_block_id": if completed { json!("blk_01jfz8m7r1n5c2h3k4p5q6r7se") } else { Value::Null },
            "created_at": 1,
            "started_at": if state == "queued" { Value::Null } else { json!(2) },
            "finished_at": if matches!(state, "queued" | "running") { Value::Null } else { json!(3) },
            "updated_at": 3,
        })
    }

    fn artifact() -> Value {
        json!({
            "id": "art_01jfz8m7r1n5c2h3k4p5q6r7sd",
            "workspace_id": "ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
            "query_id": "qry_01jfz8m7r1n5c2h3k4p5q6r7sc",
            "block_id": "blk_01jfz8m7r1n5c2h3k4p5q6r7sa",
            "content_type": "application/vnd.apache.arrow.file",
            "created_at": 3,
            "source": {
                "source_id": "src_01jfz8m7r1n5c2h3k4p5q6r7sb",
                "name": "ledger",
                "kind": "postgres",
                "engine": "postgres",
            },
            "schema": [
                {"name": "id", "data_type": "Int64", "nullable": false},
                {"name": "name", "data_type": "Utf8", "nullable": true},
            ],
            "row_count": 2,
            "byte_size": 1234,
            "truncated": false,
            "execution": {
                "started_at": 2,
                "finished_at": 3,
                "duration_ms": 1,
                "max_rows": 1000,
                "statement_timeout_ms": null,
                "row_cap": 1_000_000,
                "byte_cap": 268_435_456,
            },
            "retention": "keep_until_deleted",
        })
    }

    fn snapshot() -> Value {
        json!({
            "seq": 3,
            "workspace": workspace(),
            "sessions": [session()],
            "blocks": [block()],
            "sources": [source()],
            "queries": [query("completed")],
            "artifacts": [artifact()],
        })
    }

    /// Adds unknown fields to `value` and every object nested in it, except
    /// inside the opaque `config` and `payload` objects.
    fn with_unknown_fields(value: Value) -> Value {
        match value {
            Value::Object(object) => {
                let mut extended: serde_json::Map<String, Value> = object
                    .into_iter()
                    .map(|(key, value)| {
                        let value = if key == "config" || key == "payload" {
                            value
                        } else {
                            with_unknown_fields(value)
                        };
                        (key, value)
                    })
                    .collect();
                extended.insert("added_in_a_later_version".to_owned(), json!({"x": [1]}));
                extended.insert("another_unknown".to_owned(), json!("text"));
                Value::Object(extended)
            }
            Value::Array(items) => {
                Value::Array(items.into_iter().map(with_unknown_fields).collect())
            }
            other => other,
        }
    }

    fn parses_ignoring_unknown_fields<T>(value: Value)
    where
        T: DeserializeOwned + Serialize + PartialEq + fmt::Debug,
    {
        let plain: T = serde_json::from_value(value.clone()).unwrap();
        let extended: T = serde_json::from_value(with_unknown_fields(value.clone())).unwrap();
        assert_eq!(plain, extended);
        assert_eq!(serde_json::to_value(&plain).unwrap(), value);
    }

    #[test]
    fn every_record_and_body_ignores_unknown_fields() {
        parses_ignoring_unknown_fields::<Workspace>(workspace());
        parses_ignoring_unknown_fields::<Session>(session());
        parses_ignoring_unknown_fields::<Block>(block());
        parses_ignoring_unknown_fields::<Snapshot>(snapshot());
        parses_ignoring_unknown_fields::<ListWorkspacesResponse>(
            json!({"workspaces": [workspace()]}),
        );
        parses_ignoring_unknown_fields::<ShowWorkspaceResponse>(
            json!({"workspace": workspace(), "sessions": [session()]}),
        );
        parses_ignoring_unknown_fields::<CreateWorkspaceRequest>(json!({"name": "sales"}));
        parses_ignoring_unknown_fields::<CreateWorkspaceResponse>(
            json!({"workspace": workspace(), "seq": 1}),
        );
        parses_ignoring_unknown_fields::<RenameWorkspaceRequest>(json!({"name": "revenue"}));
        parses_ignoring_unknown_fields::<RenameWorkspaceResponse>(
            json!({"workspace": workspace(), "seq": 2}),
        );
        parses_ignoring_unknown_fields::<RenameWorkspaceResponse>(
            json!({"workspace": workspace(), "seq": null}),
        );
        parses_ignoring_unknown_fields::<ListSessionsResponse>(json!({"sessions": [session()]}));
        parses_ignoring_unknown_fields::<CreateSessionRequest>(json!({}));
        parses_ignoring_unknown_fields::<CreateSessionResponse>(
            json!({"session": session(), "seq": 2}),
        );
        parses_ignoring_unknown_fields::<CloseSessionResponse>(
            json!({"session": session(), "seq": 3}),
        );
        parses_ignoring_unknown_fields::<AttachResponse>(
            json!({"session": session(), "snapshot": snapshot()}),
        );
        parses_ignoring_unknown_fields::<DetachResponse>(json!({"session": session()}));
        parses_ignoring_unknown_fields::<Source>(source());
        parses_ignoring_unknown_fields::<RegisterSourceRequest>(json!({
            "name": "ledger",
            "kind": "postgres",
            "location": "postgresql://reader@db.internal:5432/ledger",
            "credential": {"type": "env", "name": "LEDGER_PGPASS"},
        }));
        parses_ignoring_unknown_fields::<RegisterSourceRequest>(json!({
            "name": "events",
            "kind": "csv",
            "location": "/data/events",
        }));
        parses_ignoring_unknown_fields::<RegisterSourceResponse>(
            json!({"source": source(), "seq": 4}),
        );
        parses_ignoring_unknown_fields::<ListSourcesResponse>(json!({"sources": [source()]}));
        parses_ignoring_unknown_fields::<ShowSourceResponse>(
            json!({"source": source(), "graph": source_graph()}),
        );
        parses_ignoring_unknown_fields::<ShowSourceResponse>(
            json!({"source": source(), "graph": null}),
        );
        parses_ignoring_unknown_fields::<RemoveSourceResponse>(
            json!({"source": source(), "seq": 6}),
        );
        parses_ignoring_unknown_fields::<DiscoverSourceRequest>(json!({}));
        parses_ignoring_unknown_fields::<DiscoverSourceResponse>(json!({
            "source_id": "src_01jfz8m7r1n5c2h3k4p5q6r7sb",
            "revision": 2,
            "tables": 2,
            "relationships": 1,
            "seq": 5,
        }));
        parses_ignoring_unknown_fields::<SourceGraph>(source_graph());
        parses_ignoring_unknown_fields::<CreateSqlBlockRequest>(json!({
            "statement": "SELECT 1",
            "source_id": "src_01jfz8m7r1n5c2h3k4p5q6r7sb",
            "route": "postgres",
            "max_rows": 1000,
            "statement_timeout_ms": 30_000,
        }));
        parses_ignoring_unknown_fields::<CreateSqlBlockRequest>(json!({
            "statement": "SELECT 1",
            "source_id": "src_01jfz8m7r1n5c2h3k4p5q6r7sb",
        }));
        parses_ignoring_unknown_fields::<CreateSqlBlockResponse>(
            json!({"block": block(), "seq": 7}),
        );
        for state in [
            "queued",
            "running",
            "completed",
            "failed",
            "cancelled",
            "interrupted",
        ] {
            parses_ignoring_unknown_fields::<Query>(query(state));
            parses_ignoring_unknown_fields::<ShowQueryResponse>(json!({"query": query(state)}));
        }
        parses_ignoring_unknown_fields::<ExecuteBlockResponse>(
            json!({"query": query("queued"), "seq": 8}),
        );
        parses_ignoring_unknown_fields::<CancelQueryResponse>(
            json!({"query": query("cancelled"), "seq": 10}),
        );
        parses_ignoring_unknown_fields::<CancelQueryResponse>(
            json!({"query": query("completed"), "seq": null}),
        );
        parses_ignoring_unknown_fields::<Artifact>(artifact());
        parses_ignoring_unknown_fields::<ShowArtifactResponse>(json!({"artifact": artifact()}));
        parses_ignoring_unknown_fields::<DeleteArtifactResponse>(json!({
            "artifact_id": "art_01jfz8m7r1n5c2h3k4p5q6r7sd",
            "seq": 12,
        }));
    }

    #[test]
    fn discovery_read_bodies_round_trip_and_ignore_unknown_fields() {
        let endpoint = json!({"schema": "main", "table": "users", "column": "id"});
        parses_ignoring_unknown_fields::<SourceSchemaResponse>(json!({
            "source_id": "src_01jfz8m7r1n5c2h3k4p5q6r7sb",
            "revision": 2,
            "tables": [{
                "schema": "main",
                "name": "payments",
                "row_count": 4,
                "columns": [
                    {
                        "name": "user_id",
                        "declared_type": "INTEGER",
                        "nullable": false,
                        "ordinal": 1,
                        "constraints": [
                            {"type": "foreign_key", "name": "payments_user_fk", "references": endpoint},
                        ],
                    },
                    {
                        "name": "note",
                        "declared_type": null,
                        "nullable": null,
                        "ordinal": null,
                        "constraints": [],
                    },
                ],
            }],
        }));
        parses_ignoring_unknown_fields::<SemanticModelResponse>(json!({
            "source_id": "src_01jfz8m7r1n5c2h3k4p5q6r7sb",
            "revision": 2,
            "entities": [{
                "name": "payment",
                "table": "payments",
                "description": null,
                "synonyms": [],
                "dimensions": [{
                    "name": "paid_at",
                    "column": "paid_at",
                    "kind": "time",
                    "grain": "day",
                    "values": null,
                    "description": null,
                    "synonyms": [],
                }],
                "measures": [{
                    "name": "sum_amount",
                    "agg": "sum",
                    "column": "amount",
                    "grain": "payments",
                    "description": "money received",
                    "synonyms": ["revenue"],
                }],
                "belongs_to": ["user"],
                "has_many": [],
                "has_one": [],
            }],
        }));
        parses_ignoring_unknown_fields::<ResolveTermsRequest>(
            json!({"query": "revenue", "limit": 3}),
        );
        parses_ignoring_unknown_fields::<ResolveTermsRequest>(json!({"query": "revenue"}));
        parses_ignoring_unknown_fields::<ResolveTermsResponse>(json!({
            "source_id": "src_01jfz8m7r1n5c2h3k4p5q6r7sb",
            "revision": 2,
            "matches": [{
                "term": "sum_amount",
                "kind": "measure",
                "target": {"entity": "payment", "table": "payments", "column": null, "metric": "sum_amount"},
                "score": 0.01639344262295082,
            }],
        }));
        parses_ignoring_unknown_fields::<ValidateStatementRequest>(json!({"sql": "SELECT 1"}));
        let route = json!({"engine": "sqlite", "sources": ["shop"], "reason": "one SQLite source"});
        parses_ignoring_unknown_fields::<ValidateStatementResponse>(json!({
            "source_id": "src_01jfz8m7r1n5c2h3k4p5q6r7sb",
            "route": route,
            "read_only": true,
            "refusal": null,
        }));
        parses_ignoring_unknown_fields::<ValidateStatementResponse>(json!({
            "source_id": "src_01jfz8m7r1n5c2h3k4p5q6r7sb",
            "route": route,
            "read_only": false,
            "refusal": {"code": "read_only", "message": "the statement writes"},
        }));
        parses_ignoring_unknown_fields::<VerifiedKnowledgeResponse>(json!({
            "source_id": "src_01jfz8m7r1n5c2h3k4p5q6r7sb",
            "revision": 2,
            "items": [
                {
                    "id": "source:\"shop\"",
                    "kind": "source",
                    "label": "shop",
                    "status": "declared",
                    "confidence": null,
                    "decision": null,
                    "decided_by": null,
                    "decided_at": null,
                },
                {
                    "id": "relationship:x",
                    "kind": "relationship",
                    "label": "payments.user_id->users.id",
                    "status": "approved",
                    "confidence": 90,
                    "decision": "accepted",
                    "decided_by": "cli",
                    "decided_at": 7,
                },
            ],
        }));
        let older: SchemaColumn = serde_json::from_value(json!({"name": "id"})).unwrap();
        assert_eq!(
            (older.declared_type, older.nullable, older.ordinal),
            (None, None, None)
        );
        assert!(older.constraints.is_empty());
    }

    fn attribution(principal: Value) -> Value {
        json!({
            "kind": "agent",
            "principal": principal,
            "workspace_id": "ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
            "session_id": "ses_01jfz8m7r1n5c2h3k4p5q6r7s9",
            "client": {"name": "claude-code", "version": "2.1.0", "reported_by": "client"},
        })
    }

    #[test]
    fn agent_query_bodies_attribution_and_provenance_round_trip_and_ignore_unknown_fields() {
        let local = attribution(json!({"type": "local_owner"}));
        let device =
            attribution(json!({"type": "device", "device_id": "dev_01jfz8m7r1n5c2h3k4p5q6r7sf"}));
        parses_ignoring_unknown_fields::<Attribution>(local.clone());
        parses_ignoring_unknown_fields::<Attribution>(device.clone());
        let mut unlabeled = local.clone();
        unlabeled["client"] = Value::Null;
        parses_ignoring_unknown_fields::<Attribution>(unlabeled);
        parses_ignoring_unknown_fields::<AgentQueryRequest>(json!({
            "statement": "SELECT 1",
            "source_id": "src_01jfz8m7r1n5c2h3k4p5q6r7sb",
            "client": {"name": "claude-code", "version": "2.1.0"},
        }));
        parses_ignoring_unknown_fields::<AgentQueryRequest>(json!({
            "statement": "SELECT 1",
            "source_id": "src_01jfz8m7r1n5c2h3k4p5q6r7sb",
        }));
        parses_ignoring_unknown_fields::<AgentQueryRequest>(json!({
            "statement": "SELECT 1",
            "source_id": "src_01jfz8m7r1n5c2h3k4p5q6r7sb",
            "agent_block_id": "blk_01jfz8m7r1n5c2h3k4p5q6r7sa",
        }));
        let mut attributed = query("queued");
        attributed["attribution"] = device.clone();
        parses_ignoring_unknown_fields::<Query>(attributed.clone());
        parses_ignoring_unknown_fields::<AgentQueryResponse>(
            json!({"block": block(), "query": attributed, "seq": 9}),
        );
        let mut provenanced = artifact();
        provenanced["provenance"] = json!({
            "agent": local,
            "session_id": "ses_01jfz8m7r1n5c2h3k4p5q6r7s9",
            "query_id": "qry_01jfz8m7r1n5c2h3k4p5q6r7sc",
            "origin_block_id": null,
        });
        parses_ignoring_unknown_fields::<Artifact>(provenanced.clone());
        provenanced["provenance"]["agent"] = Value::Null;
        parses_ignoring_unknown_fields::<Artifact>(provenanced);

        // A query or artifact without the new fields, as an earlier daemon
        // sent them, reads them as absent.
        let older: Query = serde_json::from_value(query("completed")).unwrap();
        assert_eq!(older.attribution, None);
        let older: Artifact = serde_json::from_value(artifact()).unwrap();
        assert_eq!(older.provenance, None);
        let principal: Principal =
            serde_json::from_value(json!({"type": "agent_credential", "id": "x"})).unwrap();
        assert_eq!(principal, Principal::Unknown);
        assert_eq!((AGENT_ATTRIBUTION, REPORTED_BY_CLIENT), ("agent", "client"));
    }

    #[test]
    fn query_policy_bodies_round_trip_and_ignore_unknown_fields() {
        let policy = json!({
            "max_rows": 10_000,
            "max_result_bytes": 16_777_216,
            "statement_timeout_ms": 30_000,
            "allowed_source_ids": ["src_01jfz8m7r1n5c2h3k4p5q6r7sb"],
        });
        parses_ignoring_unknown_fields::<QueryPolicy>(policy.clone());
        parses_ignoring_unknown_fields::<ShowQueryPolicyResponse>(json!({
            "workspace_id": "ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
            "policy": policy,
            "is_default": false,
        }));
        let mut every_source = policy;
        every_source["allowed_source_ids"] = Value::Null;
        parses_ignoring_unknown_fields::<ShowQueryPolicyResponse>(json!({
            "workspace_id": "ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
            "policy": every_source,
            "is_default": true,
        }));
        let older: QueryPolicy = serde_json::from_value(json!({
            "max_rows": 1,
            "max_result_bytes": 65_536,
            "statement_timeout_ms": 1,
        }))
        .unwrap();
        assert_eq!(older.allowed_source_ids, None);
    }

    fn approval(state: &str, decided_by: Value) -> Value {
        let settled = !decided_by.is_null();
        json!({
            "id": "apr_01jfz8m7r1n5c2h3k4p5q6r7sh",
            "workspace_id": "ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
            "session_id": "ses_01jfz8m7r1n5c2h3k4p5q6r7s9",
            "requester": attribution(json!({"type": "local_owner"})),
            "block_id": null,
            "action": {
                "kind": "semantic_correction",
                "source_id": "src_01jfz8m7r1n5c2h3k4p5q6r7sb",
                "relationship_key": "payments.user_id->users.id",
                "verdict": "accepted",
                "reason": "every payment's user_id matches a user",
            },
            "state": state,
            "decided_by": decided_by,
            "requested_at": 10,
            "expires_at": 300_010,
            "decided_at": if settled { json!(20) } else { Value::Null },
        })
    }

    #[test]
    fn approval_bodies_round_trip_and_ignore_unknown_fields() {
        let pending = approval("pending", Value::Null);
        let by_device = approval(
            "approved",
            json!({"kind": "device", "device_id": "dev_01jfz8m7r1n5c2h3k4p5q6r7sf"}),
        );
        let by_owner = approval("denied", json!({"kind": "local_owner"}));
        let by_timeout = approval("denied", json!({"kind": "timeout"}));
        for value in [&pending, &by_device, &by_owner, &by_timeout] {
            parses_ignoring_unknown_fields::<Approval>(value.clone());
        }
        let mut without_reason = pending.clone();
        without_reason["action"]["reason"] = Value::Null;
        parses_ignoring_unknown_fields::<Approval>(without_reason);

        parses_ignoring_unknown_fields::<ProposeCorrectionRequest>(json!({
            "source_id": "src_01jfz8m7r1n5c2h3k4p5q6r7sb",
            "relationship_key": "payments.user_id->users.id",
            "verdict": "rejected",
            "reason": "user_id is a free-text field",
            "client": {"name": "claude-code", "version": "2.1.0"},
        }));
        parses_ignoring_unknown_fields::<ProposeCorrectionRequest>(json!({
            "source_id": "src_01jfz8m7r1n5c2h3k4p5q6r7sb",
            "relationship_key": "payments.user_id->users.id",
            "verdict": "accepted",
        }));
        parses_ignoring_unknown_fields::<ProposeCorrectionResponse>(
            json!({"approval": pending.clone(), "seq": 12}),
        );
        parses_ignoring_unknown_fields::<ListApprovalsResponse>(
            json!({"approvals": [pending.clone(), by_timeout]}),
        );
        parses_ignoring_unknown_fields::<ListApprovalsResponse>(json!({"approvals": []}));
        parses_ignoring_unknown_fields::<ShowApprovalResponse>(json!({"approval": pending}));
        parses_ignoring_unknown_fields::<DecideApprovalRequest>(json!({"decision": "approve"}));
        parses_ignoring_unknown_fields::<DecideApprovalRequest>(json!({"decision": "deny"}));
        parses_ignoring_unknown_fields::<DecideApprovalResponse>(
            json!({"approval": by_device.clone(), "seq": 13}),
        );
        parses_ignoring_unknown_fields::<DecideApprovalResponse>(
            json!({"approval": by_device, "seq": null}),
        );
        let older: DecideApprovalResponse =
            serde_json::from_value(json!({"approval": by_owner})).unwrap();
        assert_eq!(older.seq, None);

        let policy = json!({"timeout_ms": 300_000, "claude_code_allowed_tools": ["Read", "Grep"]});
        parses_ignoring_unknown_fields::<ApprovalPolicy>(policy.clone());
        parses_ignoring_unknown_fields::<ShowApprovalPolicyResponse>(json!({
            "workspace_id": "ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
            "policy": policy,
            "is_default": false,
        }));
        let older: ApprovalPolicy = serde_json::from_value(json!({"timeout_ms": 100})).unwrap();
        assert!(older.claude_code_allowed_tools.is_empty());
    }

    #[test]
    fn a_claude_code_tool_approval_names_its_agent_block_and_bounds_its_input() {
        let mut pending = approval("pending", Value::Null);
        pending["block_id"] = json!("blk_01jfz8m7r1n5c2h3k4p5q6r7sa");
        pending["action"] = json!({
            "kind": "claude_code_tool",
            "tool": "Bash",
            "input": {"text": "{\"command\":\"ls\"}", "truncated": false},
            "block_id": "blk_01jfz8m7r1n5c2h3k4p5q6r7sa",
        });
        parses_ignoring_unknown_fields::<Approval>(pending.clone());
        let mut denied = pending.clone();
        denied["state"] = json!("denied");
        denied["decided_by"] = json!({"kind": "timeout"});
        denied["decided_at"] = json!(300_010);
        denied["action"]["input"] = json!({"text": "{\"command\":\"rm", "truncated": true});
        parses_ignoring_unknown_fields::<Approval>(denied.clone());
        let parsed: Approval = serde_json::from_value(denied).unwrap();
        assert_eq!(
            parsed.action,
            ApprovalAction::ClaudeCodeTool {
                tool: "Bash".to_owned(),
                input: BoundedText {
                    text: "{\"command\":\"rm".to_owned(),
                    truncated: true,
                },
                block_id: "blk_01jfz8m7r1n5c2h3k4p5q6r7sa".to_owned(),
            }
        );
        assert_eq!(
            parsed.block_id.as_deref(),
            Some("blk_01jfz8m7r1n5c2h3k4p5q6r7sa")
        );

        // A reader that knows only the semantic correction, as an earlier
        // client, keeps the approval with an unknown action.
        #[derive(Debug, Deserialize)]
        #[serde(tag = "kind", rename_all = "snake_case")]
        enum EarlierAction {
            SemanticCorrection {},
            #[serde(other)]
            Unknown,
        }
        let earlier: EarlierAction = serde_json::from_value(pending["action"].clone()).unwrap();
        assert!(matches!(earlier, EarlierAction::Unknown));
        assert!(matches!(
            serde_json::from_value::<EarlierAction>(
                approval("pending", Value::Null)["action"].clone()
            )
            .unwrap(),
            EarlierAction::SemanticCorrection {}
        ));
    }

    #[test]
    fn an_artifact_of_an_agent_block_query_names_the_block_in_its_provenance() {
        let mut provenanced = artifact();
        provenanced["provenance"] = json!({
            "agent": attribution(json!({"type": "local_owner"})),
            "session_id": "ses_01jfz8m7r1n5c2h3k4p5q6r7s9",
            "query_id": "qry_01jfz8m7r1n5c2h3k4p5q6r7sc",
            "origin_block_id": "blk_01jfz8m7r1n5c2h3k4p5q6r7sa",
        });
        parses_ignoring_unknown_fields::<Artifact>(provenanced.clone());
        let parsed: Artifact = serde_json::from_value(provenanced).unwrap();
        assert_eq!(
            parsed
                .provenance
                .and_then(|provenance| provenance.origin_block_id)
                .as_deref(),
            Some("blk_01jfz8m7r1n5c2h3k4p5q6r7sa")
        );
    }

    #[test]
    fn approval_kinds_this_crate_does_not_know_are_kept_as_unknown() {
        let action: ApprovalAction =
            serde_json::from_value(json!({"kind": "terminal_input", "block_id": "blk_x"})).unwrap();
        assert_eq!(action, ApprovalAction::Unknown);
        let decider: ApprovalDecider =
            serde_json::from_value(json!({"kind": "agent_credential", "id": "x"})).unwrap();
        assert_eq!(decider, ApprovalDecider::Unknown);
        let state: ApprovalState = serde_json::from_value(json!("withdrawn")).unwrap();
        assert_eq!(state, ApprovalState::Unknown("withdrawn".to_owned()));
        assert!(!state.is_known() && !state.is_settled());
        assert_eq!(serde_json::to_value(&state).unwrap(), json!("withdrawn"));
        assert!(
            serde_json::from_value::<DecideApprovalRequest>(json!({"decision": "maybe"})).is_err()
        );
        assert!(
            serde_json::from_value::<ProposeCorrectionRequest>(json!({
                "source_id": "src_x", "relationship_key": "a.b->c.d", "verdict": "unsure",
            }))
            .is_err()
        );
    }

    #[test]
    fn approval_states_decisions_and_verdicts_have_their_wire_names() {
        let names = ["pending", "approved", "denied"];
        assert_eq!(names.len(), ApprovalState::KNOWN.len());
        for (state, name) in ApprovalState::KNOWN.into_iter().zip(names) {
            assert_eq!(state.as_str(), name);
            assert!(state.is_known());
            assert_eq!(state.is_settled(), name != "pending");
            assert_eq!(serde_json::to_value(&state).unwrap(), json!(name));
            assert_eq!(
                serde_json::from_value::<ApprovalState>(json!(name)).unwrap(),
                state
            );
        }
        for (decision, name, state) in [
            (
                ApprovalDecision::Approve,
                "approve",
                ApprovalState::Approved,
            ),
            (ApprovalDecision::Deny, "deny", ApprovalState::Denied),
        ] {
            assert_eq!(decision.as_str(), name);
            assert_eq!(decision.to_string(), name);
            assert_eq!(serde_json::to_value(decision).unwrap(), json!(name));
            assert_eq!(decision.state(), state);
        }
        for (verdict, name) in [
            (CorrectionVerdict::Accepted, "accepted"),
            (CorrectionVerdict::Rejected, "rejected"),
        ] {
            assert_eq!(verdict.as_str(), name);
            assert_eq!(serde_json::to_value(verdict).unwrap(), json!(name));
            assert_eq!(
                serde_json::from_value::<CorrectionVerdict>(json!(name)).unwrap(),
                verdict
            );
        }
        assert_eq!(MAX_CORRECTION_REASON_LEN, 1024);
    }

    fn device(revoked_at: Option<i64>) -> Value {
        json!({
            "id": "dev_01jfz8m7r1n5c2h3k4p5q6r7sf",
            "name": "laptop",
            "enrolled_at": 5,
            "revoked_at": revoked_at,
        })
    }

    #[test]
    fn device_bodies_round_trip_and_ignore_unknown_fields() {
        parses_ignoring_unknown_fields::<EnrollRequest>(json!({
            "token": "enr_01jfz8m7r1n5c2h3k4p5q6r7sg.4f1c9e7a",
            "name": "laptop",
        }));
        parses_ignoring_unknown_fields::<EnrollResponse>(json!({
            "device_id": "dev_01jfz8m7r1n5c2h3k4p5q6r7sf",
            "device_secret": "8c2d5e0b",
        }));
        parses_ignoring_unknown_fields::<Device>(device(None));
        parses_ignoring_unknown_fields::<Device>(device(Some(9)));
        parses_ignoring_unknown_fields::<ListDevicesResponse>(
            json!({"devices": [device(None), device(Some(9))]}),
        );
        parses_ignoring_unknown_fields::<ListDevicesResponse>(json!({"devices": []}));
        parses_ignoring_unknown_fields::<RevokeDeviceResponse>(json!({"device": device(Some(9))}));
        let mut unrevoked = device(None);
        unrevoked.as_object_mut().unwrap().remove("revoked_at");
        assert_eq!(
            serde_json::from_value::<Device>(unrevoked)
                .unwrap()
                .revoked_at,
            None
        );
    }

    #[test]
    fn debug_never_shows_an_enrollment_token_or_a_device_secret() {
        let request = EnrollRequest {
            token: "enr_x.t0k3n-s3cr3t".to_owned(),
            name: "laptop".to_owned(),
        };
        let response = EnrollResponse {
            device_id: "dev_01jfz8m7r1n5c2h3k4p5q6r7sf".to_owned(),
            device_secret: "d3v1c3-s3cr3t".to_owned(),
        };
        let shown = format!("{request:?} {request:#?} {response:?} {response:#?}");
        assert!(!shown.contains("s3cr3t"), "{shown}");
        assert!(
            shown.contains("laptop") && shown.contains("dev_01jfz8m7r1n5c2h3k4p5q6r7sf"),
            "{shown}"
        );
        assert!(shown.contains("[REDACTED]"), "{shown}");
    }

    #[test]
    fn a_snapshot_without_sources_queries_or_artifacts_reads_as_none() {
        let mut older = snapshot();
        let object = older.as_object_mut().unwrap();
        object.remove("sources");
        object.remove("queries");
        object.remove("artifacts");
        let parsed: Snapshot = serde_json::from_value(older).unwrap();
        assert!(parsed.sources.is_empty());
        assert!(parsed.queries.is_empty());
        assert!(parsed.artifacts.is_empty());
    }

    #[test]
    fn execution_states_round_trip_and_unknown_states_are_kept() {
        let names = [
            "queued",
            "running",
            "completed",
            "failed",
            "cancelled",
            "interrupted",
        ];
        assert_eq!(names.len(), ExecutionState::KNOWN.len());
        for (state, name) in ExecutionState::KNOWN.into_iter().zip(names) {
            assert_eq!(state.as_str(), name);
            assert!(state.is_known());
            assert_eq!(serde_json::to_value(&state).unwrap(), json!(name));
            assert_eq!(
                serde_json::from_value::<ExecutionState>(json!(name)).unwrap(),
                state
            );
        }
        let unknown: ExecutionState = serde_json::from_value(json!("paused")).unwrap();
        assert_eq!(unknown, ExecutionState::Unknown("paused".to_owned()));
        assert!(!unknown.is_known() && !unknown.is_terminal());
        assert_eq!(serde_json::to_value(&unknown).unwrap(), json!("paused"));
    }

    #[test]
    fn only_the_transitions_of_the_table_are_allowed() {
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
        let mut states = ExecutionState::KNOWN.to_vec();
        states.push(ExecutionState::Unknown("paused".to_owned()));
        for from in &states {
            for to in &states {
                let expected = allowed.contains(&(from.clone(), to.clone()));
                assert_eq!(from.can_transition_to(to), expected, "{from} -> {to}");
            }
        }
        for state in ExecutionState::KNOWN {
            let terminal = matches!(state, Completed | Failed | Cancelled | Interrupted);
            assert_eq!(state.is_terminal(), terminal, "{state}");
            assert_eq!(
                ExecutionState::KNOWN
                    .iter()
                    .any(|next| state.can_transition_to(next)),
                !terminal,
                "{state}"
            );
        }
    }

    #[test]
    fn credentials_are_tagged_by_type_and_unknown_references_are_kept_as_unknown() {
        for (value, credential) in [
            (
                json!({"type": "env", "name": "PGPASS"}),
                CredentialRef::Env {
                    name: "PGPASS".to_owned(),
                },
            ),
            (
                json!({"type": "file", "path": "/home/a/.ledger"}),
                CredentialRef::File {
                    path: "/home/a/.ledger".to_owned(),
                },
            ),
            (
                json!({"type": "stored", "backend": "keychain"}),
                CredentialRef::Stored {
                    backend: "keychain".to_owned(),
                },
            ),
        ] {
            assert_eq!(
                serde_json::from_value::<CredentialRef>(value.clone()).unwrap(),
                credential
            );
            assert_eq!(serde_json::to_value(&credential).unwrap(), value);
        }
        assert_eq!(
            serde_json::from_value::<CredentialRef>(json!({"type": "vault", "path": "x"})).unwrap(),
            CredentialRef::Unknown
        );
        let password: SourceCredential =
            serde_json::from_value(json!({"type": "password", "value": "s3cr3t"})).unwrap();
        assert_eq!(
            password,
            SourceCredential::Password {
                value: "s3cr3t".to_owned()
            }
        );
    }

    #[test]
    fn debug_never_shows_a_supplied_password_or_a_url_location() {
        let request = RegisterSourceRequest {
            name: "ledger".to_owned(),
            kind: "postgres".to_owned(),
            location: "postgresql://reader:url-s3cr3t@db/ledger".to_owned(),
            credential: Some(SourceCredential::Password {
                value: "s3cr3t-value".to_owned(),
            }),
        };
        let shown = format!("{request:?} {:#?}", request.credential);
        assert!(!shown.contains("s3cr3t"), "{shown}");
        assert!(shown.contains("[REDACTED]"), "{shown}");
        let file = RegisterSourceRequest {
            name: "events".to_owned(),
            kind: "csv".to_owned(),
            location: "/data/events".to_owned(),
            credential: Some(SourceCredential::Env {
                name: "PGPASS".to_owned(),
            }),
        };
        let shown = format!("{file:?}");
        assert!(
            shown.contains("/data/events") && shown.contains("PGPASS"),
            "{shown}"
        );
    }

    #[test]
    fn idempotency_keys_are_validated() {
        let key = IdempotencyKey::new("create-sales-7f3a9c").unwrap();
        assert_eq!(key.as_str(), "create-sales-7f3a9c");
        assert_eq!(
            serde_json::to_value(&key).unwrap(),
            json!("create-sales-7f3a9c")
        );
        assert!(IdempotencyKey::new("k".repeat(IdempotencyKey::MAX_LEN)).is_ok());
        for invalid in [
            String::new(),
            "k".repeat(IdempotencyKey::MAX_LEN + 1),
            "with space".to_owned(),
            "tab\there".to_owned(),
            "caf\u{e9}".to_owned(),
        ] {
            assert_eq!(
                IdempotencyKey::new(invalid.clone()),
                Err(InvalidIdempotencyKey)
            );
            assert!(serde_json::from_value::<IdempotencyKey>(json!(invalid)).is_err());
        }
        assert_eq!(
            InvalidIdempotencyKey.to_error_body().code,
            ErrorCode::MissingIdempotencyKey
        );
    }
}
