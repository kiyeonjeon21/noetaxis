//! The typed model of the Data Context Graph: node and edge kinds, statuses,
//! source-qualified identifiers, revisions, decisions, conflicts and the
//! snapshot one recording run produces.
//!
//! Everything here is plain data with no engine and no I/O; the
//! [`graph`](super) module documentation is the specification.

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

use crate::error::{Error, Result};
use crate::ident::{ColumnId, SourceId, TableId};
use crate::intelligence::{Cardinality, Endpoint, Provenance, Relationship, RelationshipKind};
use crate::intelligence::{Signals, Verdict};

/// The schema version of the graph file this build writes and the highest it
/// opens, stored in the file as `PRAGMA user_version`.
pub const GRAPH_SCHEMA_VERSION: u32 = 3;

/// The kind of a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum NodeKind {
    /// A data source, such as a SQLite database or a set of data files.
    Source,
    /// A table or view of a source.
    Table,
    /// A column of a table.
    Column,
    /// A foreign-key relationship between two columns.
    Relationship,
    /// An entity of the semantic model, one per table.
    Entity,
    /// A dimension of an entity.
    Dimension,
    /// A measure of an entity.
    Measure,
    /// A business term of a glossary.
    GlossaryTerm,
    /// What profiling or discovery could not read or report.
    Observation,
}

impl NodeKind {
    /// Every node kind, in declaration order.
    pub const ALL: [Self; 9] = [
        Self::Source,
        Self::Table,
        Self::Column,
        Self::Relationship,
        Self::Entity,
        Self::Dimension,
        Self::Measure,
        Self::GlossaryTerm,
        Self::Observation,
    ];

    /// The kebab-case name, which is also the prefix of a [`NodeId`].
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Table => "table",
            Self::Column => "column",
            Self::Relationship => "relationship",
            Self::Entity => "entity",
            Self::Dimension => "dimension",
            Self::Measure => "measure",
            Self::GlossaryTerm => "glossary-term",
            Self::Observation => "observation",
        }
    }

    /// The kind named `name`, as [`as_str`](Self::as_str) writes it.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == name)
    }
}

impl fmt::Display for NodeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The kind of an edge, directed from its `from` node to its `to` node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EdgeKind {
    /// A source contains a table.
    Contains,
    /// A table has a column.
    HasColumn,
    /// A relationship starts at its referencing column.
    FromColumn,
    /// A relationship ends at its referenced key column.
    ToColumn,
    /// An entity describes a table.
    DescribesTable,
    /// An entity has a dimension.
    HasDimension,
    /// An entity has a measure.
    HasMeasure,
    /// An entity belongs to another entity.
    BelongsTo,
    /// An entity has many of another entity.
    HasMany,
    /// An entity has one of another entity.
    HasOne,
    /// A glossary term maps to a table or a column.
    MapsTo,
    /// An observation is about a table or a column.
    About,
}

impl EdgeKind {
    /// Every edge kind, in declaration order.
    pub const ALL: [Self; 12] = [
        Self::Contains,
        Self::HasColumn,
        Self::FromColumn,
        Self::ToColumn,
        Self::DescribesTable,
        Self::HasDimension,
        Self::HasMeasure,
        Self::BelongsTo,
        Self::HasMany,
        Self::HasOne,
        Self::MapsTo,
        Self::About,
    ];

    /// The kebab-case name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Contains => "contains",
            Self::HasColumn => "has-column",
            Self::FromColumn => "from-column",
            Self::ToColumn => "to-column",
            Self::DescribesTable => "describes-table",
            Self::HasDimension => "has-dimension",
            Self::HasMeasure => "has-measure",
            Self::BelongsTo => "belongs-to",
            Self::HasMany => "has-many",
            Self::HasOne => "has-one",
            Self::MapsTo => "maps-to",
            Self::About => "about",
        }
    }

    /// The kind named `name`, as [`as_str`](Self::as_str) writes it.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == name)
    }
}

impl fmt::Display for EdgeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where a node or an edge stands: what the source states, what was
/// measured, what was inferred or generated, or what a user decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Status {
    /// The source declares it, such as a table, a column or a foreign key.
    Declared,
    /// Profiling measured it, such as a statistic or an observation.
    Observed,
    /// Discovery or the semantic model derived it, such as an inferred
    /// relationship or an entity.
    Inferred,
    /// A generator wrote it, such as a glossary term of a language model.
    Generated,
    /// A user decided it; only a decision produces this status.
    Approved,
}

