//! One recording run of discovery: what [`observe`] reads from a source and
//! turns into a [`RunSnapshot`], the conflicts it measures for decided
//! relationships, and the semantic model read back from a graph.
//!
//! Everything here is engine-free: it runs the intelligence engine through the
//! [`Connection`] trait, as [`prepare`](crate::intelligence::prepare) does, and
//! writes nothing; the store records the snapshot.
//!
//! # The run
//!
//! [`observe`] runs, in the order of `prepare`:
//!
//! 1. [`profile_tables`] on the given tables, in the given order;
//! 2. [`discover_relationships`] between them;
//! 3. [`apply_verdicts`] with the verdicts of the decided relationships, by
//!    `relationshipKey`, and no override;
//! 4. [`build_semantic_model`] on the curated relationships.
//!
//! The source of the run is the source of its tables; a run with no table is
//! refused, since it names no source.
//! Any failed statement ends the run with its error, and nothing is recorded.
//!
//! # The snapshot
//!
//! Nodes, in this order, each followed by the edges it starts:
//!
//! - the `source` node, status declared, with the property `name`;
//! - per table, in the given order, its `table` node and then a `column` node
//!   per column, joined by `contains` (source to table) and `has-column`
//!   (table to column) edges, status declared.
//!   A table or column that profiling measured is observed and carries its
//!   profiling facts under `profile`; one it could not measure, such as a
//!   table the role may not read or a skipped column, is declared, with a
//!   `profile` of `null`.
//!   A table node holds `schema`, `name` and `profile` (`rowCount`,
//!   `rowCountExactness`, `sampleSize`, `columnCount`); a column node holds
//!   `schema`, `table`, `name`, `declaredType`, `nullable`, `ordinal` and
//!   `profile` (`kind`, `nullCount`, `nullPercent`, `distinctCount`, `min`,
//!   `max`, `avg`, `topValues`, `exactness`), as `profile` prints them.
//! - an `observation` node per observation of profiling and discovery, status
//!   observed, with `schema`, `table`, `column`, `kind` and `reasons` (the
//!   reasons of every observation of the same kind about the same table or
//!   column), joined to its table or column by an `about` edge;
//! - a `relationship` node per relationship discovery found, before the
//!   verdicts, as [`Node::relationship`] writes it: declared for a foreign key
//!   the source declares and inferred otherwise, joined to its two columns by
//!   `from-column` and `to-column` edges of the same status;
//! - per entity of the model, its `entity` node, then a `dimension` node per
//!   dimension and a `measure` node per measure, all inferred and without a
//!   confidence, joined by `describes-table` (entity to table),
//!   `has-dimension` and `has-measure` edges;
//!   an entity node holds `name`, `table`, `description`, `synonyms`, the names
//!   of its `dimensions` and `measures` in model order, and `belongsTo`,
//!   `hasMany` and `hasOne`; a dimension node holds `entity`, `name`,
//!   `column`, `kind`, `grain`, `values`, `description` and `synonyms`; a
//!   measure node holds `entity`, `name`, `agg`, `column`, `grain`,
//!   `description` and `synonyms`;
//! - then the `belongs-to`, `has-many` and `has-one` edges between entities,
//!   inferred, per entity in model order.
//!
//! A node or an edge whose identifier an earlier one of the snapshot has
//! replaces it in place, so the snapshot never holds an identifier twice.
//! That happens only for the entities of tables that share a bare name, which
//! discovery reports as `ambiguous-table-name`.
//!
//! # Conflicts
//!
//! [`conflict_candidates`] decides, for every decided relationship:
//!
//! - `endpoint-missing` when its from or to table is not among the run's
//!   tables, or that table has no such column, whatever the verdict;
//! - for an accepted relationship with both endpoints present,
//!   `overlap-below-floor` when its value overlap is under
//!   [`OVERLAP_FLOOR`]: the overlap this run's discovery measured when it
//!   found the same column pair, and otherwise the overlap measured afresh
//!   with [`measure_value_overlap`], since discovery drops an inferred pair
//!   under the floor;
//! - nothing otherwise, so a decided relationship that is merely no longer
//!   inferred, but still overlaps, is no conflict.

use std::collections::HashMap;
use std::time::SystemTime;

use serde_json::{Value, json};

use super::model::{
    ConflictCandidate, ConflictReason, Edge, EdgeKind, GraphView, Node, NodeId, NodeKind,
    RunSnapshot, Status,
};
use crate::connector::Connection;
use crate::error::{Error, Result};
use crate::ident::{SchemaId, SourceId, TableId};
use crate::intelligence::signals::OVERLAP_FLOOR;
use crate::intelligence::{
    Aggregation, ColumnExactness, ColumnProfile, DimensionKind, Endpoint, Observation,
    ProfileOptions, ProfileReport, Relationship, Scalar, SemanticDimension, SemanticEntity,
    SemanticMeasure, SemanticModel, TableProfile, TimeGrain, Verdict, VerdictsDocument,
    apply_verdicts, build_semantic_model, discover_relationships, measure_value_overlap,
    profile_tables,
};
use crate::metadata::TableMetadata;
use crate::stream::QueryOptions;

