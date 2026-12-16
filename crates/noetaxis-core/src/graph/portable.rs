//! The portable form of a graph: one versioned JSON document holding
//! everything a graph file holds, so a graph can leave its SQLite file and
//! come back without loss.
//!
//! Nothing here reads a file or links an engine: [`to_json`] writes a
//! [`PortableGraph`] as text and [`parse`] reads one from text;
//! `GraphStore::export_portable` and `GraphStore::import_portable` move it out
//! of and into a graph file.
//! `docs/graph-export-format.md` describes every field, and ADR 0015 records
//! the decisions.
//!
//! # The document
//!
//! One JSON object with, in this order:
//!
//! - `format`, [`PORTABLE_FORMAT`], and `formatVersion`,
//!   [`PORTABLE_FORMAT_VERSION`];
//! - `graphSchemaVersion`, [`GRAPH_SCHEMA_VERSION`], the schema version of
//!   the graph file the document was read from and is written into;
//! - `source`, the source the graph is bound to, or `null`;
//! - `revisions`, in order, each with its `number`, `observedAt` and the
//!   `nodes`, `edges` and `conflicts` its run recorded, in run order;
//! - `decisions`, the whole decision history in the order recorded, each
//!   with its `key`, `relationship`, `verdict`, `recordedBy`, `decidedAt`, its
//!   `facts` or `null`, and the relationship `node` as it was when decided;
//! - `items`, the ingested items and glossary terms, in stored order, each
//!   tagged by its `element`, `node` or `edge`.
//!
//! Every object is written from a struct, its keys in declaration order, and
//! every time is an integer of Unix milliseconds, so the same graph gives the
//! same bytes.
//!
//! # Refusals
//!
//! [`parse`] refuses, with [`Error::Config`] whose field is the JSON path at
//! fault: invalid JSON, at `$`; a value of the wrong type, a missing key and a
//! key the format does not define; a `format` other than
//! [`PORTABLE_FORMAT`], a `formatVersion` other than
//! [`PORTABLE_FORMAT_VERSION`] and a `graphSchemaVersion` other than
//! [`GRAPH_SCHEMA_VERSION`], each naming the value found and the one
//! supported, before anything else is read; an unknown node kind, edge kind,
//! status, verdict, cardinality or conflict reason; and everything [`check`]
//! refuses.

use std::collections::HashSet;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{Map, Value};

use super::model::{
    Conflict, ConflictReason, Decision, DecisionFacts, DecisionRecord, Edge, EdgeId, EdgeKind,
    GRAPH_SCHEMA_VERSION, IngestItem, Node, NodeId, NodeKind, Revision, Status, parse_cardinality,
    unix_millis,
};
use crate::error::{Error, Result};
use crate::ident::SourceId;
use crate::intelligence::{Signals, Verdict};

/// The name of the format, the document's `format`.
pub const PORTABLE_FORMAT: &str = "noetaxis-graph";

/// The version of the format this build writes and reads, the document's
/// `formatVersion`.
pub const PORTABLE_FORMAT_VERSION: u32 = 1;

/// A whole graph in its portable form.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PortableGraph {
    /// The source the graph is bound to, `None` before its first revision.
    pub source: Option<SourceId>,
    /// Every revision, numbered from 1 in order.
    pub revisions: Vec<PortableRevision>,
    /// The whole decision history, in the order recorded.
    pub decisions: Vec<PortableDecision>,
    /// The items kept outside the revisions, ingested items and glossary
    /// terms, in stored order.
    pub items: Vec<IngestItem>,
}

/// One revision with everything its run recorded.
#[derive(Debug, Clone, PartialEq)]
pub struct PortableRevision {
    /// The number and the observation time.
    pub revision: Revision,
    /// The nodes, in run order.
    pub nodes: Vec<Node>,
    /// The edges, in run order.
    pub edges: Vec<Edge>,
    /// The conflicts the run recorded, in the order recorded, each of this
    /// revision.
    pub conflicts: Vec<Conflict>,
}

/// One decision of the history with the relationship node as it was when
/// decided.
#[derive(Debug, Clone, PartialEq)]
pub struct PortableDecision {
    /// The decision and the relationship it is about.
    pub record: DecisionRecord,
    /// The relationship node as decided, whose identifier is the record's
    /// relationship and which carries no decision itself.
    pub node: Node,
}

/// Writes `graph` as the portable document, pretty-printed with two-space
/// indentation and without a trailing newline.
///
/// It fails when a time is before the Unix epoch.
pub fn to_json(graph: &PortableGraph) -> Result<String> {
    let document = DocumentJson {
        format: PORTABLE_FORMAT,
        format_version: PORTABLE_FORMAT_VERSION,
        graph_schema_version: GRAPH_SCHEMA_VERSION,
        source: graph.source.as_ref().map(SourceId::as_str),
        revisions: graph
            .revisions
            .iter()
            .map(revision_json)
            .collect::<Result<_>>()?,
        decisions: graph
            .decisions
            .iter()
            .map(decision_json)
            .collect::<Result<_>>()?,
        items: graph.items.iter().map(item_json).collect(),
    };
    serde_json::to_string_pretty(&document).map_err(|error| {
        Error::graph_input("portable document", format!("cannot be written: {error}"))
    })
}

/// Reads a portable document from `text` and checks it with [`check`]; see
/// the module documentation for what it refuses.
pub fn parse(text: &str) -> Result<PortableGraph> {
    let value: Value = serde_json::from_str(text)
        .map_err(|error| Error::config("$", format!("invalid JSON: {error}")))?;
    let Value::Object(fields) = &value else {
        return Err(expected("$", "an object", &value));
    };
    check_versions(fields)?;
    let fields = object(&value, "$", &DOCUMENT_KEYS)?;
    let source = match required(fields, "$", "source")? {
        Value::Null => None,
        Value::String(name) => Some(SourceId::new(name.as_str())),
        other => return Err(expected("$.source", "a string or null", other)),
    };
    let revisions = array(fields, "$", "revisions")?
        .iter()
        .enumerate()
        .map(|(index, value)| parse_revision(value, &format!("$.revisions[{index}]")))
        .collect::<Result<_>>()?;
    let decisions = array(fields, "$", "decisions")?
        .iter()
        .enumerate()
        .map(|(index, value)| parse_decision(value, &format!("$.decisions[{index}]")))
        .collect::<Result<_>>()?;
    let items = array(fields, "$", "items")?
        .iter()
        .enumerate()
        .map(|(index, value)| parse_item(value, &format!("$.items[{index}]")))
        .collect::<Result<_>>()?;
    let graph = PortableGraph {
        source,
        revisions,
        decisions,
        items,
    };
    check(&graph)?;
    Ok(graph)
}