impl Status {
    /// Every status, in declaration order.
    pub const ALL: [Self; 5] = [
        Self::Declared,
        Self::Observed,
        Self::Inferred,
        Self::Generated,
        Self::Approved,
    ];

    /// `declared`, `observed`, `inferred`, `generated` or `approved`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Declared => "declared",
            Self::Observed => "observed",
            Self::Inferred => "inferred",
            Self::Generated => "generated",
            Self::Approved => "approved",
        }
    }

    /// The status named `name`, as [`as_str`](Self::as_str) writes it.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|status| status.as_str() == name)
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Writes `part` double-quoted, doubling any embedded double quote, as the
/// [`ident`](crate::ident) types render each part.
struct Quoted<'a>(&'a str);

impl fmt::Display for Quoted<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("\"")?;
        f.write_str(&self.0.replace('"', "\"\""))?;
        f.write_str("\"")
    }
}

/// The identifier of a node: the kind's name, a colon, and the quoted
/// [`Display`](fmt::Display) of the source-qualified identifiers it is built
/// on.
///
/// It keeps every name verbatim, case included, so the same source yields the
/// same identifiers on every run.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId {
    text: String,
    kind: NodeKind,
}

impl NodeId {
    fn build(kind: NodeKind, rest: fmt::Arguments<'_>) -> Self {
        Self {
            text: format!("{}:{rest}", kind.as_str()),
            kind,
        }
    }

    /// `source:"<source>"`.
    pub fn source(source: &SourceId) -> Self {
        Self::build(NodeKind::Source, format_args!("{source}"))
    }

    /// `table:"<source>"."<schema>"."<table>"`.
    pub fn table(table: &TableId) -> Self {
        Self::build(NodeKind::Table, format_args!("{table}"))
    }

    /// `column:"<source>"."<schema>"."<table>"."<column>"`.
    pub fn column(column: &ColumnId) -> Self {
        Self::build(NodeKind::Column, format_args!("{column}"))
    }

    /// `relationship:<from column>-><to column>`, each column as
    /// [`ColumnId`] renders it.
    pub fn relationship(from: &ColumnId, to: &ColumnId) -> Self {
        Self::build(NodeKind::Relationship, format_args!("{from}->{to}"))
    }

    /// `entity:"<source>"."<entity>"`.
    pub fn entity(source: &SourceId, entity: &str) -> Self {
        Self::build(
            NodeKind::Entity,
            format_args!("{source}.{}", Quoted(entity)),
        )
    }

    /// `dimension:"<source>"."<entity>"."<dimension>"`.
    pub fn dimension(source: &SourceId, entity: &str, dimension: &str) -> Self {
        Self::build(
            NodeKind::Dimension,
            format_args!("{source}.{}.{}", Quoted(entity), Quoted(dimension)),
        )
    }

    /// `measure:"<source>"."<entity>"."<measure>"`.
    pub fn measure(source: &SourceId, entity: &str, measure: &str) -> Self {
        Self::build(
            NodeKind::Measure,
            format_args!("{source}.{}.{}", Quoted(entity), Quoted(measure)),
        )
    }

    /// `glossary-term:"<source>"."<term>"`.
    pub fn glossary_term(source: &SourceId, term: &str) -> Self {
        Self::build(
            NodeKind::GlossaryTerm,
            format_args!("{source}.{}", Quoted(term)),
        )
    }

    /// `observation:<table>/<kind>` for a whole table, and
    /// `observation:<table>."<column>"/<kind>` for one column.
    pub fn observation(table: &TableId, column: Option<&str>, kind: &str) -> Self {
        match column {
            Some(column) => Self::build(
                NodeKind::Observation,
                format_args!("{table}.{}/{kind}", Quoted(column)),
            ),
            None => Self::build(NodeKind::Observation, format_args!("{table}/{kind}")),
        }
    }

    /// The identifier written as `text`, when it starts with the name of a
    /// node kind and a colon.
    pub fn parse(text: &str) -> Option<Self> {
        let (prefix, _) = text.split_once(':')?;
        let kind = NodeKind::parse(prefix)?;
        Some(Self {
            text: text.to_owned(),
            kind,
        })
    }

    /// The kind its prefix names.
    pub fn kind(&self) -> NodeKind {
        self.kind
    }

