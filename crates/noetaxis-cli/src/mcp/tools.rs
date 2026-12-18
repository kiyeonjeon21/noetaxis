//! The tools of `noetaxis mcp`: the read tools of discovery ([ADR 0033]) and
//! the query tools ([ADR 0038]), their declarations with their JSON Schema
//! inputs, and what each call asks the daemon.
//! [`declared`] lists them in the order of the table below, the read tools
//! first, and the unit tests check that order and every schema, so a test
//! names the tool set without counting it.
//!
//! Every tool but `execute_query` only reads: it changes no workspace,
//! session, source, block, query, artifact, graph or query policy, records no
//! event and takes no idempotency key.
//! `execute_query` is the one tool that records workspace state.
//! It runs one read-only statement as an agent query of the bound session,
//! with the idempotency key the agent gives, so the daemon records its SQL
//! block, query, artifact and Table block, attributed to the principal it
//! authenticated, under the workspace's query policy; it then waits, within
//! [`QUERY_WAIT`], for the query's final state and answers a bounded preview
//! of its rows.
//! `inspect_artifact` reads a bounded page of an artifact of the bound
//! workspace.
//! Each call opens one protocol connection to the daemon through the CLI's
//! client ([`crate::daemon_client`]) and asks only protocol operations of
//! session protocol version 1 ([ADR 0030]); no tool opens a source or a graph
//! file itself.
//! Every tool that names a source first lists the bound workspace's sources
//! and refuses a source that is not one of them with `unknown_source`, the
//! same code and message whether no source has the ID or a source of another
//! workspace has it; `inspect_artifact` refuses an artifact of another
//! workspace with `unknown_artifact` the same way.
//!
//! | Tool | Arguments | Daemon operations | Items |
//! | --- | --- | --- | --- |
//! | `list_sources` | none | list sources | `sources` |
//! | `describe_schema` | `source_id` | list sources, source schema | `tables` |
//! | `describe_table` | `source_id`, `table`, `schema`? | list sources, source schema | `columns` |
//! | `list_relationships` | `source_id`, `table`? | list sources, show source | `relationships` |
//! | `get_semantic_model` | `source_id` | list sources, semantic model | `entities` |
//! | `resolve_term` | `source_id`, `term`, `limit`? | list sources, resolve terms | `matches` |
//! | `list_metrics` | `source_id`, `entity`? | list sources, semantic model | `metrics` |
//! | `validate_sql` | `source_id`, `statements` | list sources, validate statement per statement | `results` |
//! | `get_verified_knowledge` | `source_id` | list sources, verified knowledge | `items` |
//! | `execute_query` | `source_id`, `statement`, `idempotency_key` | list sources, agent query, show query until final, show artifact, artifact page | `rows` |
//! | `inspect_artifact` | `artifact_id`, `offset`?, `limit`? | show artifact, artifact page | `rows` |
//!
//! Each successful result is bounded by [`super::bounds`]; rows are decoded
//! by [`super::rows`].
//!
//! [ADR 0030]: ../../../../docs/decisions/0030-protocol-read-operations-for-discovery.md
//! [ADR 0033]: ../../../../docs/decisions/0033-mcp-read-tools-and-output-bounds.md
//! [ADR 0038]: ../../../../docs/decisions/0038-mcp-query-tools.md

use std::sync::Arc;
use std::time::Duration;

use noetaxis_protocol::{
    AgentQueryRequest, Artifact, ClientLabel, ErrorCode, ExecutionState, IdempotencyKey,
    MAX_TERM_MATCHES, Query, ResolveTermsRequest, SchemaTable, Source, ValidateStatementRequest,
};
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tokio::time::Instant;

use super::Binding;
use super::bounds::{DEFAULT_MAX_ITEMS, bound, bound_dropped, bound_with};
use super::error::{
    AMBIGUOUS_TABLE, QUERY_NOT_COMPLETED, QUERY_STILL_RUNNING, ToolError, UNKNOWN_TABLE,
};
use super::rows;
use crate::daemon_client::{Client, ClientError};

/// Lists the sources of the bound workspace.
const LIST_SOURCES: &str = "list_sources";
/// Lists the tables of a discovered source with their column names.
const DESCRIBE_SCHEMA: &str = "describe_schema";
/// Describes one table of a discovered source, column by column.
const DESCRIBE_TABLE: &str = "describe_table";
/// Lists the relationships of a discovered source.
const LIST_RELATIONSHIPS: &str = "list_relationships";
/// The semantic model of a discovered source.
const GET_SEMANTIC_MODEL: &str = "get_semantic_model";
/// Resolves a business term against a discovered source's semantic model.
const RESOLVE_TERM: &str = "resolve_term";
/// Lists the metric definitions of a discovered source's semantic model.
const LIST_METRICS: &str = "list_metrics";
/// Validates statements against a source without running them.
const VALIDATE_SQL: &str = "validate_sql";
/// The verified knowledge of a discovered source.
const GET_VERIFIED_KNOWLEDGE: &str = "get_verified_knowledge";
/// Runs one read-only statement as an agent query and previews its result.
const EXECUTE_QUERY: &str = "execute_query";
/// Reads a page of the rows of an artifact.
const INSPECT_ARTIFACT: &str = "inspect_artifact";

