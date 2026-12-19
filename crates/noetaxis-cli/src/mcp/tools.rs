//! The tools of `noetaxis mcp`: the read tools of discovery ([ADR 0033]), the
//! query tools ([ADR 0038]), the correction proposal and, for a server bound
//! to an Agent block, the permission tool ([ADR 0041]), their declarations
//! with their JSON Schema inputs, and what each call asks the daemon.
//! [`declared`] lists them in the order of the table below, the read tools
//! first and the permission tool last, only when the server is bound to an
//! Agent block, and the unit tests check that order and every schema, so a
//! test names the tool set without counting it.
//!
//! Every tool but `execute_query` and `propose_semantic_correction` only
//! reads: it changes no workspace, session, source, block, query, artifact,
//! approval, graph or query policy, records no event and takes no
//! idempotency key.
//! `execute_query` and `propose_semantic_correction` record workspace state,
//! each with the idempotency key the agent gives.
//! `execute_query` runs one read-only statement as an agent query of the
//! bound session, so the daemon records its SQL block, query, artifact and
//! Table block, attributed to the principal it authenticated, under the
//! workspace's query policy; it then waits, within [`QUERY_WAIT`], for the
//! query's final state and answers a bounded preview of its rows.
//! `inspect_artifact` reads a bounded page of an artifact of the bound
//! workspace.
//!
//! `propose_semantic_correction` proposes a verdict on one relationship of a
//! source's graph as a correction proposal of the bound session: the daemon
//! records a pending approval of it, attributed to the principal it
//! authenticated, and writes nothing to the graph; only a person's approving
//! decision, from `noetaxis daemon approval` as the local owner or an
//! enrolled device, makes the daemon record the verdict through the graph's
//! one decision path.
//! The tool then waits for the approval to leave `pending`, reading it as
//! [`settle`] reads a query, within the approval's own timeout and
//! [`APPROVAL_WAIT_MARGIN`] ([`approval_wait`]), and answers its outcome,
//! `approved`, `denied` or `timed_out`, as a result: a denial and the
//! timeout, which only ever denies, are answers, not tool errors.
//! No tool lists, shows or answers approvals, so an agent cannot settle its
//! own proposal through this server.
//!
//! `permission_prompt` is the tool Claude Code asks before it uses a tool,
//! named by `--permission-prompt-tool` in the arguments of an Agent block's
//! turn, and declared only by a server bound to an Agent block
//! (`--agent-block`); a server bound to none answers a call of it as of an
//! unknown tool.
//! Its input and its answer are those of Claude Code's permission prompt
//! tool: it takes `tool_name`, `input` and `tool_use_id`, other fields being
//! ignored, and answers one text block holding
//! `{"behavior":"allow","updatedInput":<INPUT>}`, the input it was given
//! unchanged, or `{"behavior":"deny","message":<WHY>}`, and no structured
//! content, since Claude Code 2.1.353 refuses a permission answer that has
//! any as "Permission prompt tool returned an invalid result".
//! It sends the request to the daemon as a permission request of the bound
//! block, with the idempotency key `permission-<BLOCK_ID>-<TOOL_USE_ID>`,
//! and the daemon decides it by the tool's name and the workspace's
//! approval policy alone: `allow` is answered allow at once; `pending` names
//! an approval, which the tool waits for as `propose_semantic_correction`
//! waits for its own ([`decision`], [`approval_wait`]), answering allow when
//! it is approved and deny when a person denied it or its timeout did.
//! Every other end is deny, never allow and never a tool error: a `deny`
//! answer, arguments it cannot read or without a `tool_use_id`, a daemon
//! that refuses the request, cannot be reached or does not settle the
//! approval within the wait, and an outcome or state this server does not
//! know; its message names the error's code and message
//! ([`ToolError::describe`]).
//! Its answer is not bounded by `--max-items` or `--max-bytes`: Claude Code
//! needs the input whole, and the input is what Claude Code sent.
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
//! | `propose_semantic_correction` | `source_id`, `relationship_key`, `verdict`, `reason`?, `idempotency_key` | list sources, propose correction, show approval until settled | none |
//! | `permission_prompt` | `tool_name`, `input`, `tool_use_id`? | request a tool permission, show approval until settled | none, and no `truncated` |
//!
//! Each successful result is bounded by [`super::bounds`]; rows are decoded
//! by [`super::rows`].
//!
//! [ADR 0030]: ../../../../docs/decisions/0030-protocol-read-operations-for-discovery.md
//! [ADR 0033]: ../../../../docs/decisions/0033-mcp-read-tools-and-output-bounds.md
//! [ADR 0038]: ../../../../docs/decisions/0038-mcp-query-tools.md
//! [ADR 0041]: ../../../../docs/decisions/0041-claude-code-adapter.md

