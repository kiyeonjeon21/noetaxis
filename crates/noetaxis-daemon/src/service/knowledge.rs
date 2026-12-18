//! The read operations on a discovered source: its schema, its semantic
//! model, term resolution, statement validation and its verified knowledge.
//!
//! # What they read
//!
//! Every operation but validation reads only the source's graph file, the
//! one discovery records (see "Graphs" in the sources module), through the
//! core's [`GraphStore::open_existing`] and [`GraphStore::view`]: the latest
//! revision with every decided relationship shown as approved.
//! A source with no recorded discovery, no graph file or a graph without a
//! revision, is refused with `source_not_discovered`.
//! Term resolution builds the term catalog of the graph's semantic model
//! with [`build_term_catalog`] and ranks it lexically with [`resolve_terms`];
//! it computes no embedding and takes no vector.
//!
//! Validation opens the source as a query would ([`source_configs`] and
//! [`Target::with_connection`]), routes it with [`route`] and asks the
//! connector's [`Connection::check_statement`] whether it accepts the
//! statement as one read-only statement; it never executes the statement.
//!
//! None of them writes the store or the graph file, records an event, or
//! creates a block, a query or an artifact, so none takes an idempotency key
//! or an admission: a retry is the same read.
//!
//! # Verified knowledge
//!
//! An item of the graph is verified when the source declares it (status
//! `declared`) or a user's decision approved it (status `approved`, which
//! only [`GraphStore::decide`] and the imports of a decision write).
//! Every node of the view with one of those statuses is an item, in view
//! order; a node of any other status (`observed`, `inferred`, `generated`)
//! never is.
//! An approved item carries its latest decision, `accepted` or `rejected`.

use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use noetaxis_core::graph::store::GraphStore;
use noetaxis_core::graph::{GraphView, Node, NodeKind, Status};
use noetaxis_core::intelligence::{
    self, ResolveOptions, SemanticModel, build_term_catalog, resolve_terms,
};
use noetaxis_core::{Connection, route};
use noetaxis_protocol::{
    ColumnConstraint, DEFAULT_TERM_MATCHES, ErrorBody, ErrorCode, GraphEndpoint, KnowledgeItem,
    MAX_TERM_MATCHES, ResolveTermsRequest, ResolveTermsResponse, SchemaColumn, SchemaTable,
    SemanticDimension, SemanticEntity, SemanticMeasure, SemanticModelResponse,
    SourceSchemaResponse, StatementRoute, TermMatch, TermTarget, ValidateStatementRequest,
    ValidateStatementResponse, VerifiedKnowledgeResponse,
};
use serde_json::Value;

use super::sources::{Target, off_thread, parse_source_id, source_configs};
use super::{Service, internal, store_error};
use crate::store::{self, engine_name};

/// The constraint type of a declared foreign key.
const FOREIGN_KEY: &str = "foreign_key";

impl Service {
    /// The tables and columns of the latest recorded discovery of the source
    /// `source_id`, with the foreign keys it declares on its columns.
    pub async fn source_schema(&self, source_id: &str) -> Result<SourceSchemaResponse, ErrorBody> {
        let (source, revision, view) = self.discovered(source_id).await?;
        let tables = schema_tables(&source.name, &view)?;
        Ok(SourceSchemaResponse {
            source_id: source.id.as_str().to_owned(),
            revision,
            tables,
        })
    }

    /// The semantic model of the latest recorded discovery of the source
    /// `source_id`.
    pub async fn semantic_model(
        &self,
        source_id: &str,
    ) -> Result<SemanticModelResponse, ErrorBody> {
        let (source, revision, view) = self.discovered(source_id).await?;
        let model = model_of(&source.name, &view)?;
        Ok(SemanticModelResponse {
            source_id: source.id.as_str().to_owned(),
            revision,
            entities: model.entities.iter().map(entity).collect(),
        })
    }