/// The most rows of the preview `execute_query` answers, and of a page of
/// `inspect_artifact` without `limit`; `--max-items` and `--max-bytes` can
/// answer fewer.
pub(crate) const PREVIEW_ROWS: u64 = 50;

/// How long `execute_query` waits for its query's final state before it
/// answers `query_still_running`; longer than the default statement timeout
/// of the query policy, 30 seconds, so a query the default bounds reaches
/// its final state first.
pub(crate) const QUERY_WAIT: Duration = Duration::from_secs(60);

/// The first pause between two reads of a waited query; each next pause is
/// twice as long, up to [`MAX_POLL`].
const FIRST_POLL: Duration = Duration::from_millis(10);

/// The longest pause between two reads of a waited query.
const MAX_POLL: Duration = Duration::from_millis(250);

/// The declarations of every tool, in the order `tools/list` lists them.
pub(crate) fn declared() -> Vec<Tool> {
    let source_id = || {
        json!({
            "type": "string",
            "description": "The ID of a source of the bound workspace, as list_sources gives it, \
                            such as src_01jfz8m7r1n5c2h3k4p5q6r7sb."
        })
    };
    vec![
        tool(
            LIST_SOURCES,
            "List sources",
            "Lists the data sources of the workspace this server is bound to: each source's ID, \
             name, kind and location, without any password. Every other tool takes one of \
             these IDs as source_id.",
            json!({}),
            &[],
            Effect::Reads,
        ),
        tool(
            DESCRIBE_SCHEMA,
            "Describe schema",
            "Lists the tables of a source's latest recorded discovery, each with its schema, \
             name, row count and column names. A source that was never discovered is refused \
             with source_not_discovered.",
            json!({"source_id": source_id()}),
            &["source_id"],
            Effect::Reads,
        ),
        tool(
            DESCRIBE_TABLE,
            "Describe table",
            "Describes one table of a source's latest recorded discovery: each column's name, \
             declared type, nullability, position and the foreign keys the source declares on \
             it. The table name is matched exactly, else without regard to case when that \
             names one table.",
            json!({
                "source_id": source_id(),
                "table": {"type": "string", "description": "The table's name."},
                "schema": {
                    "type": "string",
                    "description": "The table's schema, needed only when tables of several \
                                    schemas have the name."
                }
            }),
            &["source_id", "table"],
            Effect::Reads,
        ),
        tool(
            LIST_RELATIONSHIPS,
            "List relationships",
            "Lists the relationships of a source's latest recorded discovery: each one's key, \
             its two columns, how it was found (declared by the source or inferred) and its \
             status (declared, inferred or approved) with its confidence.",
            json!({
                "source_id": source_id(),
                "table": {
                    "type": "string",
                    "description": "Only the relationships with this table at either end."
                }
            }),
            &["source_id"],
            Effect::Reads,
        ),
        tool(
            GET_SEMANTIC_MODEL,
            "Get semantic model",
            "The semantic model of a source's latest recorded discovery: one entity per table, \
             with its dimensions, its measures and the entities it belongs to, has many of and \
             has one of.",
            json!({"source_id": source_id()}),
            &["source_id"],
            Effect::Reads,
        ),
        tool(
            RESOLVE_TERM,
            "Resolve term",
            "Finds the entities, dimensions and measures of a source's semantic model that a \
             business term names, best first, by lexical matching only.",
            json!({
                "source_id": source_id(),
                "term": {"type": "string", "description": "The words to resolve."},
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_TERM_MATCHES,
                    "description": "The most matches to answer, 5 when absent."
                }
            }),
            &["source_id", "term"],
            Effect::Reads,
        ),
        tool(
            LIST_METRICS,
            "List metrics",
            "Lists the metric definitions of a source's semantic model: each measure with its \
             entity, table, aggregation, column and grain.",
            json!({
                "source_id": source_id(),
                "entity": {
                    "type": "string",
                    "description": "Only the measures of the entity with this name or table."
                }
            }),
            &["source_id"],
            Effect::Reads,
        ),
        tool(
            VALIDATE_SQL,
            "Validate SQL",
            "Checks statements against a source without running any: for each, the engine and \
             sources it would run on with the reason, and whether the source's connector \
             accepts it as one read-only statement. A write or several statements in one are \
             answered with read_only false and the refusal code read_only. Nothing is \
             executed and nothing changes.",
            json!({
                "source_id": source_id(),
                "statements": {
                    "type": "array",
                    "items": {"type": "string"},
                    "minItems": 1,
                    "description": "The statements to check, each one SQL statement."
                }
            }),
            &["source_id", "statements"],
            Effect::Reads,
        ),
        tool(
            GET_VERIFIED_KNOWLEDGE,
            "Get verified knowledge",
            "The verified knowledge of a source's graph: only the items the source declares \
             and the relationships a user decided on, each labeled with its status, declared \
             or approved, and an approved one with its decision, accepted or rejected. \
             Nothing inferred, observed or generated is in it.",
            json!({"source_id": source_id()}),
            &["source_id"],
            Effect::Reads,
        ),
        tool(
            EXECUTE_QUERY,
            "Execute query",
            "Runs one read-only SQL statement on a source of the bound workspace as an agent \
             query of the bound session, and answers its query, its artifact, its columns, its \
             row count and a preview of its first rows. The daemon records the SQL block, the \
             query, the artifact and the Table block, attributed to this connection, and \
             bounds the query by the workspace's query policy: a result past its rows or bytes \
             is kept cut with artifact_truncated true, a statement past its timeout fails with \
             statement_timeout, and a source it does not allow is refused with policy_denied. \
             A write or several statements fail with read_only and change nothing. A call \
             with the same idempotency_key and arguments answers the same query without \
             running it again. Read more rows with inspect_artifact.",
            json!({
                "source_id": source_id(),
                "statement": {
                    "type": "string",
                    "minLength": 1,
                    "description": "One read-only SQL statement in the source's dialect, such \
                                    as a SELECT."
                },
                "idempotency_key": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": IdempotencyKey::MAX_LEN,
                    "pattern": "^[!-~]+$",
                    "description": "A key the agent chooses for this query, 1 to 128 printable \
                                    ASCII characters without a space, new for each new query. \
                                    Calling again with the same key and arguments, such as \
                                    after query_still_running, answers the same query."
                }
            }),
            &["source_id", "statement", "idempotency_key"],
            Effect::Records,
        ),
        tool(
            INSPECT_ARTIFACT,
            "Inspect artifact",
            "Reads a page of the rows of an artifact of the bound workspace, such as the \
             result of execute_query: the rows from offset, at most limit of them, with the \
             artifact's columns, its row count and the offset of the next page.",
            json!({
                "artifact_id": {
                    "type": "string",
                    "description": "The ID of an artifact of the bound workspace, as \
                                    execute_query gives it, such as \
                                    art_01jfz8m7r1n5c2h3k4p5q6r7sd."
                },
                "offset": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "The index of the first row of the page, from 0; 0 when \
                                    absent."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": DEFAULT_MAX_ITEMS,
                    "description": "The most rows of the page, 50 when absent."
                }
            }),
            &["artifact_id"],
            Effect::Reads,
        ),
    ]
}