use std::sync::Arc;
use std::time::Duration;

use noetaxis_protocol::{
    AgentPermissionOutcome, AgentPermissionRequest, AgentQueryRequest, Approval, ApprovalAction,
    ApprovalDecider, ApprovalState, Artifact, ClientLabel, CorrectionVerdict, ErrorCode,
    ExecutionState, IdempotencyKey, MAX_CORRECTION_REASON_LEN, MAX_TERM_MATCHES,
    ProposeCorrectionRequest, Query, ResolveTermsRequest, SchemaTable, Source,
    ValidateStatementRequest,
};
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tokio::time::Instant;

use super::Binding;
use super::bounds::{DEFAULT_MAX_ITEMS, bound, bound_dropped, bound_fields, bound_with};
use super::error::{
    AMBIGUOUS_TABLE, APPROVAL_STILL_PENDING, QUERY_NOT_COMPLETED, QUERY_STILL_RUNNING, ToolError,
    UNKNOWN_TABLE,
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
/// Proposes a verdict on a relationship and waits for a person's decision.
const PROPOSE_SEMANTIC_CORRECTION: &str = "propose_semantic_correction";
/// Answers Claude Code's permission request for a tool of the bound Agent
/// block; the name the daemon's Agent block arguments give
/// `--permission-prompt-tool`, after the server's prefix.
pub(crate) const PERMISSION_PROMPT: &str = "permission_prompt";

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

/// How much longer than an approval's own timeout
/// `propose_semantic_correction` waits for it, for the daemon's timeout to
/// deny it and for the read that sees the denial.
pub(crate) const APPROVAL_WAIT_MARGIN: Duration = Duration::from_secs(5);

/// The declarations of every tool, in the order `tools/list` lists them;
/// the permission tool last, only for a server `bound` to an Agent block.
pub(crate) fn declared(bound: bool) -> Vec<Tool> {
    let source_id = || {
        json!({
            "type": "string",
            "description": "The ID of a source of the bound workspace, as list_sources gives it, \
                            such as src_01jfz8m7r1n5c2h3k4p5q6r7sb."
        })
    };
    let mut tools = vec![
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
        tool(
            PROPOSE_SEMANTIC_CORRECTION,
            "Propose semantic correction",
            "Proposes a verdict on one relationship of a source's graph, accepted when it holds \
             or rejected when it does not, and waits for a person to decide. The daemon records \
             the proposal as a pending approval of the bound session, attributed to this \
             connection, and changes nothing in the graph; a person approves or denies it with \
             noetaxis daemon approval, on the daemon's machine or an enrolled device, and no \
             tool of this server can. Only an approval makes the daemon record the verdict, so \
             that get_verified_knowledge shows the relationship approved with it. The call \
             answers the outcome: approved, denied, or timed_out when no one decided within \
             the workspace's approval timeout, which denies. A denial changes nothing. A call \
             with the same idempotency_key and arguments reaches the same approval and waits \
             for it again.",
            json!({
                "source_id": source_id(),
                "relationship_key": {
                    "type": "string",
                    "minLength": 1,
                    "description": "The relationship's key as list_relationships gives it, \
                                    such as Shipments.order_id->Orders.id."
                },
                "verdict": {
                    "type": "string",
                    "enum": [
                        CorrectionVerdict::Accepted.as_str(),
                        CorrectionVerdict::Rejected.as_str()
                    ],
                    "description": "accepted when the relationship holds, rejected when it \
                                    does not."
                },
                "reason": {
                    "type": "string",
                    "maxLength": MAX_CORRECTION_REASON_LEN,
                    "description": "Why the verdict holds, for the person who decides: at most \
                                    1024 bytes without a control character."
                },
                "idempotency_key": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": IdempotencyKey::MAX_LEN,
                    "pattern": "^[!-~]+$",
                    "description": "A key the agent chooses for this proposal, 1 to 128 \
                                    printable ASCII characters without a space, new for each \
                                    new proposal. Calling again with the same key and \
                                    arguments, such as after the MCP client stopped waiting, \
                                    reaches the same approval."
                }
            }),
            &[
                "source_id",
                "relationship_key",
                "verdict",
                "idempotency_key",
            ],
            Effect::Records,
        ),
    ];
    if bound {
        tools.push(permission_tool());
    }
    tools
}