    /// The identifier as text.
    pub fn as_str(&self) -> &str {
        &self.text
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

/// The identifier of an edge: `<kind>(<from>, <to>)`, so one pair of nodes has
/// at most one edge of each kind.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EdgeId(String);

impl EdgeId {
    /// The identifier of the edge of `kind` from `from` to `to`.
    pub fn new(kind: EdgeKind, from: &NodeId, to: &NodeId) -> Self {
        Self(format!("{kind}({from}, {to})"))
    }

    /// The identifier as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for EdgeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A node of the graph.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    /// The source-qualified identifier.
    pub id: NodeId,
    /// The kind, which is the kind of [`id`](Self::id).
    pub kind: NodeKind,
    /// The status.
    pub status: Status,
    /// The confidence: from 0 to 100 for a relationship, from 0 to 1 for a
    /// glossary term, and `None` where there is none.
    pub confidence: Option<f64>,
    /// The facts of the node, a JSON object whose keys depend on the kind.
    pub properties: Value,
    /// The user's decision, which only a read of a stored graph sets: every
    /// write path except the decision refuses a node that carries one.
    pub decision: Option<Decision>,
}

impl Node {
    /// A node with `id` and `status`, its kind taken from `id`, without a
    /// confidence, with no properties and no decision.
    pub fn new(id: NodeId, status: Status) -> Self {
        Self {
            kind: id.kind(),
            id,
            status,
            confidence: None,
            properties: Value::Object(Map::new()),
            decision: None,
        }
    }

    /// This node with `confidence`.
    pub fn with_confidence(mut self, confidence: f64) -> Self {
        self.confidence = Some(confidence);
        self
    }

    /// This node with `properties`.
    pub fn with_properties(mut self, properties: Value) -> Self {
        self.properties = properties;
        self
    }

    /// The relationship node of `relationship`: status `declared` for a
    /// foreign key the source declares and `inferred` otherwise, its
    /// confidence, and the properties `key`, `from` and `to` (each
    /// `{"schema", "table", "column"}` with the bare table name),
    /// `cardinality`, `signals` (`valueOverlap`, `nameSimilarity`,
    /// `typeMatch`, `cardinalityShape`), `kind`, `provenance`
    /// (`{"source", "constraint"}`) and `observedAt` in Unix milliseconds.
    ///
    /// It fails when `observed_at` is before the Unix epoch.
    pub fn relationship(relationship: &Relationship) -> Result<Self> {
        let status = match relationship.kind {
            RelationshipKind::Declared => Status::Declared,
            RelationshipKind::Inferred => Status::Inferred,
        };
        let constraint = match &relationship.provenance {
            Provenance::Constraint { name } => name.clone(),
            Provenance::Inference | Provenance::Override => None,
        };
        let id = NodeId::relationship(
            &endpoint_column(&relationship.from),
            &endpoint_column(&relationship.to),
        );
        let properties = json!({
            "key": relationship.key(),
            "from": endpoint_json(&relationship.from),
            "to": endpoint_json(&relationship.to),
            "cardinality": relationship.cardinality.as_str(),
            "signals": signals_json(&relationship.signals),
            "kind": relationship.kind.as_str(),
            "provenance": {
                "source": relationship.provenance.as_str(),
                "constraint": constraint,
            },
            "observedAt": unix_millis(relationship.observed_at)?,
        });
        Ok(Self::new(id, status)
            .with_confidence(f64::from(relationship.confidence))
            .with_properties(properties))
    }

    /// The `relationshipKey` of a relationship node, from its `key`
    /// property.
    pub fn relationship_key(&self) -> Option<&str> {
        if self.kind != NodeKind::Relationship {
            return None;
        }
        self.properties.get("key")?.as_str()
    }

    /// The key, confidence, cardinality and signals of a relationship node in
    /// the form [`Node::relationship`] writes it, or `None` when it is not a
    /// relationship or lacks one of them.
    pub fn relationship_facts(&self) -> Option<RelationshipFacts> {
        let key = self.relationship_key()?.to_owned();
        let confidence = self.confidence?;
        if !(0.0..=100.0).contains(&confidence) || confidence.fract() != 0.0 {
            return None;
        }
        let confidence = u32::try_from(confidence as u64).ok()?;
        let cardinality = parse_cardinality(self.properties.get("cardinality")?.as_str()?)?;
        let signals = parse_signals(self.properties.get("signals")?)?;
        Some(RelationshipFacts {
            key,
            confidence,
            cardinality,
            signals,
        })
    }
}

/// The column of a relationship endpoint.
fn endpoint_column(endpoint: &Endpoint) -> ColumnId {
    endpoint.table.column(endpoint.column.as_str())
}

fn endpoint_json(endpoint: &Endpoint) -> Value {
    json!({
        "schema": endpoint.table.schema().name(),
        "table": endpoint.table.name(),
        "column": endpoint.column,
    })
}

/// The signals with the field names `discover` prints.
pub(crate) fn signals_json(signals: &Signals) -> Value {
    json!({
        "valueOverlap": signals.value_overlap,
        "nameSimilarity": signals.name_similarity,
        "typeMatch": signals.type_match,
        "cardinalityShape": signals.cardinality_shape,
    })
}

/// The signals [`signals_json`] wrote.
pub(crate) fn parse_signals(value: &Value) -> Option<Signals> {
    let field = |name: &str| value.get(name).and_then(Value::as_f64);
    Some(Signals {
        value_overlap: field("valueOverlap")?,
        name_similarity: field("nameSimilarity")?,
        type_match: field("typeMatch")?,
        cardinality_shape: field("cardinalityShape")?,
    })
}

/// The cardinality [`Cardinality::as_str`] named `name`.
pub(crate) fn parse_cardinality(name: &str) -> Option<Cardinality> {
    [Cardinality::ManyToOne, Cardinality::OneToOne]
        .into_iter()
        .find(|cardinality| cardinality.as_str() == name)
}

/// `time` in whole milliseconds since the Unix epoch, refused before it.
pub(crate) fn unix_millis(time: SystemTime) -> Result<i64> {
    let since = time.duration_since(UNIX_EPOCH).map_err(|_| {
        Error::graph_input("time", "a time before the Unix epoch cannot be recorded")
    })?;
    i64::try_from(since.as_millis())
        .map_err(|_| Error::graph_input("time", "the time is too far in the future to record"))
}

/// The key, confidence, cardinality and signals of a relationship node.
#[derive(Debug, Clone, PartialEq)]
pub struct RelationshipFacts {
    /// The `relationshipKey`, `from_table.from_column->to_table.to_column`.
    pub key: String,
    /// The confidence from 0 to 100.
    pub confidence: u32,
    /// The cardinality.
    pub cardinality: Cardinality,
    /// The four signals.
    pub signals: Signals,
}

/// An edge of the graph.
#[derive(Debug, Clone, PartialEq)]
pub struct Edge {
    /// The identifier, built from the kind and the two nodes.
    pub id: EdgeId,
    /// The kind.
    pub kind: EdgeKind,
    /// The node the edge starts at.
    pub from: NodeId,
    /// The node the edge ends at.
    pub to: NodeId,
    /// The status.
    pub status: Status,
    /// The confidence, where there is one.
    pub confidence: Option<f64>,
    /// The facts of the edge, a JSON object.
    pub properties: Value,
}

impl Edge {
    /// The edge of `kind` from `from` to `to` with `status`, without a
    /// confidence and with no properties.
    pub fn new(kind: EdgeKind, from: NodeId, to: NodeId, status: Status) -> Self {
        Self {
            id: EdgeId::new(kind, &from, &to),
            kind,
            from,
            to,
            status,
            confidence: None,
            properties: Value::Object(Map::new()),
        }
    }

    /// This edge with `confidence`.
    pub fn with_confidence(mut self, confidence: f64) -> Self {
        self.confidence = Some(confidence);
        self
    }

    /// This edge with `properties`.
    pub fn with_properties(mut self, properties: Value) -> Self {
        self.properties = properties;
        self
    }
}

/// One recording run of discovery, numbered from 1 in the order recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Revision {
    /// The number, 1 for the first run of a graph.
    pub number: u64,
    /// When the run observed the source, to the millisecond.
    pub observed_at: SystemTime,
}

/// A user's decision on a relationship, with what the relationship was when
/// the user decided.
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    /// Accepted or rejected.
    pub verdict: Verdict,
    /// Who or what recorded it, such as `cli`.
    pub recorded_by: String,
    /// When it was recorded, to the millisecond.
    pub decided_at: SystemTime,
    /// The relationship's confidence, cardinality and signals when the user
    /// decided, or `None` for a relationship known only by its key, which has
    /// none of them.
    pub facts: Option<DecisionFacts>,
}