/// A relationship a user decided on, as a recording run needs it: its node,
/// its `relationshipKey`, its two endpoints and the latest verdict.
#[derive(Debug, Clone, PartialEq)]
pub struct DecidedRelationship {
    /// The relationship node.
    pub id: NodeId,
    /// The `relationshipKey`.
    pub key: String,
    /// The referencing column.
    pub from: Endpoint,
    /// The referenced key column.
    pub to: Endpoint,
    /// The latest verdict.
    pub verdict: Verdict,
}

impl DecidedRelationship {
    /// The decided relationship of `node`, a relationship node of `source` in
    /// the form [`Node::relationship`] writes it, with `verdict`.
    ///
    /// A node that is not a relationship, or lacks its key or an endpoint, is
    /// refused with [`Error::GraphInput`].
    pub fn from_node(source: &SourceId, node: &Node, verdict: Verdict) -> Result<Self> {
        let key = node.relationship_key().ok_or_else(|| {
            Error::graph_input(
                node.id.as_str(),
                "the node is not a relationship with a key",
            )
        })?;
        let endpoint = |side: &str| -> Result<Endpoint> {
            let value = node.properties.get(side);
            let part = |name: &str| value.and_then(|value| value.get(name)?.as_str());
            match (part("schema"), part("table"), part("column")) {
                (Some(schema), Some(table), Some(column)) => Ok(Endpoint {
                    table: SchemaId::new(source.clone(), schema).table(table),
                    column: column.to_owned(),
                }),
                _ => Err(Error::graph_input(
                    node.id.as_str(),
                    format!("the relationship has no {side} schema, table and column"),
                )),
            }
        };
        Ok(Self {
            id: node.id.clone(),
            key: key.to_owned(),
            from: endpoint("from")?,
            to: endpoint("to")?,
            verdict,
        })
    }
}

/// Runs discovery on `tables` of `connection` with `options` and
/// `profile_options`, curated by the verdicts of `decided`, and returns what
/// it found as the snapshot of one recording run observed at `observed_at`,
/// with the conflict candidates of `decided`; see the module documentation.
///
/// `decided` holds the graph's current decisions, one per relationship.
/// Every error of a statement is returned unchanged, and a run with no table
/// is refused with [`Error::GraphInput`].
pub fn observe<'a>(
    connection: &mut (impl Connection + ?Sized),
    tables: impl IntoIterator<Item = &'a TableMetadata>,
    options: &QueryOptions,
    profile_options: &ProfileOptions,
    decided: &[DecidedRelationship],
    observed_at: SystemTime,
) -> Result<RunSnapshot> {
    let tables: Vec<&TableMetadata> = tables.into_iter().collect();
    let source = run_source(&tables)?;
    let ProfileReport {
        profiles,
        mut observations,
    } = profile_tables(connection, tables.iter().copied(), options, profile_options)?;
    let discovery = discover_relationships(
        connection,
        tables.iter().copied(),
        &profiles,
        options,
        observed_at,
    )?;
    observations.extend(discovery.observations.iter().cloned());

    let verdicts = VerdictsDocument {
        verdicts: decided
            .iter()
            .map(|decided| (decided.key.clone(), decided.verdict))
            .collect(),
        overrides: Vec::new(),
    };
    let curated = apply_verdicts(&discovery.relationships, Some(&verdicts));
    let model = build_semantic_model(
        tables.iter().map(|table| table.id.name()),
        &curated.relationships,
        Some(&profiles),
    );

    let mut overlaps: HashMap<NodeId, f64> = HashMap::new();
    for decided in decided {
        if decided.verdict != Verdict::Accepted
            || !has_endpoint(&tables, &decided.from)
            || !has_endpoint(&tables, &decided.to)
        {
            continue;
        }
        let found = discovery
            .relationships
            .iter()
            .find(|relationship| relationship.from == decided.from && relationship.to == decided.to)
            .map(|relationship| relationship.signals.value_overlap);
        let overlap = match found {
            Some(overlap) => Some(overlap),
            None => {
                measure_value_overlap(connection, &profiles, &decided.from, &decided.to, options)?
            }
        };
        if let Some(overlap) = overlap {
            overlaps.insert(decided.id.clone(), overlap);
        }
    }
    let candidates = conflict_candidates(decided, &tables, &overlaps);

    snapshot(
        &Found {
            source: &source,
            tables: &tables,
            profiles: &profiles,
            observations: &observations,
            relationships: &discovery.relationships,
            model: &model,
        },
        candidates,
        observed_at,
    )
}

/// The source of `tables`, the source of the first one, refused when there
/// is none.
fn run_source(tables: &[&TableMetadata]) -> Result<SourceId> {
    tables
        .first()
        .map(|table| table.id.schema().source().clone())
        .ok_or_else(|| {
            Error::graph_input(
                "source",
                "the source has no table, so a run over it names no source to record",
            )
        })
}

