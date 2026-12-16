//! The JSON output of `noetaxis graph show`, `graph accept` and
//! `graph reject`, read from a graph file.
//!
//! `graph show` writes one JSON document, followed by one newline, with keys in
//! this order:
//!
//! ```text
//! {"schemaVersion":..,"source":..,"revision":..,"observedAt":..,"relationships":[{"key":..,"from":{"table":..,"column":..},"to":{"table":..,"column":..},"status":..,"decision":..,"decidedBy":..,"decidedAt":..,"confidence":..,"cardinality":..,"kind":..,"stale":..,"conflicts":[{"reason":..,"revision":..}]}],"entities":[{"name":..,"table":..,"status":..,"confidence":..,"belongsTo":[..],"hasMany":[..],"hasOne":[..]}]}
//! ```
//!
//! Keys appear in exactly that order, because every object is a struct whose
//! fields serde writes in declaration order.
//! `source` is the source the graph is bound to, and `revision` and
//! `observedAt` (Unix milliseconds) those of its latest revision; all three
//! are `null` before the first recording run.
//!
//! The relationships are those of the latest revision, with every relationship
//! a user decided on, including one the latest revision no longer holds,
//! ordered by confidence descending, then by key ascending.
//! `status` is `declared`, `inferred` or `approved`; `decision` (`accepted` or
//! `rejected`), `decidedBy` and `decidedAt` (Unix milliseconds) are `null`
//! unless it is approved, and an approved relationship shows the confidence,
//! cardinality and kind it had when decided.
//! `stale` is true when the latest revision recorded a conflict for it, and
//! `conflicts` lists every conflict recorded for it, by revision, with its
//! reason, `endpoint-missing` or `overlap-below-floor`.
//!
//! The entities are those of the semantic model the latest revision recorded,
//! in model order, with their status, their confidence, `null` since the model
//! scores none, and their associations as the decisions shaped them.
//! The same graph state always prints the same bytes.
//!
//! `graph accept` and `graph reject` write one JSON line,
//! `{"key":..,"status":"approved","decision":..}`.

use std::cmp::Reverse;
use std::io::{self, Write};

use noetaxis_core::graph::store::GraphStore;
use noetaxis_core::graph::{Conflict, DecisionRecord, Node, NodeKind};
use noetaxis_core::{Error, Result};
use serde::Serialize;
use serde_json::Value;

use crate::Failure;
use crate::intelligence::{unix_millis, write_document};

/// Writes the show document of the graph of `store` to `out`, followed by a
/// newline.
///
/// The document is built in full before anything is written, so a node the
/// graph holds in an unexpected form fails with nothing written.
pub fn write_show(out: &mut impl Write, store: &GraphStore) -> std::result::Result<(), Failure> {
    let view = store.view()?;
    let history = store.conflicts()?;
    let mut relationships = view
        .relationships()
        .map(|node| relationship_json(node, view.is_stale(&node.id), &history))
        .collect::<Result<Vec<_>>>()?;
    relationships
        .sort_by(|a, b| (Reverse(a.confidence), a.key).cmp(&(Reverse(b.confidence), b.key)));
    let entities = view
        .nodes
        .iter()
        .filter(|node| node.kind == NodeKind::Entity)
        .map(entity_json)
        .collect::<Result<Vec<_>>>()?;
    let document = ShowDocument {
        schema_version: store.schema_version()?,
        source: store.source()?.map(|source| source.as_str().to_owned()),
        revision: view.revision.map(|revision| revision.number),
        observed_at: view
            .revision
            .map(|revision| unix_millis(revision.observed_at)),
        relationships,
        entities,
    };
    write_document(out, &document)?;
    Ok(())
}