/// The confidence, cardinality and signals a relationship had when a user
/// decided on it; a decision has all three or none.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DecisionFacts {
    /// The confidence from 0 to 100.
    pub confidence: u32,
    /// The cardinality.
    pub cardinality: Cardinality,
    /// The four signals.
    pub signals: Signals,
}

impl From<&RelationshipFacts> for DecisionFacts {
    fn from(facts: &RelationshipFacts) -> Self {
        Self {
            confidence: facts.confidence,
            cardinality: facts.cardinality,
            signals: facts.signals,
        }
    }
}

/// A stored decision: the relationship it is about and the decision.
#[derive(Debug, Clone, PartialEq)]
pub struct DecisionRecord {
    /// The relationship node the decision is about.
    pub relationship: NodeId,
    /// Its `relationshipKey`.
    pub key: String,
    /// The decision.
    pub decision: Decision,
}

/// Why a recording run contradicts a decided relationship.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ConflictReason {
    /// An endpoint column or table of the relationship is no longer in the
    /// source.
    EndpointMissing,
    /// The value overlap of an accepted relationship, measured afresh, is
    /// below [`OVERLAP_FLOOR`](crate::intelligence::signals::OVERLAP_FLOOR).
    OverlapBelowFloor {
        /// The value overlap the run measured.
        overlap: f64,
    },
}