/// Whether `tables` holds the table of `endpoint` with its column.
fn has_endpoint(tables: &[&TableMetadata], endpoint: &Endpoint) -> bool {
    tables
        .iter()
        .any(|table| table.id == endpoint.table && table.column(&endpoint.column).is_some())
}

/// The conflict candidates of `decided` given the metadata `tables` of a run
/// and the value `overlaps` it measured, by relationship node, for the
/// accepted relationships with both endpoints present; see the module
/// documentation.
///
/// The candidates are in the order of `decided`, at most one per
/// relationship; an accepted relationship without a measured overlap is no
/// overlap conflict.
pub fn conflict_candidates(
    decided: &[DecidedRelationship],
    tables: &[&TableMetadata],
    overlaps: &HashMap<NodeId, f64>,
) -> Vec<ConflictCandidate> {
    let mut candidates = Vec::new();
    for decided in decided {
        let reason = if !has_endpoint(tables, &decided.from) || !has_endpoint(tables, &decided.to) {
            Some(ConflictReason::EndpointMissing)
        } else if decided.verdict == Verdict::Accepted {
            overlaps
                .get(&decided.id)
                .filter(|overlap| **overlap < OVERLAP_FLOOR)
                .map(|&overlap| ConflictReason::OverlapBelowFloor { overlap })
        } else {
            None
        };
        if let Some(reason) = reason {
            candidates.push(ConflictCandidate {
                relationship: decided.id.clone(),
                key: decided.key.clone(),
                reason,
            });
        }
    }
    candidates
}

/// The nodes and edges of a snapshot, where a later item with the identifier
/// of an earlier one replaces it in place.
#[derive(Default)]
pub(crate) struct Builder {
    pub(crate) nodes: Vec<Node>,
    node_positions: HashMap<NodeId, usize>,
    pub(crate) edges: Vec<Edge>,
    edge_positions: HashMap<String, usize>,
}

impl Builder {
    pub(crate) fn node(&mut self, node: Node) {
        match self
            .node_positions
            .get(&node.id)
            .and_then(|&index| self.nodes.get_mut(index))
        {
            Some(existing) => *existing = node,
            None => {
                self.node_positions
                    .insert(node.id.clone(), self.nodes.len());
                self.nodes.push(node);
            }
        }
    }

    pub(crate) fn edge(&mut self, kind: EdgeKind, from: &NodeId, to: &NodeId, status: Status) {
        let edge = Edge::new(kind, from.clone(), to.clone(), status);
        match self
            .edge_positions
            .get(edge.id.as_str())
            .and_then(|&index| self.edges.get_mut(index))
        {
            Some(existing) => *existing = edge,
            None => {
                self.edge_positions
                    .insert(edge.id.as_str().to_owned(), self.edges.len());
                self.edges.push(edge);
            }
        }
    }
}

/// What one run found in a source, before it becomes a snapshot.
struct Found<'a> {
    /// The source of the run.
    source: &'a SourceId,
    /// The metadata of its tables, in the order profiled.
    tables: &'a [&'a TableMetadata],
    /// The profiles of the tables profiling could read.
    profiles: &'a [TableProfile],
    /// The observations of profiling, then of discovery.
    observations: &'a [Observation],
    /// The relationships discovery found, before the verdicts.
    relationships: &'a [Relationship],
    /// The semantic model built on the curated relationships.
    model: &'a SemanticModel,
}