/// Writes the line of the decision `record` to `out`, followed by a newline.
pub fn write_decision(out: &mut impl Write, record: &DecisionRecord) -> io::Result<()> {
    write_document(
        out,
        &DecisionJson {
            key: &record.key,
            status: "approved",
            decision: record.decision.verdict.as_str(),
        },
    )
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ShowDocument<'a> {
    schema_version: u32,
    source: Option<String>,
    revision: Option<u64>,
    observed_at: Option<i64>,
    relationships: Vec<RelationshipJson<'a>>,
    entities: Vec<EntityJson<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RelationshipJson<'a> {
    key: &'a str,
    from: EndpointJson<'a>,
    to: EndpointJson<'a>,
    status: &'static str,
    decision: Option<&'static str>,
    decided_by: Option<&'a str>,
    decided_at: Option<i64>,
    confidence: u32,
    cardinality: &'static str,
    kind: &'a str,
    stale: bool,
    conflicts: Vec<ConflictJson>,
}

#[derive(Serialize)]
struct EndpointJson<'a> {
    table: &'a str,
    column: &'a str,
}

#[derive(Serialize)]
struct ConflictJson {
    reason: &'static str,
    revision: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EntityJson<'a> {
    name: &'a str,
    table: &'a str,
    status: &'static str,
    confidence: Option<f64>,
    belongs_to: Vec<&'a str>,
    has_many: Vec<&'a str>,
    has_one: Vec<&'a str>,
}

#[derive(Serialize)]
struct DecisionJson<'a> {
    key: &'a str,
    status: &'static str,
    decision: &'static str,
}

/// The show form of the relationship `node`, with its conflicts among
/// `history`.
fn relationship_json<'a>(
    node: &'a Node,
    stale: bool,
    history: &[Conflict],
) -> Result<RelationshipJson<'a>> {
    let facts = node.relationship_facts().ok_or_else(|| {
        malformed(
            node,
            "the relationship has no key, confidence, cardinality or signals",
        )
    })?;
    let decision = node.decision.as_ref();
    Ok(RelationshipJson {
        key: text(node, &node.properties, "key")?,
        from: endpoint(node, "from")?,
        to: endpoint(node, "to")?,
        status: node.status.as_str(),
        decision: decision.map(|decision| decision.verdict.as_str()),
        decided_by: decision.map(|decision| decision.recorded_by.as_str()),
        decided_at: decision.map(|decision| unix_millis(decision.decided_at)),
        confidence: facts.confidence,
        cardinality: facts.cardinality.as_str(),
        kind: text(node, &node.properties, "kind")?,
        stale,
        conflicts: history
            .iter()
            .filter(|conflict| conflict.relationship == node.id)
            .map(|conflict| ConflictJson {
                reason: conflict.reason.as_str(),
                revision: conflict.revision,
            })
            .collect(),
    })
}

/// The `side` endpoint, `from` or `to`, of the relationship `node`.
fn endpoint<'a>(node: &'a Node, side: &str) -> Result<EndpointJson<'a>> {
    let value = node
        .properties
        .get(side)
        .ok_or_else(|| malformed(node, format!("the relationship has no {side} endpoint")))?;
    Ok(EndpointJson {
        table: text(node, value, "table")?,
        column: text(node, value, "column")?,
    })
}

/// The show form of the entity `node`.
fn entity_json(node: &Node) -> Result<EntityJson<'_>> {
    Ok(EntityJson {
        name: text(node, &node.properties, "name")?,
        table: text(node, &node.properties, "table")?,
        status: node.status.as_str(),
        confidence: node.confidence,
        belongs_to: texts(node, "belongsTo")?,
        has_many: texts(node, "hasMany")?,
        has_one: texts(node, "hasOne")?,
    })
}

/// The text `name` of `object`, a property or part of a property of `node`.
fn text<'a>(node: &Node, object: &'a Value, name: &str) -> Result<&'a str> {
    object
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| malformed(node, format!("the node has no text {name}")))
}

/// The array of texts `name` of the properties of `node`.
fn texts<'a>(node: &'a Node, name: &str) -> Result<Vec<&'a str>> {
    node.properties
        .get(name)
        .and_then(Value::as_array)
        .and_then(|items| items.iter().map(Value::as_str).collect::<Option<Vec<_>>>())
        .ok_or_else(|| malformed(node, format!("the node has no list of texts {name}")))
}

fn malformed(node: &Node, message: impl Into<String>) -> Error {
    Error::graph_input(node.id.as_str(), message)
}