/// Checks what a graph file holds of `graph`, with [`Error::Config`] whose
/// field is the JSON path at fault, and refuses:
///
/// - revisions without a source;
/// - revision numbers that are not 1, 2, 3 and so on, in order;
/// - a node, edge or item with status approved, which only a decision
///   produces, or a node carrying a decision;
/// - a node whose kind is not its identifier's, or an edge whose identifier is
///   not the one of its kind and nodes;
/// - a conflict that is not of its revision or names a node that is not a
///   relationship;
/// - a decision in a document without revisions, on a node that is not a
///   relationship, whose node is not its relationship or claims status
///   approved, or whose confidence is above 100;
/// - two items with the same identifier.
pub fn check(graph: &PortableGraph) -> Result<()> {
    if graph.source.is_none() && !graph.revisions.is_empty() {
        return Err(Error::config(
            "$.source",
            "a graph with revisions is bound to their source, so the source cannot be null",
        ));
    }
    for (number, revision) in (1_u64..).zip(&graph.revisions) {
        let path = format!("$.revisions[{}]", number - 1);
        if revision.revision.number != number {
            return Err(Error::config(
                format!("{path}.number"),
                format!(
                    "expected revision number {number}, found {}: revisions are numbered \
                     from 1 in order",
                    revision.revision.number
                ),
            ));
        }
        for (index, node) in revision.nodes.iter().enumerate() {
            check_node(node, &format!("{path}.nodes[{index}]"))?;
        }
        for (index, edge) in revision.edges.iter().enumerate() {
            check_edge(edge, &format!("{path}.edges[{index}]"))?;
        }
        for (index, conflict) in revision.conflicts.iter().enumerate() {
            let path = format!("{path}.conflicts[{index}]");
            if conflict.revision != number {
                return Err(Error::config(
                    path,
                    format!(
                        "the conflict is of revision {}, not of the revision {number} that holds it",
                        conflict.revision
                    ),
                ));
            }
            check_relationship(&conflict.relationship, &format!("{path}.relationship"))?;
        }
    }
    for (index, decision) in graph.decisions.iter().enumerate() {
        let path = format!("$.decisions[{index}]");
        if graph.revisions.is_empty() {
            return Err(Error::config(
                path,
                "a decision is on a relationship of a revision, and the document has no revision",
            ));
        }
        check_relationship(
            &decision.record.relationship,
            &format!("{path}.relationship"),
        )?;
        if decision.node.id != decision.record.relationship {
            return Err(Error::config(
                format!("{path}.node"),
                format!(
                    "the node {} is not the decided relationship {}",
                    decision.node.id, decision.record.relationship
                ),
            ));
        }
        check_node(&decision.node, &format!("{path}.node"))?;
        if let Some(facts) = &decision.record.decision.facts
            && facts.confidence > 100
        {
            return Err(Error::config(
                format!("{path}.facts.confidence"),
                format!(
                    "expected a confidence from 0 to 100, found {}",
                    facts.confidence
                ),
            ));
        }
    }
    let mut seen = HashSet::new();
    for (index, item) in graph.items.iter().enumerate() {
        let path = format!("$.items[{index}]");
        let id = match item {
            IngestItem::Node(node) => {
                check_node(node, &path)?;
                node.id.as_str()
            }
            IngestItem::Edge(edge) => {
                check_edge(edge, &path)?;
                edge.id.as_str()
            }
        };
        if !seen.insert(id) {
            return Err(Error::config(
                format!("{path}.id"),
                format!("the item {id} appears twice, and a graph holds one copy of each item"),
            ));
        }
    }
    Ok(())
}

fn check_node(node: &Node, path: &str) -> Result<()> {
    if node.status == Status::Approved {
        return Err(approved(path));
    }
    if node.decision.is_some() {
        return Err(Error::config(
            path,
            "the node carries a decision, which only the decision history records",
        ));
    }
    if node.kind != node.id.kind() {
        return Err(Error::config(
            format!("{path}.kind"),
            format!(
                "the node has kind {} but its identifier names kind {}",
                node.kind,
                node.id.kind()
            ),
        ));
    }
    Ok(())
}

fn check_edge(edge: &Edge, path: &str) -> Result<()> {
    if edge.status == Status::Approved {
        return Err(approved(path));
    }
    let id = EdgeId::new(edge.kind, &edge.from, &edge.to);
    if edge.id != id {
        return Err(Error::config(
            format!("{path}.id"),
            format!("the edge identifier is not {id}, the one of its kind and nodes"),
        ));
    }
    Ok(())
}

fn check_relationship(id: &NodeId, path: &str) -> Result<()> {
    if id.kind() != NodeKind::Relationship {
        return Err(Error::config(
            path,
            format!("{id} is a {} node, not a relationship", id.kind()),
        ));
    }
    Ok(())
}

fn approved(path: &str) -> Error {
    Error::config(
        format!("{path}.status"),
        "status approved is produced only by a decision on a relationship, \
         so only the decision history may hold it",
    )
}

// Writing.

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DocumentJson<'a> {
    format: &'static str,
    format_version: u32,
    graph_schema_version: u32,
    source: Option<&'a str>,
    revisions: Vec<RevisionJson<'a>>,
    decisions: Vec<DecisionJson<'a>>,
    items: Vec<ItemJson<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RevisionJson<'a> {
    number: u64,
    observed_at: i64,
    nodes: Vec<NodeJson<'a>>,
    edges: Vec<EdgeJson<'a>>,
    conflicts: Vec<ConflictJson<'a>>,
}