    /// The terms of the semantic model of the source `source_id` that match
    /// the request's query, best first, ranked lexically.
    pub async fn resolve_terms(
        &self,
        source_id: &str,
        request: ResolveTermsRequest,
    ) -> Result<ResolveTermsResponse, ErrorBody> {
        if request.query.trim().is_empty() {
            return Err(invalid("the query of a term resolution is empty"));
        }
        let limit = match request.limit {
            None => DEFAULT_TERM_MATCHES,
            Some(0) => return Err(invalid("the limit of a term resolution is at least 1")),
            Some(limit) => limit.min(MAX_TERM_MATCHES),
        };
        let (source, revision, view) = self.discovered(source_id).await?;
        let model = model_of(&source.name, &view)?;
        let catalog = build_term_catalog(&model);
        let options = ResolveOptions {
            k: usize::try_from(limit).unwrap_or(usize::MAX),
            ..ResolveOptions::default()
        };
        let matches = resolve_terms(&catalog, &request.query, &options)
            .into_iter()
            .map(|resolved| TermMatch {
                term: resolved.entry.term.clone(),
                kind: resolved.entry.kind.as_str().to_owned(),
                target: TermTarget {
                    entity: resolved.entry.target.entity.clone(),
                    table: resolved.entry.target.table.clone(),
                    column: resolved.entry.target.column.clone(),
                    metric: resolved.entry.target.metric.clone(),
                },
                score: resolved.score,
            })
            .collect();
        Ok(ResolveTermsResponse {
            source_id: source.id.as_str().to_owned(),
            revision,
            matches,
        })
    }

    /// Where the request's statement would run on the source `source_id`
    /// and whether its connector accepts it as one read-only statement;
    /// nothing is executed, written or recorded.
    pub async fn validate_statement(
        &self,
        source_id: &str,
        request: ValidateStatementRequest,
    ) -> Result<ValidateStatementResponse, ErrorBody> {
        if request.sql.trim().is_empty() {
            return Err(invalid("the statement to validate is empty"));
        }
        let source = self.source_record(source_id).await?;
        let secrets = self.sources.secrets();
        let state_dir = self.sources.state_dir();
        let source_id = source.id.as_str().to_owned();
        off_thread(move || {
            let configs = source_configs(&secrets, &state_dir, &source)?;
            let decision = route(&configs).map_err(|error| {
                ErrorBody::new(
                    ErrorCode::SourceUnavailable,
                    format!("source {} cannot be routed: {error}", source.name),
                )
            })?;
            let mut sources: Vec<String> = Vec::new();
            for name in decision.sources() {
                if !sources.contains(name) {
                    sources.push(name.clone());
                }
            }
            let route = StatementRoute {
                engine: engine_name(decision.engine()).to_owned(),
                sources,
                reason: decision.reason().to_owned(),
            };
            let refusal = Target::of(&source)
                .with_connection(configs, |connection| check(connection, &request.sql))?;
            Ok(ValidateStatementResponse {
                source_id,
                route,
                read_only: refusal.is_none(),
                refusal,
            })
        })
        .await
    }

    /// The declared and approved items of the graph of the source
    /// `source_id`; see "Verified knowledge" in the module documentation.
    pub async fn verified_knowledge(
        &self,
        source_id: &str,
    ) -> Result<VerifiedKnowledgeResponse, ErrorBody> {
        let (source, revision, view) = self.discovered(source_id).await?;
        let items = view
            .nodes
            .iter()
            .filter(|node| matches!(node.status, Status::Declared | Status::Approved))
            .map(knowledge_item)
            .collect();
        Ok(VerifiedKnowledgeResponse {
            source_id: source.id.as_str().to_owned(),
            revision,
            items,
        })
    }

    /// The registered source `source_id`, or `unknown_source`.
    async fn source_record(&self, source_id: &str) -> Result<store::Source, ErrorBody> {
        let id = parse_source_id(source_id)?;
        self.blocking(move |store| store.source(&id).map_err(store_error))
            .await
    }

    /// The source `source_id` with the number of the latest revision of its
    /// graph and the view of that revision, or `source_not_discovered`.
    async fn discovered(
        &self,
        source_id: &str,
    ) -> Result<(store::Source, u64, GraphView), ErrorBody> {
        let source = self.source_record(source_id).await?;
        let path = self.sources.graph_path(&source.id);
        let name = source.name.clone();
        let (revision, view) = off_thread(move || read_view(&name, &path)).await?;
        Ok((source, revision, view))
    }
}

/// The refusal of a malformed read request.
fn invalid(message: &str) -> ErrorBody {
    ErrorBody::new(ErrorCode::InvalidRequest, message)
}

/// The refusal of a source without a recorded discovery.
fn not_discovered(name: &str) -> ErrorBody {
    ErrorBody::new(
        ErrorCode::SourceNotDiscovered,
        format!("source {name} has no recorded discovery yet; discover it first"),
    )
}

/// The refusal of a graph that cannot be read.
fn unreadable(name: &str, cause: &dyn fmt::Display) -> ErrorBody {
    internal(format!(
        "the graph of source {name} cannot be read: {cause}"
    ))
}