impl ConflictReason {
    /// `endpoint-missing` or `overlap-below-floor`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::EndpointMissing => "endpoint-missing",
            Self::OverlapBelowFloor { .. } => "overlap-below-floor",
        }
    }
}

impl fmt::Display for ConflictReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A contradiction a recording run found for a decided relationship, before
/// it is recorded.
#[derive(Debug, Clone, PartialEq)]
pub struct ConflictCandidate {
    /// The relationship node.
    pub relationship: NodeId,
    /// Its `relationshipKey`.
    pub key: String,
    /// Why the run contradicts it.
    pub reason: ConflictReason,
}

/// A recorded conflict: a contradiction found by the run of `revision`.
#[derive(Debug, Clone, PartialEq)]
pub struct Conflict {
    /// The relationship node.
    pub relationship: NodeId,
    /// Its `relationshipKey`.
    pub key: String,
    /// Why the run contradicts it.
    pub reason: ConflictReason,
    /// The revision of the run that found it.
    pub revision: u64,
}

/// What one recording run of discovery found in one source.
#[derive(Debug, Clone, PartialEq)]
pub struct RunSnapshot {
    /// The source the run read.
    pub source: SourceId,
    /// When the run observed the source.
    pub observed_at: SystemTime,
    /// Every node the run found, in a stable order.
    pub nodes: Vec<Node>,
    /// Every edge the run found, in a stable order.
    pub edges: Vec<Edge>,
    /// The contradictions the run measured for relationships; only those of a
    /// decided relationship are recorded.
    pub conflict_candidates: Vec<ConflictCandidate>,
}

/// An item supplied from outside a recording run.
#[derive(Debug, Clone, PartialEq)]
pub enum IngestItem {
    /// A node.
    Node(Node),
    /// An edge.
    Edge(Edge),
}

/// The latest state of a graph.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GraphView {
    /// The latest revision, or `None` before the first recording run.
    pub revision: Option<Revision>,
    /// The nodes of the latest revision, then the ingested and glossary
    /// nodes, then the decided relationships the latest revision no longer
    /// holds; decided relationships carry their decision.
    pub nodes: Vec<Node>,
    /// The edges of the latest revision, then the ingested edges.
    pub edges: Vec<Edge>,
    /// The conflicts the latest revision recorded.
    pub conflicts: Vec<Conflict>,
}

impl GraphView {
    /// The node with `id`.
    pub fn node(&self, id: &NodeId) -> Option<&Node> {
        self.nodes.iter().find(|node| &node.id == id)
    }

    /// The relationship nodes, in node order.
    pub fn relationships(&self) -> impl Iterator<Item = &Node> {
        self.nodes
            .iter()
            .filter(|node| node.kind == NodeKind::Relationship)
    }