#[derive(Serialize)]
struct NodeJson<'a> {
    id: &'a str,
    kind: &'static str,
    status: &'static str,
    confidence: Option<f64>,
    properties: &'a Value,
}

#[derive(Serialize)]
struct EdgeJson<'a> {
    id: &'a str,
    kind: &'static str,
    from: &'a str,
    to: &'a str,
    status: &'static str,
    confidence: Option<f64>,
    properties: &'a Value,
}

#[derive(Serialize)]
struct ConflictJson<'a> {
    relationship: &'a str,
    key: &'a str,
    reason: &'static str,
    overlap: Option<f64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DecisionJson<'a> {
    key: &'a str,
    relationship: &'a str,
    verdict: &'static str,
    recorded_by: &'a str,
    decided_at: i64,
    facts: Option<FactsJson>,
    node: DecidedNodeJson<'a>,
}

#[derive(Serialize)]
struct FactsJson {
    confidence: u32,
    cardinality: &'static str,
    signals: SignalsJson,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SignalsJson {
    value_overlap: f64,
    name_similarity: f64,
    type_match: f64,
    cardinality_shape: f64,
}

#[derive(Serialize)]
struct DecidedNodeJson<'a> {
    status: &'static str,
    confidence: Option<f64>,
    properties: &'a Value,
}

#[derive(Serialize)]
#[serde(tag = "element", rename_all = "lowercase")]
enum ItemJson<'a> {
    Node(NodeJson<'a>),
    Edge(EdgeJson<'a>),
}

fn revision_json(revision: &PortableRevision) -> Result<RevisionJson<'_>> {
    Ok(RevisionJson {
        number: revision.revision.number,
        observed_at: unix_millis(revision.revision.observed_at)?,
        nodes: revision.nodes.iter().map(node_json).collect(),
        edges: revision.edges.iter().map(edge_json).collect(),
        conflicts: revision
            .conflicts
            .iter()
            .map(|conflict| ConflictJson {
                relationship: conflict.relationship.as_str(),
                key: &conflict.key,
                reason: conflict.reason.as_str(),
                overlap: match conflict.reason {
                    ConflictReason::OverlapBelowFloor { overlap } => Some(overlap),
                    ConflictReason::EndpointMissing => None,
                },
            })
            .collect(),
    })
}

fn node_json(node: &Node) -> NodeJson<'_> {
    NodeJson {
        id: node.id.as_str(),
        kind: node.kind.as_str(),
        status: node.status.as_str(),
        confidence: node.confidence,
        properties: &node.properties,
    }
}

fn edge_json(edge: &Edge) -> EdgeJson<'_> {
    EdgeJson {
        id: edge.id.as_str(),
        kind: edge.kind.as_str(),
        from: edge.from.as_str(),
        to: edge.to.as_str(),
        status: edge.status.as_str(),
        confidence: edge.confidence,
        properties: &edge.properties,
    }
}

fn decision_json(decision: &PortableDecision) -> Result<DecisionJson<'_>> {
    let record = &decision.record;
    Ok(DecisionJson {
        key: &record.key,
        relationship: record.relationship.as_str(),
        verdict: record.decision.verdict.as_str(),
        recorded_by: &record.decision.recorded_by,
        decided_at: unix_millis(record.decision.decided_at)?,
        facts: record.decision.facts.map(|facts| FactsJson {
            confidence: facts.confidence,
            cardinality: facts.cardinality.as_str(),
            signals: SignalsJson {
                value_overlap: facts.signals.value_overlap,
                name_similarity: facts.signals.name_similarity,
                type_match: facts.signals.type_match,
                cardinality_shape: facts.signals.cardinality_shape,
            },
        }),
        node: DecidedNodeJson {
            status: decision.node.status.as_str(),
            confidence: decision.node.confidence,
            properties: &decision.node.properties,
        },
    })
}

fn item_json(item: &IngestItem) -> ItemJson<'_> {
    match item {
        IngestItem::Node(node) => ItemJson::Node(node_json(node)),
        IngestItem::Edge(edge) => ItemJson::Edge(edge_json(edge)),
    }
}

// Reading.

type Fields = Map<String, Value>;

const DOCUMENT_KEYS: [&str; 7] = [
    "format",
    "formatVersion",
    "graphSchemaVersion",
    "source",
    "revisions",
    "decisions",
    "items",
];
const REVISION_KEYS: [&str; 5] = ["number", "observedAt", "nodes", "edges", "conflicts"];
const NODE_KEYS: [&str; 5] = ["id", "kind", "status", "confidence", "properties"];
const EDGE_KEYS: [&str; 7] = [
    "id",
    "kind",
    "from",
    "to",
    "status",
    "confidence",
    "properties",
];
const ITEM_NODE_KEYS: [&str; 6] = [
    "element",
    "id",
    "kind",
    "status",
    "confidence",
    "properties",
];
const ITEM_EDGE_KEYS: [&str; 8] = [
    "element",
    "id",
    "kind",
    "from",
    "to",
    "status",
    "confidence",
    "properties",
];
const CONFLICT_KEYS: [&str; 4] = ["relationship", "key", "reason", "overlap"];
const DECISION_KEYS: [&str; 7] = [
    "key",
    "relationship",
    "verdict",
    "recordedBy",
    "decidedAt",
    "facts",
    "node",
];
const FACTS_KEYS: [&str; 3] = ["confidence", "cardinality", "signals"];
const SIGNALS_KEYS: [&str; 4] = [
    "valueOverlap",
    "nameSimilarity",
    "typeMatch",
    "cardinalityShape",
];
const DECIDED_NODE_KEYS: [&str; 3] = ["status", "confidence", "properties"];