/// What calling a tool does, which its annotations declare.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Effect {
    /// It only reads: it changes nothing, so a repeated call has no effect.
    Reads,
    /// It records new state of the workspace, once per idempotency key, so
    /// a repeated call with the same arguments has no further effect; it
    /// destroys nothing and changes no data source.
    Records,
}

/// A tool named `name` that has `effect`, with an object input schema of
/// `properties`, of which `required` are required and no other property is
/// allowed.
fn tool(
    name: &'static str,
    title: &str,
    description: &'static str,
    properties: Value,
    required: &[&str],
    effect: Effect,
) -> Tool {
    let mut schema = JsonObject::new();
    schema.insert("type".to_owned(), json!("object"));
    schema.insert("properties".to_owned(), properties);
    if !required.is_empty() {
        schema.insert("required".to_owned(), json!(required));
    }
    schema.insert("additionalProperties".to_owned(), json!(false));
    Tool::new(name, description, Arc::new(schema))
        .with_title(title)
        .with_annotations(
            ToolAnnotations::with_title(title)
                .read_only(effect == Effect::Reads)
                .destructive(false)
                .idempotent(true)
                .open_world(false),
        )
}

/// Calls the tool `name` with `arguments` for `binding`, or `None` when no
/// tool has that name; `client` is the label the MCP client reported in its
/// handshake, which `execute_query` passes on as reported by the client.
pub(crate) async fn call(
    binding: &Binding,
    name: &str,
    arguments: Option<JsonObject>,
    client: Option<ClientLabel>,
) -> Option<Result<Value, ToolError>> {
    let result = match name {
        LIST_SOURCES => list_sources(binding, arguments).await,
        DESCRIBE_SCHEMA => describe_schema(binding, arguments).await,
        DESCRIBE_TABLE => describe_table(binding, arguments).await,
        LIST_RELATIONSHIPS => list_relationships(binding, arguments).await,
        GET_SEMANTIC_MODEL => get_semantic_model(binding, arguments).await,
        RESOLVE_TERM => resolve_term(binding, arguments).await,
        LIST_METRICS => list_metrics(binding, arguments).await,
        VALIDATE_SQL => validate_sql(binding, arguments).await,
        GET_VERIFIED_KNOWLEDGE => get_verified_knowledge(binding, arguments).await,
        EXECUTE_QUERY => execute_query(binding, arguments, client).await,
        INSPECT_ARTIFACT => inspect_artifact(binding, arguments).await,
        _ => return None,
    };
    Some(result)
}

/// The arguments of a tool that takes none.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArguments {}