/// The declaration of `permission_prompt`, whose input is the one Claude
/// Code passes to a permission prompt tool, other fields allowed.
fn permission_tool() -> Tool {
    let mut schema = JsonObject::new();
    schema.insert("type".to_owned(), json!("object"));
    schema.insert(
        "properties".to_owned(),
        json!({
            "tool_name": {
                "type": "string",
                "minLength": 1,
                "description": "The name of the tool Claude Code asks to use, such as Bash or \
                                mcp__noetaxis__execute_query."
            },
            "input": {
                "type": "object",
                "description": "The input Claude Code would call the tool with."
            },
            "tool_use_id": {
                "type": "string",
                "minLength": 1,
                "description": "The ID of the tool call, under which the daemon records the \
                                request and its outcome; a request without it is denied."
            }
        }),
    );
    schema.insert("required".to_owned(), json!(["tool_name", "input"]));
    let title = "Permission prompt";
    Tool::new(
        PERMISSION_PROMPT,
        "Answers Claude Code's request to use a tool in the Agent block this server runs for, \
         with behavior allow and the tool's input as updatedInput, or behavior deny and a \
         message. The daemon records the request and its outcome in the block's transcript \
         and decides it by the tool's name and the workspace's approval policy: a tool on its \
         Claude Code allow list is allowed at once; any other tool waits for a person to \
         approve or deny it with noetaxis daemon approval, on the daemon's machine or an \
         enrolled device, or for the workspace's approval timeout, which denies. Anything \
         else, an error included, is a denial; nothing but the allow list or an approval \
         allows a tool.",
        Arc::new(schema),
    )
    .with_title(title)
    .with_annotations(
        ToolAnnotations::with_title(title)
            .read_only(false)
            .destructive(false)
            .idempotent(true)
            .open_world(false),
    )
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
/// tool has that name, as for `permission_prompt` on a server bound to no
/// Agent block; `client` is the label the MCP client reported in its
/// handshake, which `execute_query` and `propose_semantic_correction` pass
/// on as reported by the client.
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
        PROPOSE_SEMANTIC_CORRECTION => {
            propose_semantic_correction(binding, arguments, client).await
        }
        PERMISSION_PROMPT => match &binding.agent_block_id {
            Some(block_id) => Ok(permission_prompt(binding, block_id, arguments)
                .await
                .into_value()),
            None => return None,
        },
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
struct CorrectionArguments {
    source_id: String,
    relationship_key: String,
    verdict: CorrectionVerdict,
    #[serde(default)]
    reason: Option<String>,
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
    let key = agent_key(EXECUTE_QUERY, idempotency_key)?;
    let (mut client, source) = source(binding, &source_id).await?;
    let request = AgentQueryRequest {
        statement,
        source_id: source.id,
        client: client_label,
        agent_block_id: binding.agent_block_id.clone(),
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

/// The idempotency key `given` to `tool`, refused with `invalid_arguments`
/// unless the protocol takes it as a key.
fn agent_key(tool: &str, given: String) -> Result<IdempotencyKey, ToolError> {
    IdempotencyKey::new(given).map_err(|_| {
        ToolError::invalid_arguments(
            tool,
            format!(
                "idempotency_key must be 1 to {} printable ASCII characters without a space",
                IdempotencyKey::MAX_LEN
            ),
        )
    })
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

async fn propose_semantic_correction(
    binding: &Binding,
    given: Option<JsonObject>,
    client_label: Option<ClientLabel>,
) -> Result<Value, ToolError> {
    let CorrectionArguments {
        source_id,
        relationship_key,
        verdict,
        reason,
        idempotency_key,
    } = arguments(PROPOSE_SEMANTIC_CORRECTION, given)?;
    let key = agent_key(PROPOSE_SEMANTIC_CORRECTION, idempotency_key)?;
    let (mut client, source) = source(binding, &source_id).await?;
    let request = ProposeCorrectionRequest {
        source_id: source.id,
        relationship_key,
        verdict,
        reason,
        client: client_label,
    };
    let proposed = client
        .propose_correction(&binding.session_id, &key, &request)
        .await?;
    // A repeated call is answered with the approval as it was first
    // proposed, so it is read again until it is settled either way.
    let wait = approval_wait(&proposed.approval);
    let approval = decision(&mut client, &proposed.approval.id, wait).await?;
    let (source_id, relationship_key, verdict) = match &approval.action {
        ApprovalAction::SemanticCorrection {
            source_id,
            relationship_key,
            verdict,
            ..
        } => (source_id.clone(), relationship_key.clone(), *verdict),
        // The approval of a proposal is always a correction; any other
        // action is reported with what the call proposed.
        ApprovalAction::ClaudeCodeTool { .. } | ApprovalAction::Unknown => {
            (request.source_id, request.relationship_key, request.verdict)
        }
    };
    bound_fields(
        fields([
            ("approval_id", json!(approval.id)),
            ("outcome", json!(outcome(&approval))),
            ("decided_by", json!(approval.decided_by)),
            ("source_id", json!(source_id)),
            ("relationship_key", json!(relationship_key)),
            ("verdict", json!(verdict)),
        ]),
        binding.caps,
    )
}

/// How long `propose_semantic_correction` waits for `approval` to settle:
/// its own timeout, from `requested_at` to `expires_at` on the daemon's
/// clock, and [`APPROVAL_WAIT_MARGIN`].
/// The wait starts when the server has read the approval pending, at or
/// after it was requested, so it never ends before the daemon's timeout
/// denies the approval, whatever the server's own clock says.
fn approval_wait(approval: &Approval) -> Duration {
    let timeout = approval.expires_at.saturating_sub(approval.requested_at);
    Duration::from_millis(u64::try_from(timeout).unwrap_or(0)) + APPROVAL_WAIT_MARGIN
}

/// The outcome of the settled `approval`: `approved`, `timed_out` for one
/// its timeout denied, or `denied` for one a person denied.
fn outcome(approval: &Approval) -> &'static str {
    match (&approval.state, &approval.decided_by) {
        (ApprovalState::Approved, _) => "approved",
        (_, Some(ApprovalDecider::Timeout)) => "timed_out",
        _ => "denied",
    }
}

/// The arguments of `permission_prompt`: what Claude Code passes to a
/// permission prompt tool; any other field is ignored.
#[derive(Debug, serde::Deserialize)]
struct PermissionArguments {
    tool_name: String,
    input: Value,
    #[serde(default)]
    tool_use_id: Option<String>,
}

/// What `permission_prompt` answers Claude Code.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Answer {
    /// Use the tool with this input, the one Claude Code gave.
    Allow(Value),
    /// Do not use the tool, for this reason.
    Deny(String),
}

impl Answer {
    /// The answer in the shape of Claude Code's permission prompt tool.
    fn into_value(self) -> Value {
        match self {
            Self::Allow(input) => json!({"behavior": "allow", "updatedInput": input}),
            Self::Deny(message) => json!({"behavior": "deny", "message": message}),
        }
    }
}

/// Answers Claude Code's permission request `given` for a tool of the Agent
/// block `block_id`; see the module documentation.
async fn permission_prompt(binding: &Binding, block_id: &str, given: Option<JsonObject>) -> Answer {
    let PermissionArguments {
        tool_name,
        input,
        tool_use_id,
    } = match arguments(PERMISSION_PROMPT, given) {
        Ok(read) => read,
        Err(error) => return Answer::Deny(error.describe()),
    };
    let Some(tool_use_id) = tool_use_id.filter(|id| !id.is_empty()) else {
        return Answer::Deny(
            "the permission request names no tool_use_id, so it cannot be recorded".to_owned(),
        );
    };
    let Ok(key) = IdempotencyKey::new(format!("permission-{block_id}-{tool_use_id}")) else {
        return Answer::Deny(format!(
            "the tool_use_id {tool_use_id} cannot name a permission request: it is too long or \
             not printable ASCII"
        ));
    };
    let request = AgentPermissionRequest {
        tool_name,
        input,
        tool_use_id,
    };
    match ask(binding, block_id, &key, &request).await {
        Ok(None) => Answer::Allow(request.input),
        Ok(Some(reason)) => Answer::Deny(reason),
        Err(error) => Answer::Deny(error.describe()),
    }
}

/// Sends the permission request `request` of the Agent block `block_id`
/// under `key` and waits for its approval when one decides it: `None` when
/// the tool is allowed, else why it is denied.
async fn ask(
    binding: &Binding,
    block_id: &str,
    key: &IdempotencyKey,
    request: &AgentPermissionRequest,
) -> Result<Option<String>, ToolError> {
    let mut client = binding.connect().await?;
    let answered = client
        .request_agent_permission(block_id, key, request)
        .await?;
    match (&answered.outcome, answered.approval) {
        (AgentPermissionOutcome::Allow, _) => Ok(None),
        (AgentPermissionOutcome::Pending, Some(pending)) => {
            if !asks_for(&pending, block_id, &request.tool_name) {
                return Ok(Some(format!(
                    "approval {} is not the approval of this permission request",
                    pending.id
                )));
            }
            let approval = decision(&mut client, &pending.id, approval_wait(&pending)).await?;
            Ok(match outcome(&approval) {
                "approved" => None,
                "timed_out" => Some(format!(
                    "approval {} was denied by the workspace's approval timeout",
                    approval.id
                )),
                _ => Some(format!("approval {} was denied", approval.id)),
            })
        }
        (AgentPermissionOutcome::Deny, _) => {
            Ok(Some(answered.message.unwrap_or_else(|| {
                format!("the daemon denied the tool {}", request.tool_name)
            })))
        }
        (other, _) => Ok(Some(format!(
            "the daemon answered {other}, which this server does not take for an allow"
        ))),
    }
}

/// Whether `approval` asks to let Claude Code use `tool` in the Agent block
/// `block_id`.
fn asks_for(approval: &Approval, block_id: &str, tool: &str) -> bool {
    matches!(
        &approval.action,
        ApprovalAction::ClaudeCodeTool { tool: asked, block_id: of, .. }
            if asked == tool && of == block_id
    )
}

/// What reads an approval's current state, the daemon's client or, in the
/// unit tests, a script of states.
trait ApprovalReader {
    /// The approval `approval_id` as it is now.
    async fn read(&mut self, approval_id: &str) -> Result<Approval, ClientError>;
}

impl ApprovalReader for Client {
    async fn read(&mut self, approval_id: &str) -> Result<Approval, ClientError> {
        Ok(self.show_approval(approval_id).await?.approval)
    }
}

/// The approval `approval_id` once it is `approved` or `denied`, read
/// through `reader` until it leaves `pending` or until `wait` has passed,
/// with the pauses of [`settle`].
///
/// A read that fails is the tool error of its failure, `daemon_unreachable`
/// for a lost connection, so the call never waits on a daemon that is gone;
/// an approval in a state this server does not know is `internal`; one still
/// pending after `wait` is `approval_still_pending`, naming the approval,
/// which stays pending in the daemon.
async fn decision(
    reader: &mut impl ApprovalReader,
    approval_id: &str,
    wait: Duration,
) -> Result<Approval, ToolError> {
    let deadline = Instant::now() + wait;
    let mut pause = FIRST_POLL;
    loop {
        let approval = reader.read(approval_id).await?;
        match &approval.state {
            ApprovalState::Approved | ApprovalState::Denied => return Ok(approval),
            ApprovalState::Pending => {}
            ApprovalState::Unknown(state) => {
                return Err(ToolError::protocol(
                    ErrorCode::Internal,
                    format!("approval {approval_id} is {state}, a state this server does not know"),
                ));
            }
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(ToolError::new(
                APPROVAL_STILL_PENDING,
                format!(
                    "approval {approval_id} is still pending after {} seconds; it stays pending \
                     until a person decides it or its timeout denies it, and a call with the \
                     same idempotency_key and arguments waits for it again",
                    wait.as_secs()
                ),
            ));
        }
        tokio::time::sleep(pause.min(deadline - now)).await;
        pause = (pause * 2).min(MAX_POLL);
    }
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
        let tools = declared(false);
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
                "propose_semantic_correction",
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
            // Every tool but execute_query and propose_semantic_correction
            // only reads; none destroys anything, and a repeated call has no
            // further effect.
            let records =
                [EXECUTE_QUERY, PROPOSE_SEMANTIC_CORRECTION].contains(&tool.name.as_ref());
            let annotations = tool.annotations.as_ref().unwrap();
            assert_eq!(annotations.read_only_hint, Some(!records), "{}", tool.name);
            assert_eq!(annotations.destructive_hint, Some(false), "{}", tool.name);
            assert_eq!(annotations.idempotent_hint, Some(true), "{}", tool.name);
            // The tools that record take the agent's idempotency key, which
            // is what the protocol takes as a key.
            let key = &tool.input_schema["properties"]["idempotency_key"];
            if records {
                assert_eq!(key["maxLength"], json!(IdempotencyKey::MAX_LEN));
                assert_eq!(key["pattern"], json!("^[!-~]+$"));
            } else {
                assert_eq!(key, &Value::Null, "{}", tool.name);
            }
        }
        // The proposal names one of the protocol's verdicts, a reason within
        // the protocol's bound, and no decision.
        let propose = tools
            .iter()
            .find(|tool| tool.name == PROPOSE_SEMANTIC_CORRECTION)
            .unwrap();
        let properties = &propose.input_schema["properties"];
        assert_eq!(
            properties["verdict"]["enum"],
            json!(["accepted", "rejected"])
        );
        assert_eq!(
            properties["reason"]["maxLength"],
            json!(MAX_CORRECTION_REASON_LEN)
        );
        assert_eq!(properties["decision"], Value::Null);
        // No tool answers an approval.
        for tool in &tools {
            for word in ["approve", "deny", "decide", "answer"] {
                assert!(!tool.name.contains(word), "{}", tool.name);
            }
        }
    }

    #[test]
    fn only_a_server_bound_to_an_agent_block_declares_the_permission_tool_last() {
        let unbound = declared(false);
        let bound = declared(true);
        assert_eq!(bound.len(), unbound.len() + 1);
        for (left, right) in unbound.iter().zip(&bound) {
            assert_eq!(left.name, right.name);
            assert_eq!(left.input_schema, right.input_schema);
        }
        let permission = bound.last().unwrap();
        assert_eq!(permission.name, PERMISSION_PROMPT);
        assert!(unbound.iter().all(|tool| tool.name != PERMISSION_PROMPT));
        // The input of a permission prompt tool, other fields allowed, as
        // Claude Code may pass more.
        let schema = &permission.input_schema;
        assert_eq!(schema.get("type"), Some(&json!("object")));
        assert_eq!(schema.get("additionalProperties"), None);
        assert_eq!(schema.get("required"), Some(&json!(["tool_name", "input"])));
        let properties = schema.get("properties").and_then(Value::as_object).unwrap();
        let names: Vec<&str> = properties.keys().map(String::as_str).collect();
        assert_eq!(names, ["input", "tool_name", "tool_use_id"]);
        assert_eq!(properties["input"]["type"], "object");
        let annotations = permission.annotations.as_ref().unwrap();
        assert_eq!(annotations.read_only_hint, Some(false));
        assert_eq!(annotations.destructive_hint, Some(false));
        assert_eq!(annotations.idempotent_hint, Some(true));
    }

    #[test]
    fn a_permission_answer_has_the_shape_of_a_permission_prompt_tool() {
        let input = json!({"command": "ls", "description": "List files"});
        assert_eq!(
            Answer::Allow(input.clone()).into_value(),
            json!({"behavior": "allow", "updatedInput": input})
        );
        assert_eq!(
            Answer::Deny("approval apr_a was denied".to_owned()).into_value(),
            json!({"behavior": "deny", "message": "approval apr_a was denied"})
        );
        // Claude Code's fields are read, and a field it adds is ignored.
        let read: PermissionArguments = arguments(
            PERMISSION_PROMPT,
            json!({
                "tool_name": "Bash",
                "input": input,
                "tool_use_id": "toolu_01",
                "permission_suggestions": [],
            })
            .as_object()
            .cloned(),
        )
        .unwrap();
        assert_eq!(read.tool_name, "Bash");
        assert_eq!(read.input, input);
        assert_eq!(read.tool_use_id.as_deref(), Some("toolu_01"));
        let without_id: PermissionArguments = arguments(
            PERMISSION_PROMPT,
            json!({"tool_name": "Read", "input": {}})
                .as_object()
                .cloned(),
        )
        .unwrap();
        assert_eq!(without_id.tool_use_id, None);
        let refused = arguments::<PermissionArguments>(
            PERMISSION_PROMPT,
            json!({"input": {}}).as_object().cloned(),
        )
        .unwrap_err();
        assert!(
            refused.describe().starts_with("invalid_arguments: "),
            "{refused:?}"
        );
        assert!(refused.describe().contains("tool_name"), "{refused:?}");
    }

    #[test]
    fn only_the_approval_of_the_tool_in_the_block_answers_a_permission() {
        let tool = |tool: &str, block: &str| -> Approval {
            let mut approval = approval("pending", Value::Null);
            approval.block_id = Some(block.to_owned());
            approval.action = ApprovalAction::ClaudeCodeTool {
                tool: tool.to_owned(),
                input: noetaxis_protocol::BoundedText::new("{}", 16),
                block_id: block.to_owned(),
            };
            approval
        };
        assert!(asks_for(&tool("Bash", "blk_a"), "blk_a", "Bash"));
        assert!(!asks_for(&tool("Bash", "blk_b"), "blk_a", "Bash"));
        assert!(!asks_for(&tool("Read", "blk_a"), "blk_a", "Bash"));
        assert!(!asks_for(
            &approval("pending", Value::Null),
            "blk_a",
            "Bash"
        ));
    }

    #[test]
    fn correction_arguments_are_checked_before_anything_is_asked() {
        let given = json!({
            "source_id": "src_x",
            "relationship_key": "a.b->c.d",
            "verdict": "rejected",
            "idempotency_key": "k",
        });
        let parsed: CorrectionArguments =
            arguments(PROPOSE_SEMANTIC_CORRECTION, given.as_object().cloned()).unwrap();
        assert_eq!(parsed.verdict, CorrectionVerdict::Rejected);
        assert_eq!(parsed.reason, None);
        let mut unsure = given.clone();
        unsure["verdict"] = json!("unsure");
        let refused = arguments::<CorrectionArguments>(
            PROPOSE_SEMANTIC_CORRECTION,
            unsure.as_object().cloned(),
        )
        .unwrap_err();
        assert_eq!(refused.code(), "invalid_arguments");
        let mut deciding = given.clone();
        deciding["decision"] = json!("approve");
        let refused = arguments::<CorrectionArguments>(
            PROPOSE_SEMANTIC_CORRECTION,
            deciding.as_object().cloned(),
        )
        .unwrap_err();
        assert!(refused.message().contains("decision"), "{refused:?}");
        let mut keyless = given;
        keyless.as_object_mut().unwrap().remove("idempotency_key");
        let refused = arguments::<CorrectionArguments>(
            PROPOSE_SEMANTIC_CORRECTION,
            keyless.as_object().cloned(),
        )
        .unwrap_err();
        assert!(refused.message().contains("idempotency_key"), "{refused:?}");
        let spaced = agent_key(PROPOSE_SEMANTIC_CORRECTION, "a key".to_owned()).unwrap_err();
        assert_eq!(spaced.code(), "invalid_arguments");
        assert!(
            spaced.message().contains(PROPOSE_SEMANTIC_CORRECTION),
            "{spaced:?}"
        );
    }

    /// A reader that answers `states` in order, then the last one forever;
    /// an error ends every read once the states run out when `fails`.
    struct Approvals {
        states: Vec<Approval>,
        fails: bool,
        reads: usize,
    }

    impl ApprovalReader for Approvals {
        async fn read(&mut self, approval_id: &str) -> Result<Approval, ClientError> {
            assert_eq!(approval_id, "apr_a");
            if self.fails && self.reads >= self.states.len() {
                self.reads += 1;
                return Err(ClientError::Local(
                    "cannot talk to the daemon at 127.0.0.1:9: connection refused".to_owned(),
                ));
            }
            let index = self.reads.min(self.states.len() - 1);
            self.reads += 1;
            Ok(self.states[index].clone())
        }
    }

    fn approval(state: &str, decided_by: Value) -> Approval {
        serde_json::from_value(json!({
            "id": "apr_a",
            "workspace_id": "ws_a",
            "session_id": "ses_a",
            "requester": {
                "kind": "agent",
                "principal": {"type": "local_owner"},
                "workspace_id": "ws_a",
                "session_id": "ses_a",
                "client": null,
            },
            "block_id": null,
            "action": {
                "kind": "semantic_correction",
                "source_id": "src_a",
                "relationship_key": "a.b->c.d",
                "verdict": "accepted",
                "reason": null,
            },
            "state": state,
            "decided_by": decided_by,
            "requested_at": 1_000,
            "expires_at": 301_000,
            "decided_at": (state != "pending").then_some(2_000),
        }))
        .unwrap()
    }

    /// What `decision` answers for `states` within `wait`, failing once they
    /// run out when `fails`, and how many reads it made.
    fn decided(
        states: Vec<Approval>,
        fails: bool,
        wait: Duration,
    ) -> (Result<Approval, ToolError>, usize) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let mut reader = Approvals {
            states,
            fails,
            reads: 0,
        };
        let result = runtime.block_on(decision(&mut reader, "apr_a", wait));
        (result, reader.reads)
    }

    #[test]
    fn an_approval_is_waited_for_until_it_is_settled_or_the_wait_ends() {
        let pending = || approval("pending", Value::Null);
        let wait = Duration::from_secs(60);

        let (approved, reads) = decided(
            vec![
                pending(),
                pending(),
                approval("approved", json!({"kind": "local_owner"})),
            ],
            false,
            wait,
        );
        let approved = approved.unwrap();
        assert_eq!(outcome(&approved), "approved");
        assert_eq!(approved.decided_by, Some(ApprovalDecider::LocalOwner));
        assert_eq!(reads, 3);

        let device = json!({"kind": "device", "device_id": "dev_a"});
        let (denied, _) = decided(vec![pending(), approval("denied", device)], false, wait);
        let denied = denied.unwrap();
        assert_eq!(outcome(&denied), "denied");
        assert_eq!(
            denied.decided_by,
            Some(ApprovalDecider::Device {
                device_id: "dev_a".to_owned()
            })
        );

        let (timed_out, _) = decided(
            vec![pending(), approval("denied", json!({"kind": "timeout"}))],
            false,
            wait,
        );
        assert_eq!(outcome(&timed_out.unwrap()), "timed_out");

        // A lost daemon ends the wait at once with daemon_unreachable.
        let (lost, reads) = decided(vec![pending()], true, wait);
        assert_eq!(lost.unwrap_err().code(), "daemon_unreachable");
        assert_eq!(reads, 2);

        // A state this server does not know is not taken for a decision.
        let (unknown, _) = decided(vec![approval("withdrawn", Value::Null)], false, wait);
        assert_eq!(unknown.unwrap_err().code(), "internal");

        // An approval still pending past the wait is named, so a retry with
        // the same key finds it again.
        let (still, reads) = decided(vec![pending()], false, Duration::from_millis(60));
        let still = still.unwrap_err();
        assert_eq!(still.code(), APPROVAL_STILL_PENDING);
        assert!(still.message().contains("apr_a"), "{still:?}");
        assert!(still.message().contains("idempotency_key"), "{still:?}");
        assert!(reads >= 2, "{reads}");
    }

    #[test]
    fn the_wait_outlasts_the_approvals_own_timeout() {
        // 300000 ms from requested_at to expires_at.
        let pending = approval("pending", Value::Null);
        assert_eq!(
            approval_wait(&pending),
            Duration::from_millis(300_000) + APPROVAL_WAIT_MARGIN
        );
        let mut odd = pending;
        odd.expires_at = odd.requested_at - 1;
        assert_eq!(approval_wait(&odd), APPROVAL_WAIT_MARGIN);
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