    /// Whether the relationship `id` is stale: the latest revision recorded a
    /// conflict for it.
    pub fn is_stale(&self, id: &NodeId) -> bool {
        self.conflicts
            .iter()
            .any(|conflict| &conflict.relationship == id)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::ident::SchemaId;
    use crate::intelligence::DECLARED_CONFIDENCE;

    fn schema(source: &str) -> SchemaId {
        SchemaId::new(SourceId::new(source), "main")
    }

    fn relationship() -> Relationship {
        let schema = schema("shop.db");
        Relationship {
            from: Endpoint {
                table: schema.table("Orders"),
                column: "customer_id".into(),
            },
            to: Endpoint {
                table: schema.table("Customers"),
                column: "id".into(),
            },
            confidence: DECLARED_CONFIDENCE,
            cardinality: Cardinality::ManyToOne,
            signals: Signals {
                value_overlap: 1.0,
                name_similarity: 0.9,
                type_match: 1.0,
                cardinality_shape: 1.0,
            },
            kind: RelationshipKind::Declared,
            provenance: Provenance::Constraint {
                name: Some("fk_orders_customer".into()),
            },
            observed_at: UNIX_EPOCH + Duration::from_millis(1_765_000_000_000),
        }
    }

    #[test]
    fn names_round_trip() {
        for kind in NodeKind::ALL {
            assert_eq!(NodeKind::parse(kind.as_str()), Some(kind));
        }
        for kind in EdgeKind::ALL {
            assert_eq!(EdgeKind::parse(kind.as_str()), Some(kind));
        }
        for status in Status::ALL {
            assert_eq!(Status::parse(status.as_str()), Some(status));
        }
        assert_eq!(NodeKind::parse("Table"), None);
        assert_eq!(Status::parse("accepted"), None);
    }

    #[test]
    fn identifiers_are_source_qualified_and_case_preserving() {
        let table = schema("shop.db").table("OrderItems");
        let column = table.column("Customer \"ID\"");
        assert_eq!(
            NodeId::table(&table).as_str(),
            "table:\"shop.db\".\"main\".\"OrderItems\""
        );
        assert_eq!(
            NodeId::column(&column).as_str(),
            "column:\"shop.db\".\"main\".\"OrderItems\".\"Customer \"\"ID\"\"\""
        );
        assert_ne!(
            NodeId::table(&table),
            NodeId::table(&schema("shop.db").table("orderitems"))
        );
        assert_ne!(
            NodeId::table(&table),
            NodeId::table(&schema("other.db").table("OrderItems"))
        );
        assert_eq!(
            NodeId::entity(&SourceId::new("shop.db"), "OrderItems").as_str(),
            "entity:\"shop.db\".\"OrderItems\""
        );
        assert_eq!(
            NodeId::observation(&table, None, "permission-denied").as_str(),
            "observation:\"shop.db\".\"main\".\"OrderItems\"/permission-denied"
        );
        let parsed = NodeId::parse(NodeId::column(&column).as_str());
        assert_eq!(parsed, Some(NodeId::column(&column)));
        assert_eq!(NodeId::parse("nothing:\"x\""), None);
        assert_eq!(NodeId::parse("no colon"), None);
    }

    #[test]
    fn a_relationship_node_keeps_its_facts() {
        let relationship = relationship();
        let node = Node::relationship(&relationship).unwrap();
        assert_eq!(node.kind, NodeKind::Relationship);
        assert_eq!(node.status, Status::Declared);
        assert_eq!(node.confidence, Some(100.0));
        assert_eq!(
            node.relationship_key(),
            Some("Orders.customer_id->Customers.id")
        );
        assert_eq!(
            node.properties["provenance"],
            json!({"source": "constraint", "constraint": "fk_orders_customer"})
        );
        assert_eq!(node.properties["observedAt"], json!(1_765_000_000_000_i64));
        let facts = node.relationship_facts().unwrap();
        assert_eq!(facts.key, relationship.key());
        assert_eq!(facts.confidence, 100);
        assert_eq!(facts.cardinality, Cardinality::ManyToOne);
        assert_eq!(facts.signals, relationship.signals);

        let inferred = Node::relationship(&Relationship {
            kind: RelationshipKind::Inferred,
            provenance: Provenance::Inference,
            confidence: 87,
            ..relationship
        })
        .unwrap();
        assert_eq!(inferred.status, Status::Inferred);
        assert_eq!(inferred.relationship_facts().unwrap().confidence, 87);
    }

    #[test]
    fn times_before_the_epoch_are_refused() {
        assert_eq!(
            unix_millis(UNIX_EPOCH + Duration::from_millis(5)).unwrap(),
            5
        );
        assert!(unix_millis(UNIX_EPOCH - Duration::from_secs(1)).is_err());
    }
}