/// The arguments of a tool that takes only a source.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceArguments {
    source_id: String,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TableArguments {
    source_id: String,
    table: String,
    #[serde(default)]
    schema: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RelationshipArguments {
    source_id: String,
    #[serde(default)]
    table: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TermArguments {
    source_id: String,
    term: String,
    #[serde(default)]
    limit: Option<u64>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct MetricArguments {
    source_id: String,
    #[serde(default)]
    entity: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ValidateArguments {
    source_id: String,
    statements: Vec<String>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct QueryArguments {
    source_id: String,
    statement: String,
    idempotency_key: String,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PageArguments {
    artifact_id: String,
    #[serde(default)]
    offset: Option<u64>,
    #[serde(default)]
    limit: Option<u64>,
}

/// `arguments` read as the arguments `T` of `tool`; absent arguments are an
/// empty object.
fn arguments<T: DeserializeOwned>(
    tool: &str,
    arguments: Option<JsonObject>,
) -> Result<T, ToolError> {
    serde_json::from_value(Value::Object(arguments.unwrap_or_default()))
        .map_err(|error| ToolError::invalid_arguments(tool, error))
}

/// The fields of a result, in the order given; the JSON text orders them by
/// name.
fn fields<const N: usize>(pairs: [(&str, Value); N]) -> Map<String, Value> {
    pairs
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value))
        .collect()
}

/// `items` as JSON values.
fn values<T: Serialize>(items: impl IntoIterator<Item = T>) -> Result<Vec<Value>, ToolError> {
    items
        .into_iter()
        .map(|item| serde_json::to_value(item).map_err(ToolError::internal))
        .collect()
}

/// A connection to the daemon and the source `source_id`, refused with
/// `unknown_source` unless it is a source of the bound workspace.
async fn source(binding: &Binding, source_id: &str) -> Result<(Client, Source), ToolError> {
    let mut client = binding.connect().await?;
    let sources = client.list_sources(&binding.workspace_id).await?;
    let source = sources
        .sources
        .into_iter()
        .find(|source| source.id == source_id)
        .ok_or_else(|| {
            ToolError::protocol(
                ErrorCode::UnknownSource,
                format!(
                    "no source of the workspace {} has the ID {source_id}",
                    binding.workspace_id
                ),
            )
        })?;
    Ok((client, source))
}

async fn list_sources(binding: &Binding, given: Option<JsonObject>) -> Result<Value, ToolError> {
    let NoArguments {} = arguments(LIST_SOURCES, given)?;
    let mut client = binding.connect().await?;
    let list = client.list_sources(&binding.workspace_id).await?;
    let items = list
        .sources
        .iter()
        .map(|source| {
            json!({
                "id": source.id,
                "name": source.name,
                "kind": source.kind,
                "location": source.location,
            })
        })
        .collect();
    bound(
        fields([
            ("workspace_id", json!(binding.workspace_id)),
            ("session_id", json!(binding.session_id)),
        ]),
        "sources",
        items,
        binding.caps,
    )
}

async fn describe_schema(binding: &Binding, given: Option<JsonObject>) -> Result<Value, ToolError> {
    let SourceArguments { source_id } = arguments(DESCRIBE_SCHEMA, given)?;
    let (mut client, source) = source(binding, &source_id).await?;
    let schema = client.source_schema(&source.id).await?;
    let items = schema
        .tables
        .iter()
        .map(|table| {
            let columns: Vec<&str> = table
                .columns
                .iter()
                .map(|column| column.name.as_str())
                .collect();
            json!({
                "schema": table.schema,
                "name": table.name,
                "row_count": table.row_count,
                "columns": columns,
            })
        })
        .collect();
    bound(
        fields([
            ("source_id", json!(schema.source_id)),
            ("revision", json!(schema.revision)),
        ]),
        "tables",
        items,
        binding.caps,
    )
}

async fn describe_table(binding: &Binding, given: Option<JsonObject>) -> Result<Value, ToolError> {
    let TableArguments {
        source_id,
        table,
        schema,
    } = arguments(DESCRIBE_TABLE, given)?;
    let (mut client, source) = source(binding, &source_id).await?;
    let described = client.source_schema(&source.id).await?;
    let found = find_table(&described.tables, &table, schema.as_deref(), &source.name)?;
    bound(
        fields([
            ("source_id", json!(described.source_id)),
            ("revision", json!(described.revision)),
            ("schema", json!(found.schema)),
            ("table", json!(found.name)),
            ("row_count", json!(found.row_count)),
        ]),
        "columns",
        values(&found.columns)?,
        binding.caps,
    )
}

/// The table of `tables` named `name`, in `schema` when it is given: the one
/// with exactly that name, else the one whose name equals it without regard
/// to case.
fn find_table<'a>(
    tables: &'a [SchemaTable],
    name: &str,
    schema: Option<&str>,
    source: &str,
) -> Result<&'a SchemaTable, ToolError> {
    let in_schema =
        |table: &&SchemaTable| schema.is_none_or(|schema| table.schema.as_str() == schema);
    let exact: Vec<&SchemaTable> = tables
        .iter()
        .filter(in_schema)
        .filter(|table| table.name == name)
        .collect();
    let candidates = if exact.is_empty() {
        tables
            .iter()
            .filter(in_schema)
            .filter(|table| table.name.eq_ignore_ascii_case(name))
            .collect()
    } else {
        exact
    };
    match candidates.as_slice() {
        [table] => Ok(table),
        [] => Err(ToolError::new(
            UNKNOWN_TABLE,
            match schema {
                Some(schema) => format!("source {source} has no table {schema}.{name}"),
                None => format!("source {source} has no table {name}"),
            },
        )),
        several => {
            let names: Vec<String> = several
                .iter()
                .map(|table| format!("{}.{}", table.schema, table.name))
                .collect();
            Err(ToolError::new(
                AMBIGUOUS_TABLE,
                format!(
                    "source {source} has several tables named {name}: {}; give its schema",
                    names.join(", ")
                ),
            ))
        }
    }
}

async fn list_relationships(
    binding: &Binding,
    given: Option<JsonObject>,
) -> Result<Value, ToolError> {
    let RelationshipArguments { source_id, table } = arguments(LIST_RELATIONSHIPS, given)?;
    let (mut client, source) = source(binding, &source_id).await?;
    let shown = client.show_source(&source.id).await?;
    let graph = shown.graph.ok_or_else(|| {
        ToolError::protocol(
            ErrorCode::SourceNotDiscovered,
            format!(
                "source {} has no recorded discovery yet; discover it first",
                source.name
            ),
        )
    })?;
    let relationships = graph.relationships.iter().filter(|relationship| {
        table
            .as_deref()
            .is_none_or(|table| relationship.from.table == table || relationship.to.table == table)
    });
    bound(
        fields([
            ("source_id", json!(source.id)),
            ("revision", json!(graph.revision)),
        ]),
        "relationships",
        values(relationships)?,
        binding.caps,
    )
}

async fn get_semantic_model(
    binding: &Binding,
    given: Option<JsonObject>,
) -> Result<Value, ToolError> {
    let SourceArguments { source_id } = arguments(GET_SEMANTIC_MODEL, given)?;
    let (mut client, source) = source(binding, &source_id).await?;
    let model = client.semantic_model(&source.id).await?;
    bound(
        fields([
            ("source_id", json!(model.source_id)),
            ("revision", json!(model.revision)),
        ]),
        "entities",
        values(&model.entities)?,
        binding.caps,
    )
}

async fn resolve_term(binding: &Binding, given: Option<JsonObject>) -> Result<Value, ToolError> {
    let TermArguments {
        source_id,
        term,
        limit,
    } = arguments(RESOLVE_TERM, given)?;
    let (mut client, source) = source(binding, &source_id).await?;
    let resolved = client
        .resolve_terms(&source.id, &ResolveTermsRequest { query: term, limit })
        .await?;
    bound(
        fields([
            ("source_id", json!(resolved.source_id)),
            ("revision", json!(resolved.revision)),
        ]),
        "matches",
        values(&resolved.matches)?,
        binding.caps,
    )
}

async fn list_metrics(binding: &Binding, given: Option<JsonObject>) -> Result<Value, ToolError> {
    let MetricArguments { source_id, entity } = arguments(LIST_METRICS, given)?;
    let (mut client, source) = source(binding, &source_id).await?;
    let model = client.semantic_model(&source.id).await?;
    let items = model
        .entities
        .iter()
        .filter(|candidate| {
            entity
                .as_deref()
                .is_none_or(|entity| candidate.name == entity || candidate.table == entity)
        })
        .flat_map(|entity| {
            entity.measures.iter().map(|measure| {
                json!({
                    "name": measure.name,
                    "entity": entity.name,
                    "table": entity.table,
                    "agg": measure.agg,
                    "column": measure.column,
                    "grain": measure.grain,
                    "description": measure.description,
                    "synonyms": measure.synonyms,
                })
            })
        })
        .collect();
    bound(
        fields([
            ("source_id", json!(model.source_id)),
            ("revision", json!(model.revision)),
        ]),
        "metrics",
        items,
        binding.caps,
    )
}

async fn validate_sql(binding: &Binding, given: Option<JsonObject>) -> Result<Value, ToolError> {
    let ValidateArguments {
        source_id,
        statements,
    } = arguments(VALIDATE_SQL, given)?;
    if statements.is_empty() {
        return Err(ToolError::invalid_arguments(
            VALIDATE_SQL,
            "statements must hold at least one statement",
        ));
    }
    let (mut client, source) = source(binding, &source_id).await?;
    // A statement past the items cap would be dropped, so it is not sent.
    let dropped = statements.len() > binding.caps.max_items;
    let mut items = Vec::new();
    for (index, sql) in statements
        .into_iter()
        .take(binding.caps.max_items)
        .enumerate()
    {
        let validated = client
            .validate_statement(&source.id, &ValidateStatementRequest { sql })
            .await?;
        items.push(json!({
            "index": index,
            "route": validated.route,
            "read_only": validated.read_only,
            "refusal": validated.refusal,
        }));
    }
    bound_dropped(
        fields([("source_id", json!(source.id))]),
        "results",
        items,
        dropped,
        binding.caps,
    )
}

async fn get_verified_knowledge(
    binding: &Binding,
    given: Option<JsonObject>,
) -> Result<Value, ToolError> {
    let SourceArguments { source_id } = arguments(GET_VERIFIED_KNOWLEDGE, given)?;
    let (mut client, source) = source(binding, &source_id).await?;
    let knowledge = client.verified_knowledge(&source.id).await?;
    bound(
        fields([
            ("source_id", json!(knowledge.source_id)),
            ("revision", json!(knowledge.revision)),
        ]),
        "items",
        values(&knowledge.items)?,
        binding.caps,
    )
}

async fn execute_query(
    binding: &Binding,
    given: Option<JsonObject>,
    client_label: Option<ClientLabel>,
) -> Result<Value, ToolError> {
    let QueryArguments {
        source_id,
        statement,
        idempotency_key,
    } = arguments(EXECUTE_QUERY, given)?;
    let key = IdempotencyKey::new(idempotency_key).map_err(|_| {
        ToolError::invalid_arguments(
            EXECUTE_QUERY,
            format!(
                "idempotency_key must be 1 to {} printable ASCII characters without a space",
                IdempotencyKey::MAX_LEN
            ),
        )
    })?;
    let (mut client, source) = source(binding, &source_id).await?;
    let request = AgentQueryRequest {
        statement,
        source_id: source.id,
        client: client_label,
    };
    let queued = client
        .agent_query(&binding.session_id, &key, &request)
        .await?;
    let query = settle(&mut client, &queued.query.id, QUERY_WAIT).await?;
    let artifact_id = query.artifact_id.clone().ok_or_else(|| {
        ToolError::protocol(
            ErrorCode::Internal,
            format!("query {} completed without an artifact", query.id),
        )
    })?;
    let artifact = client.show_artifact(&artifact_id).await?.artifact;
    // The preview reads no more rows than the items cap could keep.
    let preview = PREVIEW_ROWS.min(cap_rows(binding));
    let page = client.artifact_page(&artifact.id, 0, preview).await?;
    let rows = rows::decode(&artifact.id, page)?;
    let dropped = u64::try_from(rows.len()).unwrap_or(u64::MAX) < artifact.row_count;
    bound_dropped(
        fields([
            ("query_id", json!(query.id)),
            ("sql_block_id", json!(query.block_id)),
            ("artifact_id", json!(artifact.id)),
            ("table_block_id", json!(query.table_block_id)),
            ("columns", columns(&artifact)),
            ("row_count", json!(artifact.row_count)),
            ("artifact_truncated", json!(artifact.truncated)),
        ]),
        "rows",
        rows,
        dropped,
        binding.caps,
    )
}

/// The items cap of `binding` as a number of rows.
fn cap_rows(binding: &Binding) -> u64 {
    u64::try_from(binding.caps.max_items).unwrap_or(u64::MAX)
}

/// The columns of `artifact`, each its `name` and its Arrow `type`.
fn columns(artifact: &Artifact) -> Value {
    Value::Array(
        artifact
            .schema
            .iter()
            .map(|column| json!({"name": column.name, "type": column.data_type}))
            .collect(),
    )
}

/// What reads a query's current state, the daemon's client or, in the unit
/// tests, a script of states.
trait QueryReader {
    /// The query `query_id` as it is now.
    async fn read(&mut self, query_id: &str) -> Result<Query, ClientError>;
}

impl QueryReader for Client {
    async fn read(&mut self, query_id: &str) -> Result<Query, ClientError> {
        Ok(self.show_query(query_id).await?.query)
    }
}

/// The query `query_id` once it is `completed`, read through `reader` until
/// it leaves `queued` and `running` or until `wait` has passed.
///
/// A query that failed is the tool error of its error code, such as
/// `read_only`, `statement_timeout`, `query_failed` or `quota_exceeded`; one
/// that was cancelled or interrupted is `query_not_completed`; one still
/// queued or running after `wait` is `query_still_running`, naming the query,
/// which keeps running in the daemon.
async fn settle(
    reader: &mut impl QueryReader,
    query_id: &str,
    wait: Duration,
) -> Result<Query, ToolError> {
    let deadline = Instant::now() + wait;
    let mut pause = FIRST_POLL;
    loop {
        let query = reader.read(query_id).await?;
        match &query.state {
            ExecutionState::Completed => return Ok(query),
            ExecutionState::Failed => {
                let (code, message) = query.error.map_or_else(
                    || {
                        (
                            ErrorCode::QueryFailed.as_str().to_owned(),
                            "the query failed".to_owned(),
                        )
                    },
                    |error| (error.code.as_str().to_owned(), error.message),
                );
                return Err(ToolError::new(
                    code,
                    format!("query {query_id} failed: {message}"),
                ));
            }
            ExecutionState::Queued | ExecutionState::Running => {}
            ended @ (ExecutionState::Cancelled
            | ExecutionState::Interrupted
            | ExecutionState::Unknown(_)) => {
                return Err(ToolError::new(
                    QUERY_NOT_COMPLETED,
                    format!("query {query_id} ended {} without a result", ended.as_str()),
                ));
            }
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(ToolError::new(
                QUERY_STILL_RUNNING,
                format!(
                    "query {query_id} is still {} after {} seconds; it keeps running, and a call \
                     with the same idempotency_key and arguments waits for it again",
                    query.state.as_str(),
                    wait.as_secs()
                ),
            ));
        }
        tokio::time::sleep(pause.min(deadline - now)).await;
        pause = (pause * 2).min(MAX_POLL);
    }
}

async fn inspect_artifact(
    binding: &Binding,
    given: Option<JsonObject>,
) -> Result<Value, ToolError> {
    let PageArguments {
        artifact_id,
        offset,
        limit,
    } = arguments(INSPECT_ARTIFACT, given)?;
    let offset = offset.unwrap_or(0);
    let limit = limit.unwrap_or(PREVIEW_ROWS);
    if !(1..=DEFAULT_MAX_ITEMS).contains(&limit) {
        return Err(ToolError::invalid_arguments(
            INSPECT_ARTIFACT,
            format!("limit must be from 1 to {DEFAULT_MAX_ITEMS}"),
        ));
    }
    let mut client = binding.connect().await?;
    let unknown = || {
        ToolError::protocol(
            ErrorCode::UnknownArtifact,
            format!(
                "no artifact of the workspace {} has the ID {artifact_id}",
                binding.workspace_id
            ),
        )
    };
    // An artifact no one has and one of another workspace are refused alike.
    let refused = |error: ClientError| match &error {
        ClientError::Refused(body) if body.code == ErrorCode::UnknownArtifact => unknown(),
        _ => ToolError::from(error),
    };
    let artifact = client
        .show_artifact(&artifact_id)
        .await
        .map_err(refused)?
        .artifact;
    if artifact.workspace_id != binding.workspace_id {
        return Err(unknown());
    }
    let wanted = limit.min(cap_rows(binding));
    let page = client
        .artifact_page(&artifact.id, offset, wanted)
        .await
        .map_err(refused)?;
    let rows = rows::decode(&artifact.id, page)?;
    let row_count = artifact.row_count;
    // The caps cut the page when it holds fewer rows than were asked for and
    // remain.
    let asked = limit.min(row_count.saturating_sub(offset));
    let dropped = u64::try_from(rows.len()).unwrap_or(u64::MAX) < asked;
    let columns = columns(&artifact);
    bound_with("rows", rows, dropped, binding.caps, |kept| {
        let next = offset.saturating_add(u64::try_from(kept).unwrap_or(u64::MAX));
        fields([
            ("artifact_id", json!(artifact.id)),
            ("columns", columns.clone()),
            ("row_count", json!(row_count)),
            ("offset", json!(offset)),
            (
                "next_offset",
                if next < row_count {
                    json!(next)
                } else {
                    Value::Null
                },
            ),
        ])
    })
}

#[cfg(test)]
mod tests {
    use noetaxis_protocol::SchemaColumn;

    use super::*;

    fn table(schema: &str, name: &str) -> SchemaTable {
        SchemaTable {
            schema: schema.to_owned(),
            name: name.to_owned(),
            row_count: Some(1),
            columns: vec![SchemaColumn {
                name: "id".to_owned(),
                declared_type: None,
                nullable: None,
                ordinal: None,
                constraints: Vec::new(),
            }],
        }
    }

    #[test]
    fn the_tools_are_declared_in_order_with_object_schemas_that_allow_nothing_else() {
        let tools = declared();
        let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_ref()).collect();
        assert_eq!(
            names,
            [
                "list_sources",
                "describe_schema",
                "describe_table",
                "list_relationships",
                "get_semantic_model",
                "resolve_term",
                "list_metrics",
                "validate_sql",
                "get_verified_knowledge",
                "execute_query",
                "inspect_artifact",
            ]
        );
        for tool in &tools {
            let schema = &tool.input_schema;
            assert_eq!(schema.get("type"), Some(&json!("object")), "{}", tool.name);
            assert_eq!(
                schema.get("additionalProperties"),
                Some(&json!(false)),
                "{}",
                tool.name
            );
            let properties = schema.get("properties").and_then(Value::as_object).unwrap();
            for required in schema
                .get("required")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                assert!(
                    properties.contains_key(required.as_str().unwrap()),
                    "{}: {required}",
                    tool.name
                );
            }
            assert!(
                tool.description
                    .as_deref()
                    .is_some_and(|text| !text.is_empty())
            );
            // Every tool but execute_query only reads; none destroys
            // anything, and a repeated call has no further effect.
            let annotations = tool.annotations.as_ref().unwrap();
            assert_eq!(
                annotations.read_only_hint,
                Some(tool.name != EXECUTE_QUERY),
                "{}",
                tool.name
            );
            assert_eq!(annotations.destructive_hint, Some(false), "{}", tool.name);
            assert_eq!(annotations.idempotent_hint, Some(true), "{}", tool.name);
        }
        // The idempotency key takes what the protocol takes as a key.
        let execute = tools
            .iter()
            .find(|tool| tool.name == EXECUTE_QUERY)
            .unwrap();
        let key = &execute.input_schema["properties"]["idempotency_key"];
        assert_eq!(key["maxLength"], json!(IdempotencyKey::MAX_LEN));
        assert_eq!(key["pattern"], json!("^[!-~]+$"));
    }

    #[test]
    fn query_and_page_arguments_are_checked_before_anything_is_asked() {
        let given = json!({"source_id": "src_x", "statement": "SELECT 1", "idempotency_key": "k"});
        let parsed: QueryArguments = arguments(EXECUTE_QUERY, given.as_object().cloned()).unwrap();
        assert_eq!(parsed.idempotency_key, "k");
        let missing = arguments::<QueryArguments>(
            EXECUTE_QUERY,
            json!({"source_id": "src_x", "statement": "SELECT 1"})
                .as_object()
                .cloned(),
        )
        .unwrap_err();
        assert!(missing.message().contains("idempotency_key"), "{missing:?}");
        let negative = arguments::<PageArguments>(
            INSPECT_ARTIFACT,
            json!({"artifact_id": "art_x", "offset": -1})
                .as_object()
                .cloned(),
        )
        .unwrap_err();
        assert_eq!(negative.code(), "invalid_arguments");
        let page: PageArguments = arguments(
            INSPECT_ARTIFACT,
            json!({"artifact_id": "art_x"}).as_object().cloned(),
        )
        .unwrap();
        assert_eq!((page.offset, page.limit), (None, None));
    }

    /// A reader that answers `states` in order, then the last one forever.
    struct Script {
        states: Vec<Query>,
        reads: usize,
    }

    impl QueryReader for Script {
        async fn read(&mut self, query_id: &str) -> Result<Query, ClientError> {
            assert_eq!(query_id, "qry_a");
            let index = self.reads.min(self.states.len() - 1);
            self.reads += 1;
            Ok(self.states[index].clone())
        }
    }

    fn query(state: &str, error: Option<(&str, &str)>) -> Query {
        serde_json::from_value(json!({
            "id": "qry_a",
            "workspace_id": "ws_a",
            "session_id": "ses_a",
            "block_id": "blk_a",
            "source_id": "src_a",
            "statement": "SELECT 1",
            "state": state,
            "error": error.map(|(code, message)| json!({"code": code, "message": message})),
            "artifact_id": (state == "completed").then_some("art_a"),
            "created_at": 1,
            "updated_at": 2,
        }))
        .unwrap()
    }

    /// What `settle` answers for `states` within `wait`, and how many reads
    /// it made.
    fn settled(states: Vec<Query>, wait: Duration) -> (Result<Query, ToolError>, usize) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let mut script = Script { states, reads: 0 };
        let result = runtime.block_on(settle(&mut script, "qry_a", wait));
        (result, script.reads)
    }

    #[test]
    fn a_query_is_waited_for_until_its_final_state_or_the_deadline() {
        let (done, reads) = settled(
            vec![
                query("queued", None),
                query("running", None),
                query("running", None),
                query("completed", None),
            ],
            QUERY_WAIT,
        );
        assert_eq!(done.unwrap().artifact_id.as_deref(), Some("art_a"));
        assert_eq!(reads, 4);

        // A failed query is the tool error of its own code.
        let (failed, _) = settled(
            vec![
                query("running", None),
                query("failed", Some(("read_only", "a write"))),
            ],
            QUERY_WAIT,
        );
        let failed = failed.unwrap_err();
        assert_eq!(failed.code(), "read_only");
        assert_eq!(failed.message(), "query qry_a failed: a write");
        let (timeout, _) = settled(
            vec![query("failed", Some(("statement_timeout", "too long")))],
            QUERY_WAIT,
        );
        assert_eq!(timeout.unwrap_err().code(), "statement_timeout");
        for state in ["cancelled", "interrupted", "paused"] {
            let (ended, _) = settled(vec![query(state, None)], QUERY_WAIT);
            let ended = ended.unwrap_err();
            assert_eq!(ended.code(), QUERY_NOT_COMPLETED, "{state}");
            assert!(ended.message().contains(state), "{ended:?}");
        }

        // A query still running at the deadline is named, so a retry with
        // the same key finds it again.
        let (running, reads) = settled(vec![query("running", None)], Duration::from_millis(60));
        let running = running.unwrap_err();
        assert_eq!(running.code(), QUERY_STILL_RUNNING);
        assert!(running.message().contains("qry_a"), "{running:?}");
        assert!(running.message().contains("idempotency_key"), "{running:?}");
        assert!(reads >= 2, "{reads}");
    }

    #[test]
    fn arguments_are_refused_with_invalid_arguments_and_absent_ones_are_empty() {
        let none: NoArguments = arguments(LIST_SOURCES, None).unwrap();
        let NoArguments {} = none;
        let unknown =
            arguments::<NoArguments>(LIST_SOURCES, json!({"extra": 1}).as_object().cloned())
                .unwrap_err();
        assert_eq!(unknown.code(), "invalid_arguments");
        let missing = arguments::<TableArguments>(
            DESCRIBE_TABLE,
            json!({"source_id": "src_x"}).as_object().cloned(),
        )
        .unwrap_err();
        assert_eq!(missing.code(), "invalid_arguments");
        assert!(missing.message().contains("table"), "{missing:?}");
        let wrong = arguments::<ValidateArguments>(
            VALIDATE_SQL,
            json!({"source_id": "src_x", "statements": "SELECT 1"})
                .as_object()
                .cloned(),
        )
        .unwrap_err();
        assert_eq!(wrong.code(), "invalid_arguments");
    }

    #[test]
    fn a_table_is_found_exactly_then_without_case_and_else_refused() {
        let tables = [
            table("main", "Orders"),
            table("main", "orders_archive"),
            table("sales", "Users"),
            table("crm", "Users"),
        ];
        assert_eq!(
            find_table(&tables, "Orders", None, "shop").unwrap().name,
            "Orders"
        );
        assert_eq!(
            find_table(&tables, "orders", None, "shop").unwrap().name,
            "Orders"
        );
        assert_eq!(
            find_table(&tables, "Users", Some("crm"), "shop")
                .unwrap()
                .schema,
            "crm"
        );
        let ambiguous = find_table(&tables, "Users", None, "shop").unwrap_err();
        assert_eq!(ambiguous.code(), AMBIGUOUS_TABLE);
        assert!(ambiguous.message().contains("sales.Users"), "{ambiguous:?}");
        let unknown = find_table(&tables, "Nope", None, "shop").unwrap_err();
        assert_eq!(unknown.code(), UNKNOWN_TABLE);
        assert_eq!(unknown.message(), "source shop has no table Nope");
        let elsewhere = find_table(&tables, "Orders", Some("sales"), "shop").unwrap_err();
        assert_eq!(elsewhere.message(), "source shop has no table sales.Orders");
    }
}
