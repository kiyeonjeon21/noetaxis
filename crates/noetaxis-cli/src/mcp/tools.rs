//! The nine read tools of `noetaxis mcp` ([ADR 0033]): their declarations
//! with their JSON Schema inputs, and what each call asks the daemon.
//!
//! Every tool reads only: it changes no workspace, session, source, block,
//! query, artifact or graph, records no event and takes no idempotency key.
//! Each call opens one protocol connection to the daemon through the CLI's
//! client ([`crate::daemon_client`]) and asks only protocol operations of
//! session protocol version 1 ([ADR 0030]); no tool opens a source or a graph
//! file itself.
//! Every tool that names a source first lists the bound workspace's sources
//! and refuses a source that is not one of them with `unknown_source`, the
//! same code and message whether no source has the ID or a source of another
//! workspace has it.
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
//!
//! Each successful result is bounded by [`super::bounds`].
//!
//! [ADR 0030]: ../../../../docs/decisions/0030-protocol-read-operations-for-discovery.md
//! [ADR 0033]: ../../../../docs/decisions/0033-mcp-read-tools-and-output-bounds.md

use std::sync::Arc;

use noetaxis_protocol::{
    ErrorCode, MAX_TERM_MATCHES, ResolveTermsRequest, SchemaTable, Source, ValidateStatementRequest,
};
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use super::Binding;
use super::bounds::{bound, bound_dropped};
use super::error::{AMBIGUOUS_TABLE, ToolError, UNKNOWN_TABLE};
use crate::daemon_client::Client;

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
        ),
        tool(
            DESCRIBE_SCHEMA,
            "Describe schema",
            "Lists the tables of a source's latest recorded discovery, each with its schema, \
             name, row count and column names. A source that was never discovered is refused \
             with source_not_discovered.",
            json!({"source_id": source_id()}),
            &["source_id"],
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
        ),
        tool(
            GET_SEMANTIC_MODEL,
            "Get semantic model",
            "The semantic model of a source's latest recorded discovery: one entity per table, \
             with its dimensions, its measures and the entities it belongs to, has many of and \
             has one of.",
            json!({"source_id": source_id()}),
            &["source_id"],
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
        ),
    ]
}

/// A read-only tool named `name` with an object input schema of
/// `properties`, of which `required` are required and no other property is
/// allowed.
fn tool(
    name: &'static str,
    title: &str,
    description: &'static str,
    properties: Value,
    required: &[&str],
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
                .read_only(true)
                .destructive(false)
                .idempotent(true)
                .open_world(false),
        )
}

/// Calls the tool `name` with `arguments` for `binding`, or `None` when no
/// tool has that name.
pub(crate) async fn call(
    binding: &Binding,
    name: &str,
    arguments: Option<JsonObject>,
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
    fn nine_tools_are_declared_in_order_with_object_schemas_that_allow_nothing_else() {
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
            let annotations = tool.annotations.as_ref().unwrap();
            assert_eq!(annotations.read_only_hint, Some(true), "{}", tool.name);
            assert_eq!(annotations.destructive_hint, Some(false), "{}", tool.name);
        }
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