/// Refuses a `format`, `formatVersion` or `graphSchemaVersion` this build
/// does not read, naming the value found and the one supported.
fn check_versions(fields: &Fields) -> Result<()> {
    let format = required(fields, "$", "format")?;
    if format.as_str() != Some(PORTABLE_FORMAT) {
        return Err(Error::config(
            "$.format",
            format!(
                "unknown format {}: this build reads only the format \"{PORTABLE_FORMAT}\"",
                describe(format)
            ),
        ));
    }
    let version = required(fields, "$", "formatVersion")?;
    if version.as_u64() != Some(u64::from(PORTABLE_FORMAT_VERSION)) {
        return Err(Error::config(
            "$.formatVersion",
            format!(
                "unsupported format version {}: this build supports format version \
                 {PORTABLE_FORMAT_VERSION} only",
                describe(version)
            ),
        ));
    }
    let schema = required(fields, "$", "graphSchemaVersion")?;
    if schema.as_u64() != Some(u64::from(GRAPH_SCHEMA_VERSION)) {
        return Err(Error::config(
            "$.graphSchemaVersion",
            format!(
                "unsupported graph schema version {}: this build supports graph schema \
                 version {GRAPH_SCHEMA_VERSION} only",
                describe(schema)
            ),
        ));
    }
    Ok(())
}

fn parse_revision(value: &Value, path: &str) -> Result<PortableRevision> {
    let fields = object(value, path, &REVISION_KEYS)?;
    let number = required(fields, path, "number")?;
    let number = number
        .as_u64()
        .ok_or_else(|| expected(&format!("{path}.number"), "a positive integer", number))?;
    let nodes = array(fields, path, "nodes")?
        .iter()
        .enumerate()
        .map(|(index, value)| {
            let path = format!("{path}.nodes[{index}]");
            parse_node(object(value, &path, &NODE_KEYS)?, &path)
        })
        .collect::<Result<_>>()?;
    let edges = array(fields, path, "edges")?
        .iter()
        .enumerate()
        .map(|(index, value)| {
            let path = format!("{path}.edges[{index}]");
            parse_edge(object(value, &path, &EDGE_KEYS)?, &path)
        })
        .collect::<Result<_>>()?;
    let conflicts = array(fields, path, "conflicts")?
        .iter()
        .enumerate()
        .map(|(index, value)| parse_conflict(value, &format!("{path}.conflicts[{index}]"), number))
        .collect::<Result<_>>()?;
    Ok(PortableRevision {
        revision: Revision {
            number,
            observed_at: time(fields, path, "observedAt")?,
        },
        nodes,
        edges,
        conflicts,
    })
}

fn parse_node(fields: &Fields, path: &str) -> Result<Node> {
    let kind = named(
        fields,
        path,
        "kind",
        "a node kind",
        NodeKind::parse,
        NodeKind::ALL.map(NodeKind::as_str),
    )?;
    Ok(Node {
        id: node_id(fields, path, "id")?,
        kind,
        status: status(fields, path)?,
        confidence: confidence(fields, path)?,
        properties: required(fields, path, "properties")?.clone(),
        decision: None,
    })
}

fn parse_edge(fields: &Fields, path: &str) -> Result<Edge> {
    let kind = named(
        fields,
        path,
        "kind",
        "an edge kind",
        EdgeKind::parse,
        EdgeKind::ALL.map(EdgeKind::as_str),
    )?;
    let from = node_id(fields, path, "from")?;
    let to = node_id(fields, path, "to")?;
    let edge = Edge::new(kind, from, to, status(fields, path)?);
    let id = string(fields, path, "id")?;
    if edge.id.as_str() != id {
        return Err(Error::config(
            format!("{path}.id"),
            format!(
                "the edge identifier is not {}, the one of its kind and nodes",
                edge.id
            ),
        ));
    }
    Ok(Edge {
        confidence: confidence(fields, path)?,
        properties: required(fields, path, "properties")?.clone(),
        ..edge
    })
}

fn parse_item(value: &Value, path: &str) -> Result<IngestItem> {
    let fields = object(value, path, &ITEM_EDGE_KEYS)?;
    let element = required(fields, path, "element")?;
    match element.as_str() {
        Some("node") => {
            let fields = object(value, path, &ITEM_NODE_KEYS)?;
            parse_node(fields, path).map(IngestItem::Node)
        }
        Some("edge") => parse_edge(fields, path).map(IngestItem::Edge),
        _ => Err(expected(
            &format!("{path}.element"),
            "\"node\" or \"edge\"",
            element,
        )),
    }
}

fn parse_conflict(value: &Value, path: &str, revision: u64) -> Result<Conflict> {
    let fields = object(value, path, &CONFLICT_KEYS)?;
    let reason = string(fields, path, "reason")?;
    let overlap = required(fields, path, "overlap")?;
    let reason = match (reason.as_str(), overlap) {
        ("endpoint-missing", Value::Null) => ConflictReason::EndpointMissing,
        ("endpoint-missing", other) => {
            return Err(expected(&format!("{path}.overlap"), "null", other));
        }
        ("overlap-below-floor", other) => ConflictReason::OverlapBelowFloor {
            overlap: other
                .as_f64()
                .ok_or_else(|| expected(&format!("{path}.overlap"), "a number", other))?,
        },
        (other, _) => {
            return Err(Error::config(
                format!("{path}.reason"),
                format!(
                    "expected \"endpoint-missing\" or \"overlap-below-floor\", found \"{other}\""
                ),
            ));
        }
    };
    Ok(Conflict {
        relationship: node_id(fields, path, "relationship")?,
        key: string(fields, path, "key")?,
        reason,
        revision,
    })
}

fn parse_decision(value: &Value, path: &str) -> Result<PortableDecision> {
    let fields = object(value, path, &DECISION_KEYS)?;
    let relationship = node_id(fields, path, "relationship")?;
    let verdict = named(
        fields,
        path,
        "verdict",
        "a verdict",
        |name| {
            [Verdict::Accepted, Verdict::Rejected]
                .into_iter()
                .find(|verdict| verdict.as_str() == name)
        },
        [Verdict::Accepted.as_str(), Verdict::Rejected.as_str()],
    )?;
    let facts = match required(fields, path, "facts")? {
        Value::Null => None,
        value => Some(parse_facts(value, &format!("{path}.facts"))?),
    };
    let node_path = format!("{path}.node");
    let node_fields = object(
        required(fields, path, "node")?,
        &node_path,
        &DECIDED_NODE_KEYS,
    )?;
    let node = Node {
        kind: relationship.kind(),
        id: relationship.clone(),
        status: status(node_fields, &node_path)?,
        confidence: confidence(node_fields, &node_path)?,
        properties: required(node_fields, &node_path, "properties")?.clone(),
        decision: None,
    };
    Ok(PortableDecision {
        record: DecisionRecord {
            relationship,
            key: string(fields, path, "key")?,
            decision: Decision {
                verdict,
                recorded_by: string(fields, path, "recordedBy")?,
                decided_at: time(fields, path, "decidedAt")?,
                facts,
            },
        },
        node,
    })
}