/// The snapshot of one run: see the module documentation for its nodes,
/// edges and their order.
fn snapshot(
    found: &Found<'_>,
    conflict_candidates: Vec<ConflictCandidate>,
    observed_at: SystemTime,
) -> Result<RunSnapshot> {
    let Found {
        source,
        tables,
        profiles,
        observations,
        relationships,
        model,
    } = *found;
    let mut builder = Builder::default();
    let source_id = NodeId::source(source);
    builder.node(
        Node::new(source_id.clone(), Status::Declared)
            .with_properties(json!({ "name": source.as_str() })),
    );

    for table in tables {
        let profile = profiles.iter().find(|profile| profile.table == table.id);
        let table_id = NodeId::table(&table.id);
        builder.node(table_node(&table.id, profile));
        builder.edge(EdgeKind::Contains, &source_id, &table_id, Status::Declared);
        let mut columns: Vec<Node> = table
            .columns
            .iter()
            .map(|column| {
                let measured = profile.and_then(|profile| {
                    profile
                        .columns
                        .iter()
                        .find(|measured| measured.name == column.name)
                });
                column_node(
                    &table.id,
                    &column.name,
                    column.declared_type.as_deref(),
                    Some((column.nullable, column.ordinal)),
                    measured,
                )
            })
            .collect();
        // A column of the result schema that the metadata does not list.
        for measured in profile.iter().flat_map(|profile| &profile.columns) {
            if table.column(&measured.name).is_none() {
                columns.push(column_node(
                    &table.id,
                    &measured.name,
                    measured.declared_type.as_deref(),
                    None,
                    Some(measured),
                ));
            }
        }
        for column in columns {
            builder.edge(EdgeKind::HasColumn, &table_id, &column.id, Status::Declared);
            builder.node(column);
        }
    }

    for (id, about, observation, reasons) in grouped_observations(observations) {
        builder.node(
            Node::new(id.clone(), Status::Observed).with_properties(json!({
                "schema": observation.table.schema().name(),
                "table": observation.table.name(),
                "column": observation.column,
                "kind": observation.kind.as_str(),
                "reasons": reasons,
            })),
        );
        builder.edge(EdgeKind::About, &id, &about, Status::Observed);
    }

    for relationship in relationships {
        let node = Node::relationship(relationship)?;
        let from = NodeId::column(&relationship.from.table.column(&relationship.from.column));
        let to = NodeId::column(&relationship.to.table.column(&relationship.to.column));
        builder.edge(EdgeKind::FromColumn, &node.id, &from, node.status);
        builder.edge(EdgeKind::ToColumn, &node.id, &to, node.status);
        builder.node(node);
    }

    // The table of an entity is named by its bare name; the last table of
    // that name holds it, as the semantic model keeps the last one.
    let mut table_by_name: HashMap<&str, &TableId> = HashMap::new();
    for table in tables {
        table_by_name.insert(table.id.name(), &table.id);
    }
    for entity in &model.entities {
        let entity_id = NodeId::entity(source, &entity.name);
        builder.node(entity_node(entity_id.clone(), entity));
        if let Some(table) = table_by_name.get(entity.table.as_str()) {
            builder.edge(
                EdgeKind::DescribesTable,
                &entity_id,
                &NodeId::table(table),
                Status::Inferred,
            );
        }
        for dimension in &entity.dimensions {
            let id = NodeId::dimension(source, &entity.name, &dimension.name);
            builder.node(dimension_node(id.clone(), &entity.name, dimension));
            builder.edge(EdgeKind::HasDimension, &entity_id, &id, Status::Inferred);
        }
        for measure in &entity.measures {
            let id = NodeId::measure(source, &entity.name, &measure.name);
            builder.node(measure_node(id.clone(), &entity.name, measure));
            builder.edge(EdgeKind::HasMeasure, &entity_id, &id, Status::Inferred);
        }
    }
    for entity in &model.entities {
        let entity_id = NodeId::entity(source, &entity.name);
        for (kind, names) in [
            (EdgeKind::BelongsTo, &entity.belongs_to),
            (EdgeKind::HasMany, &entity.has_many),
            (EdgeKind::HasOne, &entity.has_one),
        ] {
            for name in names {
                let other = NodeId::entity(source, name);
                builder.edge(kind, &entity_id, &other, Status::Inferred);
            }
        }
    }

    Ok(RunSnapshot {
        source: source.clone(),
        observed_at,
        nodes: builder.nodes,
        edges: builder.edges,
        conflict_candidates,
    })
}

/// The observations grouped by node: the identifier, the table or column it is
/// about, the first observation of the group and every reason, in the order
/// first seen.
fn grouped_observations(
    observations: &[Observation],
) -> Vec<(NodeId, NodeId, &Observation, Vec<&str>)> {
    let mut groups: Vec<(NodeId, NodeId, &Observation, Vec<&str>)> = Vec::new();
    for observation in observations {
        let id = NodeId::observation(
            &observation.table,
            observation.column.as_deref(),
            observation.kind.as_str(),
        );
        match groups.iter_mut().find(|(existing, ..)| *existing == id) {
            Some((.., reasons)) => reasons.push(&observation.reason),
            None => {
                let about = match &observation.column {
                    Some(column) => NodeId::column(&observation.table.column(column.as_str())),
                    None => NodeId::table(&observation.table),
                };
                groups.push((id, about, observation, vec![&observation.reason]));
            }
        }
    }
    groups
}

/// The node of `table`: observed with its profile, declared without one.
pub(crate) fn table_node(table: &TableId, profile: Option<&TableProfile>) -> Node {
    let facts = profile.map(|profile| {
        json!({
            "rowCount": profile.row_count,
            "rowCountExactness": profile.row_count_exactness.as_str(),
            "sampleSize": profile.sample_size,
            "columnCount": profile.column_count,
        })
    });
    let status = if profile.is_some() {
        Status::Observed
    } else {
        Status::Declared
    };
    Node::new(NodeId::table(table), status).with_properties(json!({
        "schema": table.schema().name(),
        "name": table.name(),
        "profile": facts,
    }))
}

/// The node of the column `name` of `table`: observed with its profile,
/// declared without one; `declared` is its nullability and ordinal when the
/// metadata lists it.
pub(crate) fn column_node(
    table: &TableId,
    name: &str,
    declared_type: Option<&str>,
    declared: Option<(bool, usize)>,
    profile: Option<&ColumnProfile>,
) -> Node {
    let facts = profile.map(|column| {
        json!({
            "kind": column.kind.as_str(),
            "nullCount": column.null_count,
            "nullPercent": column.null_percent,
            "distinctCount": column.distinct_count,
            "min": column.min.as_ref().map(scalar_json),
            "max": column.max.as_ref().map(scalar_json),
            "avg": column.avg,
            "topValues": column
                .top_values
                .iter()
                .map(|top| json!({ "value": top.value, "count": top.count }))
                .collect::<Vec<_>>(),
            "exactness": exactness_json(column.exactness),
        })
    });
    let status = if profile.is_some() {
        Status::Observed
    } else {
        Status::Declared
    };
    Node::new(NodeId::column(&table.column(name)), status).with_properties(json!({
        "schema": table.schema().name(),
        "table": table.name(),
        "name": name,
        "declaredType": declared_type,
        "nullable": declared.map(|(nullable, _)| nullable),
        "ordinal": declared.map(|(_, ordinal)| ordinal),
        "profile": facts,
    }))
}