/// The number of the latest revision of the graph file `path` of the source
/// named `name`, and its view; runs on a blocking thread.
pub(super) fn read_view(name: &str, path: &Path) -> Result<(u64, GraphView), ErrorBody> {
    if !path.is_file() {
        return Err(not_discovered(name));
    }
    let graph = match GraphStore::open_existing(path) {
        Ok(graph) => graph,
        // A removal deleted it meanwhile.
        Err(_) if !path.is_file() => return Err(not_discovered(name)),
        Err(error) => return Err(unreadable(name, &error)),
    };
    let view = graph.view().map_err(|error| unreadable(name, &error))?;
    let revision = view.revision.ok_or_else(|| not_discovered(name))?.number;
    Ok((revision, view))
}

/// The refusal of the connector's check of `sql` on `connection`, `None`
/// when it accepts it, or the refusal of the whole request when the
/// connection itself failed.
fn check(connection: &mut dyn Connection, sql: &str) -> Result<Option<ErrorBody>, ErrorBody> {
    match connection.check_statement(sql) {
        Ok(()) => Ok(None),
        Err(error @ noetaxis_core::Error::ReadOnly { .. }) => {
            Ok(Some(ErrorBody::new(ErrorCode::ReadOnly, error.to_string())))
        }
        Err(error @ noetaxis_core::Error::Connection { .. }) => Err(ErrorBody::new(
            ErrorCode::SourceUnavailable,
            error.to_string(),
        )),
        Err(error) => Ok(Some(ErrorBody::new(
            ErrorCode::QueryFailed,
            error.to_string(),
        ))),
    }
}

/// The text property `key` of `node`, if it has one.
fn text<'a>(node: &'a Node, key: &str) -> Option<&'a str> {
    node.properties.get(key).and_then(Value::as_str)
}

/// The text property `key` of `node`, which the recording always writes.
fn required<'a>(name: &str, node: &'a Node, key: &str) -> Result<&'a str, ErrorBody> {
    text(node, key).ok_or_else(|| unreadable(name, &format!("node {} has no `{key}`", node.id)))
}

/// The endpoint property `key` of the relationship node `node`.
fn endpoint(name: &str, node: &Node, key: &str) -> Result<GraphEndpoint, ErrorBody> {
    let value = node.properties.get(key);
    let part = |part: &str| {
        value
            .and_then(|value| value.get(part))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| unreadable(name, &format!("node {} has no `{key}.{part}`", node.id)))
    };
    Ok(GraphEndpoint {
        schema: part("schema")?,
        table: part("table")?,
        column: part("column")?,
    })
}

/// The tables of `view`, in node order, each with its columns in node order
/// and the foreign keys its columns declare, for the source named `name`.
fn schema_tables(name: &str, view: &GraphView) -> Result<Vec<SchemaTable>, ErrorBody> {
    let mut tables: Vec<SchemaTable> = Vec::new();
    let mut table_index: HashMap<(String, String), usize> = HashMap::new();
    for node in view
        .nodes
        .iter()
        .filter(|node| node.kind == NodeKind::Table)
    {
        let key = (
            required(name, node, "schema")?.to_owned(),
            required(name, node, "name")?.to_owned(),
        );
        table_index.insert(key.clone(), tables.len());
        tables.push(SchemaTable {
            schema: key.0,
            name: key.1,
            row_count: node
                .properties
                .get("profile")
                .and_then(|profile| profile.get("rowCount"))
                .and_then(Value::as_u64),
            columns: Vec::new(),
        });
    }

    let mut column_index: HashMap<(String, String, String), (usize, usize)> = HashMap::new();
    for node in view
        .nodes
        .iter()
        .filter(|node| node.kind == NodeKind::Column)
    {
        let schema = required(name, node, "schema")?.to_owned();
        let table = required(name, node, "table")?.to_owned();
        let column = required(name, node, "name")?.to_owned();
        let Some(&at) = table_index.get(&(schema.clone(), table.clone())) else {
            continue;
        };
        let Some(owner) = tables.get_mut(at) else {
            continue;
        };
        column_index.insert((schema, table, column.clone()), (at, owner.columns.len()));
        owner.columns.push(SchemaColumn {
            name: column,
            declared_type: text(node, "declaredType").map(str::to_owned),
            nullable: node.properties.get("nullable").and_then(Value::as_bool),
            ordinal: node.properties.get("ordinal").and_then(Value::as_u64),
            constraints: Vec::new(),
        });
    }

    for node in view.nodes.iter().filter(|node| {
        node.kind == NodeKind::Relationship && text(node, "kind") == Some("declared")
    }) {
        let from = endpoint(name, node, "from")?;
        let references = endpoint(name, node, "to")?;
        let Some(&(table, column)) = column_index.get(&(from.schema, from.table, from.column))
        else {
            continue;
        };
        if let Some(column) = tables
            .get_mut(table)
            .and_then(|table| table.columns.get_mut(column))
        {
            column.constraints.push(ColumnConstraint {
                constraint_type: FOREIGN_KEY.to_owned(),
                name: node
                    .properties
                    .get("provenance")
                    .and_then(|provenance| provenance.get("constraint"))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                references,
            });
        }
    }
    Ok(tables)
}