fn parse_facts(value: &Value, path: &str) -> Result<DecisionFacts> {
    let fields = object(value, path, &FACTS_KEYS)?;
    let confidence = required(fields, path, "confidence")?;
    let confidence = confidence
        .as_u64()
        .and_then(|confidence| u32::try_from(confidence).ok())
        .ok_or_else(|| {
            expected(
                &format!("{path}.confidence"),
                "an integer from 0 to 100",
                confidence,
            )
        })?;
    let cardinality = named(
        fields,
        path,
        "cardinality",
        "a cardinality",
        parse_cardinality,
        ["many-to-one", "one-to-one"],
    )?;
    let signals_path = format!("{path}.signals");
    let signals = object(
        required(fields, path, "signals")?,
        &signals_path,
        &SIGNALS_KEYS,
    )?;
    let signal = |name: &str| number(signals, &signals_path, name);
    Ok(DecisionFacts {
        confidence,
        cardinality,
        signals: Signals {
            value_overlap: signal("valueOverlap")?,
            name_similarity: signal("nameSimilarity")?,
            type_match: signal("typeMatch")?,
            cardinality_shape: signal("cardinalityShape")?,
        },
    })
}

fn status(fields: &Fields, path: &str) -> Result<Status> {
    named(
        fields,
        path,
        "status",
        "a status",
        Status::parse,
        Status::ALL.map(Status::as_str),
    )
}

/// The value of the field `name` that `parse` reads, one of `names`.
fn named<T, const N: usize>(
    fields: &Fields,
    path: &str,
    name: &str,
    what: &str,
    parse: impl Fn(&str) -> Option<T>,
    names: [&str; N],
) -> Result<T> {
    let value = required(fields, path, name)?;
    value.as_str().and_then(parse).ok_or_else(|| {
        let names = names
            .iter()
            .map(|name| format!("\"{name}\""))
            .collect::<Vec<_>>()
            .join(", ");
        expected(
            &format!("{path}.{name}"),
            &format!("{what}, one of {names}"),
            value,
        )
    })
}

fn node_id(fields: &Fields, path: &str, name: &str) -> Result<NodeId> {
    let value = required(fields, path, name)?;
    value.as_str().and_then(NodeId::parse).ok_or_else(|| {
        expected(
            &format!("{path}.{name}"),
            "a node identifier, a node kind, a colon and its name",
            value,
        )
    })
}

fn confidence(fields: &Fields, path: &str) -> Result<Option<f64>> {
    match required(fields, path, "confidence")? {
        Value::Null => Ok(None),
        value => value
            .as_f64()
            .map(Some)
            .ok_or_else(|| expected(&format!("{path}.confidence"), "a number or null", value)),
    }
}

/// A time: a non-negative integer of Unix milliseconds that a graph file can
/// hold.
fn time(fields: &Fields, path: &str, name: &str) -> Result<SystemTime> {
    let value = required(fields, path, name)?;
    value
        .as_u64()
        .filter(|millis| i64::try_from(*millis).is_ok())
        .map(|millis| UNIX_EPOCH + Duration::from_millis(millis))
        .ok_or_else(|| {
            expected(
                &format!("{path}.{name}"),
                "a non-negative integer of Unix milliseconds",
                value,
            )
        })
}

/// The fields of the object `value` at `path`, which may hold only `allowed`
/// keys.
fn object<'a>(value: &'a Value, path: &str, allowed: &[&str]) -> Result<&'a Fields> {
    let Value::Object(fields) = value else {
        return Err(expected(path, "an object", value));
    };
    if let Some(key) = fields.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(Error::config(
            format!("{path}.{key}"),
            format!(
                "unknown key \"{key}\"; expected only {}",
                allowed
                    .iter()
                    .map(|allowed| format!("\"{allowed}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }
    Ok(fields)
}

fn required<'a>(fields: &'a Fields, path: &str, name: &str) -> Result<&'a Value> {
    fields
        .get(name)
        .ok_or_else(|| Error::config(path, format!("missing required key \"{name}\"")))
}

fn array<'a>(fields: &'a Fields, path: &str, name: &str) -> Result<&'a [Value]> {
    let value = required(fields, path, name)?;
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| expected(&format!("{path}.{name}"), "an array", value))
}

fn string(fields: &Fields, path: &str, name: &str) -> Result<String> {
    let value = required(fields, path, name)?;
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| expected(&format!("{path}.{name}"), "a string", value))
}

fn number(fields: &Fields, path: &str, name: &str) -> Result<f64> {
    let value = required(fields, path, name)?;
    value
        .as_f64()
        .ok_or_else(|| expected(&format!("{path}.{name}"), "a number", value))
}

fn expected(path: &str, what: &str, found: &Value) -> Error {
    Error::config(path, format!("expected {what}, found {}", describe(found)))
}