/// A minimum or maximum: a JSON number for an integer that fits 64 bits or a
/// finite float, and a JSON string otherwise.
fn scalar_json(scalar: &Scalar) -> Value {
    match scalar {
        Scalar::Integer(value) => i64::try_from(*value)
            .map(Value::from)
            .or_else(|_| u64::try_from(*value).map(Value::from))
            .unwrap_or_else(|_| Value::String(value.to_string())),
        Scalar::Float(value) => serde_json::Number::from_f64(*value)
            .map_or_else(|| Value::String(value.to_string()), Value::Number),
        Scalar::Text(text) => Value::String(text.clone()),
    }
}

fn exactness_json(exactness: ColumnExactness) -> Value {
    json!({
        "nullCount": exactness.null_count.as_str(),
        "distinctCount": exactness.distinct_count.as_str(),
        "min": exactness.min.as_str(),
        "max": exactness.max.as_str(),
        "avg": exactness.avg.as_str(),
        "topValues": exactness.top_values.as_str(),
    })
}

pub(crate) fn entity_node(id: NodeId, entity: &SemanticEntity) -> Node {
    Node::new(id, Status::Inferred).with_properties(json!({
        "name": entity.name,
        "table": entity.table,
        "description": entity.description,
        "synonyms": entity.synonyms,
        "dimensions": entity
            .dimensions
            .iter()
            .map(|dimension| dimension.name.as_str())
            .collect::<Vec<_>>(),
        "measures": entity
            .measures
            .iter()
            .map(|measure| measure.name.as_str())
            .collect::<Vec<_>>(),
        "belongsTo": entity.belongs_to,
        "hasMany": entity.has_many,
        "hasOne": entity.has_one,
    }))
}

pub(crate) fn dimension_node(id: NodeId, entity: &str, dimension: &SemanticDimension) -> Node {
    Node::new(id, Status::Inferred).with_properties(json!({
        "entity": entity,
        "name": dimension.name,
        "column": dimension.column,
        "kind": dimension.kind.as_str(),
        "grain": dimension.grain.map(TimeGrain::as_str),
        "values": dimension.values,
        "description": dimension.description,
        "synonyms": dimension.synonyms,
    }))
}

pub(crate) fn measure_node(id: NodeId, entity: &str, measure: &SemanticMeasure) -> Node {
    Node::new(id, Status::Inferred).with_properties(json!({
        "entity": entity,
        "name": measure.name,
        "agg": measure.agg.as_str(),
        "column": measure.column,
        "grain": measure.grain,
        "description": measure.description,
        "synonyms": measure.synonyms,
    }))
}

impl GraphView {
    /// The semantic model the latest recording run built, rebuilt from the
    /// entity nodes of this view in node order, each with the dimension and
    /// measure nodes its `has-dimension` and `has-measure` edges reach, in the
    /// order its `dimensions` and `measures` properties list them.
    ///
    /// It equals, field by field, the model [`observe`] built when it recorded
    /// the run.
    /// A node without a property the recording writes is refused with
    /// [`Error::GraphInput`].
    pub fn semantic_model(&self) -> Result<SemanticModel> {
        let by_id: HashMap<&NodeId, &Node> =
            self.nodes.iter().map(|node| (&node.id, node)).collect();
        let reached = |entity: &NodeId, kind: EdgeKind| -> HashMap<String, &Node> {
            self.edges
                .iter()
                .filter(|edge| edge.kind == kind && &edge.from == entity)
                .filter_map(|edge| by_id.get(&edge.to).copied())
                .filter_map(|node| Some((node.properties.get("name")?.as_str()?.to_owned(), node)))
                .collect()
        };

        let mut entities = Vec::new();
        for node in self
            .nodes
            .iter()
            .filter(|node| node.kind == NodeKind::Entity)
        {
            let dimensions = reached(&node.id, EdgeKind::HasDimension);
            let measures = reached(&node.id, EdgeKind::HasMeasure);
            entities.push(SemanticEntity {
                name: text(node, "name")?,
                table: text(node, "table")?,
                description: optional_text(node, "description")?,
                synonyms: texts(node, "synonyms")?,
                dimensions: texts(node, "dimensions")?
                    .iter()
                    .map(|name| decode_dimension(member(node, &dimensions, name)?))
                    .collect::<Result<_>>()?,
                measures: texts(node, "measures")?
                    .iter()
                    .map(|name| decode_measure(member(node, &measures, name)?))
                    .collect::<Result<_>>()?,
                belongs_to: texts(node, "belongsTo")?,
                has_many: texts(node, "hasMany")?,
                has_one: texts(node, "hasOne")?,
            });
        }
        Ok(SemanticModel { entities })
    }
}