/// The semantic model of `view`, for the source named `name`.
fn model_of(name: &str, view: &GraphView) -> Result<SemanticModel, ErrorBody> {
    view.semantic_model()
        .map_err(|error| unreadable(name, &error))
}

/// The protocol form of an entity of the semantic model.
fn entity(entity: &intelligence::SemanticEntity) -> SemanticEntity {
    SemanticEntity {
        name: entity.name.clone(),
        table: entity.table.clone(),
        description: entity.description.clone(),
        synonyms: entity.synonyms.clone(),
        dimensions: entity
            .dimensions
            .iter()
            .map(|dimension| SemanticDimension {
                name: dimension.name.clone(),
                column: dimension.column.clone(),
                kind: dimension.kind.as_str().to_owned(),
                grain: dimension.grain.map(|grain| grain.as_str().to_owned()),
                values: dimension.values.clone(),
                description: dimension.description.clone(),
                synonyms: dimension.synonyms.clone().unwrap_or_default(),
            })
            .collect(),
        measures: entity
            .measures
            .iter()
            .map(|measure| SemanticMeasure {
                name: measure.name.clone(),
                agg: measure.agg.as_str().to_owned(),
                column: measure.column.clone(),
                grain: measure.grain.clone(),
                description: measure.description.clone(),
                synonyms: measure.synonyms.clone().unwrap_or_default(),
            })
            .collect(),
        belongs_to: entity.belongs_to.clone(),
        has_many: entity.has_many.clone(),
        has_one: entity.has_one.clone(),
    }
}

/// What the node `node` names, for a person: a relationship's key, a table's
/// `schema.table`, a column's `schema.table.column`, or its name.
fn label(node: &Node) -> String {
    let joined = |keys: &[&str]| {
        keys.iter()
            .map(|key| text(node, key))
            .collect::<Option<Vec<&str>>>()
            .map(|parts| parts.join("."))
    };
    let named = match node.kind {
        NodeKind::Relationship => node.relationship_key().map(str::to_owned),
        NodeKind::Table => joined(&["schema", "name"]),
        NodeKind::Column => joined(&["schema", "table", "name"]),
        NodeKind::Observation => joined(&["table", "kind"]),
        NodeKind::GlossaryTerm => text(node, "term").map(str::to_owned),
        NodeKind::Source | NodeKind::Entity | NodeKind::Dimension | NodeKind::Measure => {
            text(node, "name").map(str::to_owned)
        }
    };
    named.unwrap_or_else(|| node.id.as_str().to_owned())
}

/// The knowledge item of the declared or approved node `node`.
fn knowledge_item(node: &Node) -> KnowledgeItem {
    let decision = node
        .decision
        .as_ref()
        .filter(|_| node.status == Status::Approved);
    KnowledgeItem {
        id: node.id.as_str().to_owned(),
        kind: node.kind.as_str().to_owned(),
        label: label(node),
        status: node.status.as_str().to_owned(),
        confidence: node
            .confidence
            .filter(|_| node.kind == NodeKind::Relationship)
            .filter(|confidence| (0.0..=100.0).contains(confidence))
            .map(|confidence| confidence.round() as u32),
        decision: decision.map(|decision| decision.verdict.as_str().to_owned()),
        decided_by: decision.map(|decision| decision.recorded_by.clone()),
        decided_at: decision.and_then(|decision| millis(decision.decided_at)),
    }
}

/// `time` in whole Unix milliseconds, `None` before the epoch.
fn millis(time: SystemTime) -> Option<i64> {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| i64::try_from(since.as_millis()).ok())
}