fn describe(value: &Value) -> String {
    match value {
        Value::Array(_) => "an array".to_owned(),
        Value::Object(_) => "an object".to_owned(),
        scalar => scalar.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::ident::SchemaId;

    fn schema() -> SchemaId {
        SchemaId::new(SourceId::new("shop.db"), "main")
    }

    fn table_id(table: &str) -> String {
        NodeId::table(&schema().table(table)).as_str().to_owned()
    }

    fn column_id(table: &str, column: &str) -> String {
        NodeId::column(&schema().table(table).column(column))
            .as_str()
            .to_owned()
    }

    fn relationship_id() -> String {
        NodeId::relationship(
            &schema().table("orders").column("user_id"),
            &schema().table("users").column("id"),
        )
        .as_str()
        .to_owned()
    }

    fn edge_id(kind: EdgeKind, from: &str, to: &str) -> String {
        EdgeId::new(
            kind,
            &NodeId::parse(from).unwrap(),
            &NodeId::parse(to).unwrap(),
        )
        .as_str()
        .to_owned()
    }

    /// A valid document: two revisions, a conflict, an accepted decision with
    /// facts and a rejected one without, and a node and an edge item.
    fn document() -> Value {
        let source = NodeId::source(&SourceId::new("shop.db"))
            .as_str()
            .to_owned();
        let orders = table_id("orders");
        let user_id = column_id("orders", "user_id");
        let relationship = relationship_id();
        let term = NodeId::glossary_term(&SourceId::new("shop.db"), "Revenue")
            .as_str()
            .to_owned();
        let node = |id: &str, kind: &str, status: &str| {
            json!({"id": id, "kind": kind, "status": status, "confidence": null,
                   "properties": {"name": id}})
        };
        let edge = |kind: EdgeKind, from: &str, to: &str| {
            json!({"id": edge_id(kind, from, to), "kind": kind.as_str(), "from": from, "to": to,
                   "status": "declared", "confidence": null, "properties": {}})
        };
        json!({
            "format": "noetaxis-graph",
            "formatVersion": 1,
            "graphSchemaVersion": GRAPH_SCHEMA_VERSION,
            "source": "shop.db",
            "revisions": [
                {
                    "number": 1,
                    "observedAt": 1_000,
                    "nodes": [
                        node(&source, "source", "declared"),
                        node(&orders, "table", "observed"),
                        node(&user_id, "column", "observed"),
                        {"id": relationship, "kind": "relationship", "status": "inferred",
                         "confidence": 87.0, "properties": {"key": "orders.user_id->users.id"}}
                    ],
                    "edges": [
                        edge(EdgeKind::Contains, &source, &orders),
                        edge(EdgeKind::HasColumn, &orders, &user_id)
                    ],
                    "conflicts": []
                },
                {
                    "number": 2,
                    "observedAt": 2_000,
                    "nodes": [node(&source, "source", "declared")],
                    "edges": [],
                    "conflicts": [
                        {"relationship": relationship, "key": "orders.user_id->users.id",
                         "reason": "overlap-below-floor", "overlap": 0.25},
                        {"relationship": relationship, "key": "orders.user_id->users.id",
                         "reason": "endpoint-missing", "overlap": null}
                    ]
                }
            ],
            "decisions": [
                {
                    "key": "orders.user_id->users.id",
                    "relationship": relationship,
                    "verdict": "accepted",
                    "recordedBy": "cli",
                    "decidedAt": 1_500,
                    "facts": {
                        "confidence": 87,
                        "cardinality": "many-to-one",
                        "signals": {"valueOverlap": 1.0, "nameSimilarity": 0.8,
                                    "typeMatch": 1.0, "cardinalityShape": 1.0}
                    },
                    "node": {"status": "inferred", "confidence": 87.0,
                             "properties": {"key": "orders.user_id->users.id"}}
                },
                {
                    "key": "orders.user_id->users.id",
                    "relationship": relationship,
                    "verdict": "rejected",
                    "recordedBy": "import:verdicts.json",
                    "decidedAt": 1_600,
                    "facts": null,
                    "node": {"status": "inferred", "confidence": null,
                             "properties": {"key": "orders.user_id->users.id"}}
                }
            ],
            "items": [
                {"element": "node", "id": term, "kind": "glossary-term", "status": "generated",
                 "confidence": 0.75, "properties": {"term": "Revenue"}},
                {"element": "edge", "id": edge_id(EdgeKind::MapsTo, &term, &orders),
                 "kind": "maps-to", "from": term, "to": orders, "status": "generated",
                 "confidence": null, "properties": {}}
            ]
        })
    }

    fn refusal(document: &Value) -> (String, String) {
        match parse(&document.to_string()) {
            Err(Error::Config { field, message }) => (field, message),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    /// Asserts that `document` with `change` applied is refused at `path` with
    /// a message containing `reason`.
    fn assert_refused(change: impl FnOnce(&mut Value), path: &str, reason: &str) {
        let mut document = document();
        change(&mut document);
        let (field, message) = refusal(&document);
        assert_eq!(field, path, "{message}");
        assert!(message.contains(reason), "{field}: {message}");
    }

    #[test]
    fn a_valid_document_is_read_and_written_back_to_the_same_bytes() {
        let graph = parse(&document().to_string()).unwrap();
        assert_eq!(graph.source, Some(SourceId::new("shop.db")));
        assert_eq!(graph.revisions.len(), 2);
        assert_eq!(graph.revisions[1].conflicts[0].revision, 2);
        assert_eq!(
            graph.revisions[1].conflicts[0].reason,
            ConflictReason::OverlapBelowFloor { overlap: 0.25 }
        );
        assert_eq!(graph.decisions.len(), 2);
        assert_eq!(
            graph.decisions[0].record.decision.verdict,
            Verdict::Accepted
        );
        assert_eq!(
            graph.decisions[0]
                .record
                .decision
                .facts
                .map(|facts| facts.confidence),
            Some(87)
        );
        assert_eq!(graph.decisions[1].record.decision.facts, None);
        assert_eq!(graph.decisions[1].node.kind, NodeKind::Relationship);
        assert!(matches!(graph.items[0], IngestItem::Node(_)));
        assert!(matches!(graph.items[1], IngestItem::Edge(_)));

        let text = to_json(&graph).unwrap();
        assert!(
            text.starts_with(
                "{\n  \"format\": \"noetaxis-graph\",\n  \"formatVersion\": 1,\n  \
                 \"graphSchemaVersion\": 3,\n  \"source\": \"shop.db\",\n  \"revisions\": ["
            ),
            "{text}"
        );
        assert!(!text.ends_with('\n'));
        let again = parse(&text).unwrap();
        assert_eq!(again, graph);
        assert_eq!(to_json(&again).unwrap(), text);
        assert_eq!(
            serde_json::from_str::<Value>(&text).unwrap()["revisions"][0]["nodes"][3]["confidence"],
            json!(87.0)
        );
    }

    #[test]
    fn an_empty_graph_is_a_document_without_source_or_content() {
        let text = to_json(&PortableGraph::default()).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            value,
            json!({"format": "noetaxis-graph", "formatVersion": 1,
                   "graphSchemaVersion": GRAPH_SCHEMA_VERSION, "source": null,
                   "revisions": [], "decisions": [], "items": []})
        );
        assert_eq!(parse(&text).unwrap(), PortableGraph::default());
    }

    #[test]
    fn floats_survive_a_write_and_a_read() {
        // Shortest representations that a best-effort float parser can miss
        // by one unit in the last place, and a spread of bit patterns.
        let mut floats = vec![
            0.1 + 0.2,
            1.0 / 3.0,
            2.0 / 3.0,
            33.3,
            87.5,
            1e-300,
            5e-324,
            f64::MAX,
            f64::MIN_POSITIVE,
            -0.0,
            9_007_199_254_740_993.0,
            0.000_123_456_789_012_345_67,
        ];
        let mut state: u64 = 0x2545_f491_4f6c_dd1d;
        while floats.len() < 20_000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let float = f64::from_bits(state);
            if float.is_finite() {
                floats.push(float);
            }
            let scaled = (state >> 11) as f64 / (1_u64 << 53) as f64 * 100.0;
            floats.push(scaled);
        }
        let mut document = document();
        let nodes = document["revisions"][0]["nodes"].as_array_mut().unwrap();
        nodes[3]["properties"]["samples"] = json!(floats);
        let template = nodes[2].clone();
        for (index, float) in floats.iter().take(500).enumerate() {
            let mut node = template.clone();
            node["id"] = json!(column_id("orders", &format!("c{index}")));
            node["confidence"] = json!(float);
            nodes.push(node);
        }

        let graph = parse(&document.to_string()).unwrap();
        let text = to_json(&graph).unwrap();
        let again = parse(&text).unwrap();
        assert_eq!(to_json(&again).unwrap(), text);
        let samples = again.revisions[0].nodes[3].properties["samples"]
            .as_array()
            .unwrap();
        for (sample, float) in samples.iter().zip(&floats) {
            assert_eq!(sample.as_f64().map(f64::to_bits), Some(float.to_bits()));
        }
        for (node, float) in again.revisions[0].nodes[4..].iter().zip(&floats) {
            assert_eq!(node.confidence.map(f64::to_bits), Some(float.to_bits()));
        }
    }

    #[test]
    fn invalid_json_and_a_wrong_shape_are_refused_with_their_path() {
        assert!(matches!(
            parse("{\"format\": \"noetaxis-graph\""),
            Err(Error::Config { field, message }) if field == "$" && message.contains("invalid JSON")
        ));
        let (field, message) = refusal(&json!([1, 2]));
        assert_eq!(field, "$");
        assert!(message.contains("expected an object"), "{message}");

        assert_refused(
            |document| {
                document.as_object_mut().unwrap().remove("format");
            },
            "$",
            "missing required key \"format\"",
        );
        assert_refused(
            |document| document["revisions"] = json!({}),
            "$.revisions",
            "expected an array",
        );
        assert_refused(
            |document| document["extra"] = json!(1),
            "$.extra",
            "unknown key \"extra\"",
        );
        assert_refused(
            |document| document["source"] = json!(7),
            "$.source",
            "expected a string or null",
        );
        assert_refused(
            |document| {
                document["revisions"][0]["nodes"][1]
                    .as_object_mut()
                    .unwrap()
                    .remove("properties");
            },
            "$.revisions[0].nodes[1]",
            "missing required key \"properties\"",
        );
        assert_refused(
            |document| document["revisions"][0]["nodes"][1]["confidence"] = json!("high"),
            "$.revisions[0].nodes[1].confidence",
            "expected a number or null",
        );
        assert_refused(
            |document| document["revisions"][0]["nodes"][1]["id"] = json!("nothing:\"x\""),
            "$.revisions[0].nodes[1].id",
            "expected a node identifier",
        );
        assert_refused(
            |document| document["revisions"][0]["observedAt"] = json!(-1),
            "$.revisions[0].observedAt",
            "non-negative integer of Unix milliseconds",
        );
        assert_refused(
            |document| document["decisions"][0]["facts"]["confidence"] = json!(87.5),
            "$.decisions[0].facts.confidence",
            "an integer from 0 to 100",
        );
        assert_refused(
            |document| document["decisions"][0]["facts"]["signals"]["typeMatch"] = json!(null),
            "$.decisions[0].facts.signals.typeMatch",
            "expected a number",
        );
        assert_refused(
            |document| document["revisions"][1]["conflicts"][1]["overlap"] = json!(0.5),
            "$.revisions[1].conflicts[1].overlap",
            "expected null",
        );
        assert_refused(
            |document| document["revisions"][1]["conflicts"][0]["overlap"] = json!(null),
            "$.revisions[1].conflicts[0].overlap",
            "expected a number",
        );
        assert_refused(
            |document| document["items"][0]["from"] = json!("source:\"shop.db\""),
            "$.items[0].from",
            "unknown key \"from\"",
        );
        assert_refused(
            |document| document["items"][1]["element"] = json!("thing"),
            "$.items[1].element",
            "expected \"node\" or \"edge\"",
        );
    }

    #[test]
    fn an_unknown_format_or_version_is_refused_naming_found_and_supported() {
        assert_refused(
            |document| document["format"] = json!("other-graph"),
            "$.format",
            "unknown format \"other-graph\": this build reads only the format \"noetaxis-graph\"",
        );
        assert_refused(
            |document| document["formatVersion"] = json!(2),
            "$.formatVersion",
            "unsupported format version 2: this build supports format version 1 only",
        );
        assert_refused(
            |document| document["formatVersion"] = json!("1"),
            "$.formatVersion",
            "unsupported format version \"1\"",
        );
        assert_refused(
            |document| document["graphSchemaVersion"] = json!(2),
            "$.graphSchemaVersion",
            "unsupported graph schema version 2: this build supports graph schema version 3 only",
        );
        // The version is checked before the keys a later version may add.
        assert_refused(
            |document| {
                document["formatVersion"] = json!(2);
                document["snapshots"] = json!([]);
                document.as_object_mut().unwrap().remove("items");
            },
            "$.formatVersion",
            "unsupported format version 2",
        );
    }

    #[test]
    fn unknown_kinds_statuses_and_verdicts_are_refused() {
        assert_refused(
            |document| document["revisions"][0]["nodes"][1]["kind"] = json!("view"),
            "$.revisions[0].nodes[1].kind",
            "expected a node kind, one of \"source\"",
        );
        assert_refused(
            |document| document["revisions"][0]["edges"][0]["kind"] = json!("joins"),
            "$.revisions[0].edges[0].kind",
            "expected an edge kind",
        );
        assert_refused(
            |document| document["revisions"][0]["nodes"][1]["status"] = json!("accepted"),
            "$.revisions[0].nodes[1].status",
            "expected a status",
        );
        assert_refused(
            |document| document["decisions"][0]["verdict"] = json!("maybe"),
            "$.decisions[0].verdict",
            "expected a verdict, one of \"accepted\", \"rejected\"",
        );
        assert_refused(
            |document| document["decisions"][0]["facts"]["cardinality"] = json!("many-to-many"),
            "$.decisions[0].facts.cardinality",
            "expected a cardinality",
        );
        assert_refused(
            |document| document["revisions"][1]["conflicts"][0]["reason"] = json!("stale"),
            "$.revisions[1].conflicts[0].reason",
            "expected \"endpoint-missing\" or \"overlap-below-floor\"",
        );
    }

    #[test]
    fn status_approved_outside_the_decision_history_is_refused() {
        let reason = "status approved is produced only by a decision";
        assert_refused(
            |document| document["revisions"][0]["nodes"][3]["status"] = json!("approved"),
            "$.revisions[0].nodes[3].status",
            reason,
        );
        assert_refused(
            |document| document["revisions"][0]["edges"][1]["status"] = json!("approved"),
            "$.revisions[0].edges[1].status",
            reason,
        );
        assert_refused(
            |document| document["items"][0]["status"] = json!("approved"),
            "$.items[0].status",
            reason,
        );
        assert_refused(
            |document| document["items"][1]["status"] = json!("approved"),
            "$.items[1].status",
            reason,
        );
        assert_refused(
            |document| document["decisions"][1]["node"]["status"] = json!("approved"),
            "$.decisions[1].node.status",
            reason,
        );
    }

    #[test]
    fn revision_numbers_must_run_from_one_in_order() {
        assert_refused(
            |document| document["revisions"][0]["number"] = json!(0),
            "$.revisions[0].number",
            "expected revision number 1, found 0",
        );
        assert_refused(
            |document| document["revisions"][1]["number"] = json!(3),
            "$.revisions[1].number",
            "expected revision number 2, found 3",
        );
        assert_refused(
            |document| {
                let revisions = document["revisions"].as_array_mut().unwrap();
                revisions.swap(0, 1);
            },
            "$.revisions[0].number",
            "expected revision number 1, found 2",
        );
    }

    #[test]
    fn conflicts_and_decisions_must_name_a_relationship_of_a_graph_with_revisions() {
        assert_refused(
            |document| {
                document["revisions"][1]["conflicts"][0]["relationship"] =
                    json!(table_id("orders"));
            },
            "$.revisions[1].conflicts[0].relationship",
            "is a table node, not a relationship",
        );
        assert_refused(
            |document| document["decisions"][0]["relationship"] = json!(column_id("orders", "id")),
            "$.decisions[0].relationship",
            "is a column node, not a relationship",
        );
        assert_refused(
            |document| document["revisions"] = json!([]),
            "$.decisions[0]",
            "the document has no revision",
        );
    }

    #[test]
    fn inconsistent_identifiers_sources_and_items_are_refused() {
        assert_refused(
            |document| document["revisions"][0]["nodes"][1]["kind"] = json!("column"),
            "$.revisions[0].nodes[1].kind",
            "the node has kind column but its identifier names kind table",
        );
        assert_refused(
            |document| document["revisions"][0]["edges"][0]["kind"] = json!("has-column"),
            "$.revisions[0].edges[0].id",
            "the edge identifier is not has-column(",
        );
        assert_refused(
            |document| document["source"] = json!(null),
            "$.source",
            "a graph with revisions is bound to their source",
        );
        assert_refused(
            |document| {
                let items = document["items"].as_array_mut().unwrap();
                let first = items[0].clone();
                items.push(first);
            },
            "$.items[2].id",
            "appears twice",
        );
    }

    #[test]
    fn check_refuses_what_a_typed_graph_holds_wrongly() {
        let mut graph = parse(&document().to_string()).unwrap();
        graph.revisions[1].conflicts[0].revision = 1;
        assert!(matches!(
            check(&graph),
            Err(Error::Config { field, .. }) if field == "$.revisions[1].conflicts[0]"
        ));

        let mut graph = parse(&document().to_string()).unwrap();
        graph.decisions[0].node.id = NodeId::parse(&table_id("orders")).unwrap();
        assert!(matches!(
            check(&graph),
            Err(Error::Config { field, .. }) if field == "$.decisions[0].node"
        ));

        let mut graph = parse(&document().to_string()).unwrap();
        if let Some(facts) = &mut graph.decisions[0].record.decision.facts {
            facts.confidence = 101;
        }
        assert!(matches!(
            check(&graph),
            Err(Error::Config { field, .. }) if field == "$.decisions[0].facts.confidence"
        ));

        let mut graph = parse(&document().to_string()).unwrap();
        let decision = graph.decisions[0].record.decision.clone();
        graph.revisions[0].nodes[3].decision = Some(decision);
        assert!(matches!(
            check(&graph),
            Err(Error::Config { field, .. }) if field == "$.revisions[0].nodes[3]"
        ));
    }
}