/// The node named `name` among the `members` of the entity `owner`.
fn member<'a>(owner: &Node, members: &HashMap<String, &'a Node>, name: &str) -> Result<&'a Node> {
    members.get(name).copied().ok_or_else(|| {
        Error::graph_input(
            owner.id.as_str(),
            format!("the entity lists {name}, which no node of it holds"),
        )
    })
}

fn decode_dimension(node: &Node) -> Result<SemanticDimension> {
    let kind = match text(node, "kind")?.as_str() {
        "categorical" => DimensionKind::Categorical,
        "time" => DimensionKind::Time,
        other => return Err(invalid(node, "kind", other)),
    };
    let grain = match optional_text(node, "grain")?.as_deref() {
        None => None,
        Some("day") => Some(TimeGrain::Day),
        Some(other) => return Err(invalid(node, "grain", other)),
    };
    Ok(SemanticDimension {
        name: text(node, "name")?,
        column: text(node, "column")?,
        kind,
        grain,
        values: optional_texts(node, "values")?,
        description: optional_text(node, "description")?,
        synonyms: optional_texts(node, "synonyms")?,
    })
}

fn decode_measure(node: &Node) -> Result<SemanticMeasure> {
    let agg = match text(node, "agg")?.as_str() {
        "count" => Aggregation::Count,
        "sum" => Aggregation::Sum,
        other => return Err(invalid(node, "agg", other)),
    };
    Ok(SemanticMeasure {
        name: text(node, "name")?,
        agg,
        column: optional_text(node, "column")?,
        grain: text(node, "grain")?,
        description: optional_text(node, "description")?,
        synonyms: optional_texts(node, "synonyms")?,
    })
}

fn invalid(node: &Node, property: &str, value: &str) -> Error {
    Error::graph_input(
        node.id.as_str(),
        format!("the property {property} holds the unknown value {value}"),
    )
}

fn missing(node: &Node, property: &str, shape: &str) -> Error {
    Error::graph_input(
        node.id.as_str(),
        format!("the property {property} is not {shape}"),
    )
}

/// The string property `property` of `node`.
pub(crate) fn text(node: &Node, property: &str) -> Result<String> {
    node.properties
        .get(property)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| missing(node, property, "a string"))
}

/// The string or `null` property `property` of `node`.
pub(crate) fn optional_text(node: &Node, property: &str) -> Result<Option<String>> {
    match node.properties.get(property) {
        Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        _ => Err(missing(node, property, "a string or null")),
    }
}

/// The array of strings property `property` of `node`.
pub(crate) fn texts(node: &Node, property: &str) -> Result<Vec<String>> {
    optional_texts(node, property)?.ok_or_else(|| missing(node, property, "an array of strings"))
}

/// The array of strings or `null` property `property` of `node`.
pub(crate) fn optional_texts(node: &Node, property: &str) -> Result<Option<Vec<String>>> {
    match node.properties.get(property) {
        Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| item.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .map(Some)
            .ok_or_else(|| missing(node, property, "an array of strings")),
        _ => Err(missing(node, property, "an array of strings or null")),
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;
    use crate::intelligence::{
        Cardinality, ColumnKind, Exactness, ObservationKind, Provenance, RelationshipKind, Signals,
        TopValue,
    };
    use crate::metadata::ColumnMetadata;

    fn schema() -> SchemaId {
        SchemaId::new(SourceId::new("shop.db"), "main")
    }

    fn table(name: &str, columns: &[&str]) -> TableMetadata {
        TableMetadata {
            id: schema().table(name),
            columns: columns
                .iter()
                .enumerate()
                .map(|(ordinal, column)| ColumnMetadata {
                    name: (*column).to_owned(),
                    declared_type: Some("BIGINT".into()),
                    nullable: false,
                    ordinal,
                })
                .collect(),
            constraints: Vec::new(),
        }
    }

    fn endpoint(table: &str, column: &str) -> Endpoint {
        Endpoint {
            table: schema().table(table),
            column: column.into(),
        }
    }

    fn decided(from: (&str, &str), to: (&str, &str), verdict: Verdict) -> DecidedRelationship {
        let from = endpoint(from.0, from.1);
        let to = endpoint(to.0, to.1);
        DecidedRelationship {
            id: NodeId::relationship(
                &from.table.column(from.column.as_str()),
                &to.table.column(to.column.as_str()),
            ),
            key: crate::intelligence::relationship_key(&from, &to),
            from,
            to,
            verdict,
        }
    }

    fn reasons(candidates: &[ConflictCandidate]) -> Vec<(&str, ConflictReason)> {
        candidates
            .iter()
            .map(|candidate| (candidate.key.as_str(), candidate.reason))
            .collect()
    }

    #[test]
    fn a_missing_endpoint_column_or_table_is_a_conflict() {
        let orders = table("orders", &["id", "amount"]);
        let customers = table("customers", &["id"]);
        let column_gone = decided(
            ("orders", "customer_id"),
            ("customers", "id"),
            Verdict::Accepted,
        );
        let table_gone = decided(("orders", "id"), ("invoices", "id"), Verdict::Accepted);
        let candidates = conflict_candidates(
            &[column_gone, table_gone],
            &[&orders, &customers],
            &HashMap::new(),
        );
        assert_eq!(
            reasons(&candidates),
            [
                (
                    "orders.customer_id->customers.id",
                    ConflictReason::EndpointMissing
                ),
                ("orders.id->invoices.id", ConflictReason::EndpointMissing),
            ]
        );
    }

    #[test]
    fn an_accepted_overlap_under_the_floor_is_a_conflict() {
        let orders = table("orders", &["id", "customer_id"]);
        let customers = table("customers", &["id"]);
        let accepted = decided(
            ("orders", "customer_id"),
            ("customers", "id"),
            Verdict::Accepted,
        );
        let overlaps = HashMap::from([(accepted.id.clone(), 0.25)]);
        let candidates = conflict_candidates(
            std::slice::from_ref(&accepted),
            &[&orders, &customers],
            &overlaps,
        );
        assert_eq!(
            candidates,
            [ConflictCandidate {
                relationship: accepted.id.clone(),
                key: "orders.customer_id->customers.id".into(),
                reason: ConflictReason::OverlapBelowFloor { overlap: 0.25 },
            }]
        );

        // At the floor, or with no overlap measured, there is no conflict.
        let at_floor = HashMap::from([(accepted.id.clone(), OVERLAP_FLOOR)]);
        for overlaps in [at_floor, HashMap::new()] {
            let candidates = conflict_candidates(
                std::slice::from_ref(&accepted),
                &[&orders, &customers],
                &overlaps,
            );
            assert!(candidates.is_empty(), "{candidates:?}");
        }
    }

    #[test]
    fn a_rejected_relationship_with_a_missing_endpoint_is_a_conflict_and_a_low_overlap_is_not() {
        let orders = table("orders", &["id", "customer_id"]);
        let customers = table("customers", &["id"]);
        let gone = decided(
            ("orders", "region_id"),
            ("customers", "id"),
            Verdict::Rejected,
        );
        let low = decided(
            ("orders", "customer_id"),
            ("customers", "id"),
            Verdict::Rejected,
        );
        let overlaps = HashMap::from([(low.id.clone(), 0.0)]);
        let candidates = conflict_candidates(&[gone, low], &[&orders, &customers], &overlaps);
        assert_eq!(
            reasons(&candidates),
            [(
                "orders.region_id->customers.id",
                ConflictReason::EndpointMissing
            )]
        );
    }

    #[test]
    fn an_approved_relationship_no_longer_inferred_that_still_overlaps_is_no_conflict() {
        let orders = table("orders", &["id", "customer_id"]);
        let customers = table("customers", &["id"]);
        let accepted = decided(
            ("orders", "customer_id"),
            ("customers", "id"),
            Verdict::Accepted,
        );
        // Discovery no longer reports the pair, and the overlap measured
        // afresh is still at least the floor.
        let overlaps = HashMap::from([(accepted.id.clone(), 0.75)]);
        assert!(conflict_candidates(&[accepted], &[&orders, &customers], &overlaps).is_empty());
    }

    fn column_profile(name: &str, kind: ColumnKind, distinct: u64) -> ColumnProfile {
        ColumnProfile {
            name: name.into(),
            declared_type: Some("BIGINT".into()),
            kind,
            null_count: 0,
            null_percent: 0.0,
            distinct_count: distinct,
            min: Some(Scalar::Integer(1)),
            max: Some(Scalar::Integer(i128::from(i64::MAX) + 1)),
            avg: Some(2.5),
            top_values: vec![TopValue {
                value: "a".into(),
                count: 2,
            }],
            exactness: ColumnExactness::all(Exactness::Exact),
        }
    }

    fn table_profile(name: &str, rows: u64, columns: Vec<ColumnProfile>) -> TableProfile {
        TableProfile {
            table: schema().table(name),
            row_count: rows,
            row_count_exactness: Exactness::Exact,
            sample_size: None,
            sampling: None,
            column_count: columns.len(),
            columns,
        }
    }

    fn relationship(kind: RelationshipKind) -> Relationship {
        Relationship {
            from: endpoint("orders", "customer_id"),
            to: endpoint("customers", "id"),
            confidence: 100,
            cardinality: Cardinality::ManyToOne,
            signals: Signals {
                value_overlap: 1.0,
                name_similarity: 1.0,
                type_match: 1.0,
                cardinality_shape: 1.0,
            },
            kind,
            provenance: match kind {
                RelationshipKind::Declared => Provenance::Constraint {
                    name: Some("fk".into()),
                },
                RelationshipKind::Inferred => Provenance::Inference,
            },
            observed_at: UNIX_EPOCH + Duration::from_millis(1_000),
        }
    }

    #[test]
    fn the_snapshot_holds_every_status_and_the_model_reads_back_equal() {
        let orders = table("orders", &["id", "customer_id", "amount", "status"]);
        let customers = table("customers", &["id", "name"]);
        let secret = table("secret", &["id"]);
        let tables = [&orders, &customers, &secret];
        let profiles = vec![
            table_profile(
                "orders",
                8,
                vec![
                    column_profile("id", ColumnKind::Numeric, 8),
                    column_profile("customer_id", ColumnKind::Numeric, 4),
                    column_profile("amount", ColumnKind::Numeric, 8),
                    column_profile("status", ColumnKind::Text, 2),
                ],
            ),
            table_profile(
                "customers",
                4,
                vec![column_profile("id", ColumnKind::Numeric, 4)],
            ),
        ];
        let observations = vec![
            Observation {
                table: schema().table("customers"),
                column: Some("name".into()),
                kind: ObservationKind::ColumnSkipped,
                reason: "first".into(),
            },
            Observation {
                table: schema().table("secret"),
                column: None,
                kind: ObservationKind::PermissionDenied,
                reason: "denied".into(),
            },
            Observation {
                table: schema().table("customers"),
                column: Some("name".into()),
                kind: ObservationKind::ColumnSkipped,
                reason: "second".into(),
            },
        ];
        let relationships = vec![relationship(RelationshipKind::Declared)];
        let model = build_semantic_model(
            tables.iter().map(|table| table.id.name()),
            &relationships,
            Some(&profiles),
        );
        let source = SourceId::new("shop.db");
        let snapshot = snapshot(
            &Found {
                source: &source,
                tables: &tables,
                profiles: &profiles,
                observations: &observations,
                relationships: &relationships,
                model: &model,
            },
            Vec::new(),
            UNIX_EPOCH,
        )
        .unwrap();

        let status = |id: NodeId| {
            snapshot
                .nodes
                .iter()
                .find(|node| node.id == id)
                .map(|node| node.status)
        };
        let orders_id = schema().table("orders");
        assert_eq!(status(NodeId::source(&source)), Some(Status::Declared));
        assert_eq!(status(NodeId::table(&orders_id)), Some(Status::Observed));
        assert_eq!(
            status(NodeId::column(&orders_id.column("amount"))),
            Some(Status::Observed)
        );
        assert_eq!(
            status(NodeId::table(&schema().table("secret"))),
            Some(Status::Declared)
        );
        assert_eq!(
            status(NodeId::column(&schema().table("customers").column("name"))),
            Some(Status::Declared)
        );
        let skipped =
            NodeId::observation(&schema().table("customers"), Some("name"), "column-skipped");
        assert_eq!(status(skipped.clone()), Some(Status::Observed));
        let skipped = snapshot
            .nodes
            .iter()
            .find(|node| node.id == skipped)
            .unwrap();
        assert_eq!(skipped.properties["reasons"], json!(["first", "second"]));
        let relationship = snapshot
            .nodes
            .iter()
            .find(|node| node.kind == NodeKind::Relationship)
            .unwrap();
        assert_eq!(relationship.status, Status::Declared);
        assert_eq!(relationship.confidence, Some(100.0));
        for node in &snapshot.nodes {
            if matches!(
                node.kind,
                NodeKind::Entity | NodeKind::Dimension | NodeKind::Measure
            ) {
                assert_eq!(node.status, Status::Inferred, "{}", node.id);
                assert_eq!(node.confidence, None, "{}", node.id);
            }
        }
        let amount = snapshot
            .nodes
            .iter()
            .find(|node| node.id == NodeId::column(&orders_id.column("amount")))
            .unwrap();
        assert_eq!(amount.properties["profile"]["min"], json!(1));
        assert_eq!(
            amount.properties["profile"]["max"],
            json!(9_223_372_036_854_775_808_u64)
        );
        assert_eq!(amount.properties["ordinal"], json!(2));

        // Every identifier is held once, and every edge joins two nodes of
        // the snapshot.
        let ids: std::collections::HashSet<&NodeId> =
            snapshot.nodes.iter().map(|node| &node.id).collect();
        assert_eq!(ids.len(), snapshot.nodes.len());
        for edge in &snapshot.edges {
            assert!(ids.contains(&edge.from), "{}", edge.id);
            assert!(ids.contains(&edge.to), "{}", edge.id);
        }
        let customer = NodeId::entity(&source, "Customer");
        let order = NodeId::entity(&source, "Order");
        assert!(
            snapshot
                .edges
                .iter()
                .any(|edge| edge.kind == EdgeKind::HasMany
                    && edge.from == customer
                    && edge.to == order)
        );

        let view = GraphView {
            nodes: snapshot.nodes.clone(),
            edges: snapshot.edges.clone(),
            ..GraphView::default()
        };
        assert_eq!(view.semantic_model().unwrap(), model);
        assert!(
            model
                .entities
                .iter()
                .any(|entity| !entity.dimensions.is_empty())
        );
    }

    #[test]
    fn a_run_without_a_table_is_refused() {
        let error = run_source(&[]).unwrap_err();
        assert!(matches!(error, Error::GraphInput { .. }), "{error:?}");
    }
}
