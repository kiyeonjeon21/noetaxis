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
//! `confidence` and `cardinality` are `null` for an approved relationship
//! whose decision holds no facts, a relationship known only by its key; such
//! a relationship sorts after every scored one, then by key.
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
    sort_relationships(&mut relationships);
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
    confidence: Option<u32>,
    cardinality: Option<&'static str>,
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

/// Orders `relationships` by confidence descending, those without one last,
/// then by key ascending.
fn sort_relationships(relationships: &mut [RelationshipJson<'_>]) {
    relationships
        .sort_by(|a, b| (Reverse(a.confidence), a.key).cmp(&(Reverse(b.confidence), b.key)));
}

/// The show form of the relationship `node`, with its conflicts among
/// `history`.
///
/// A decided relationship shows the confidence and cardinality of its
/// decision, none for a decision without facts; any other relationship must
/// have both.
fn relationship_json<'a>(
    node: &'a Node,
    stale: bool,
    history: &[Conflict],
) -> Result<RelationshipJson<'a>> {
    let decision = node.decision.as_ref();
    let (confidence, cardinality) = match decision {
        Some(decision) => decision
            .facts
            .map(|facts| (facts.confidence, facts.cardinality))
            .unzip(),
        None => {
            let facts = node.relationship_facts().ok_or_else(|| {
                malformed(
                    node,
                    "the relationship has no key, confidence, cardinality or signals",
                )
            })?;
            (Some(facts.confidence), Some(facts.cardinality))
        }
    };
    Ok(RelationshipJson {
        key: text(node, &node.properties, "key")?,
        from: endpoint(node, "from")?,
        to: endpoint(node, "to")?,
        status: node.status.as_str(),
        decision: decision.map(|decision| decision.verdict.as_str()),
        decided_by: decision.map(|decision| decision.recorded_by.as_str()),
        decided_at: decision.map(|decision| unix_millis(decision.decided_at)),
        confidence,
        cardinality: cardinality.map(|cardinality| cardinality.as_str()),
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

#[cfg(test)]
mod tests {
    use std::time::UNIX_EPOCH;

    use noetaxis_core::graph::{Decision, DecisionFacts, NodeId, Status};
    use noetaxis_core::intelligence::{Cardinality, Signals, Verdict};
    use noetaxis_core::{SchemaId, SourceId};
    use serde_json::json;

    use super::*;

    /// An inferred relationship node from `from` to `to`, each
    /// `(table, column)`, with `confidence`, or without facts when it is
    /// `None`.
    fn relationship(from: (&str, &str), to: (&str, &str), confidence: Option<u32>) -> Node {
        let schema = SchemaId::new(SourceId::new("shop.db"), "main");
        let mut properties = json!({
            "key": format!("{}.{}->{}.{}", from.0, from.1, to.0, to.1),
            "from": {"schema": "main", "table": from.0, "column": from.1},
            "to": {"schema": "main", "table": to.0, "column": to.1},
            "kind": "inferred",
        });
        let mut node = Node::new(
            NodeId::relationship(
                &schema.table(from.0).column(from.1),
                &schema.table(to.0).column(to.1),
            ),
            Status::Inferred,
        );
        if let Some(confidence) = confidence {
            properties["cardinality"] = json!("many-to-one");
            properties["signals"] = json!({
                "valueOverlap": 1.0,
                "nameSimilarity": 1.0,
                "typeMatch": 1.0,
                "cardinalityShape": 1.0,
            });
            node = node.with_confidence(f64::from(confidence));
        }
        node.with_properties(properties)
    }

    /// `node` as the latest state shows it once decided with `facts`.
    fn decided(node: Node, verdict: Verdict, facts: Option<DecisionFacts>) -> Node {
        Node {
            status: Status::Approved,
            confidence: facts.map(|facts| f64::from(facts.confidence)),
            decision: Some(Decision {
                verdict,
                recorded_by: "import:verdicts.json".into(),
                decided_at: UNIX_EPOCH,
                facts,
            }),
            ..node
        }
    }

    #[test]
    fn a_decided_relationship_without_facts_has_null_confidence_and_sorts_last() {
        let facts = DecisionFacts {
            confidence: 40,
            cardinality: Cardinality::OneToOne,
            signals: Signals {
                value_overlap: 1.0,
                name_similarity: 1.0,
                type_match: 1.0,
                cardinality_shape: 1.0,
            },
        };
        let nodes = [
            decided(
                relationship(("b", "a_id"), ("a", "id"), None),
                Verdict::Rejected,
                None,
            ),
            relationship(("c", "b_id"), ("b", "id"), Some(10)),
            decided(
                relationship(("a", "x_id"), ("x", "id"), None),
                Verdict::Accepted,
                None,
            ),
            decided(
                relationship(("d", "a_id"), ("a", "id"), Some(90)),
                Verdict::Accepted,
                Some(facts),
            ),
        ];
        let mut relationships = nodes
            .iter()
            .map(|node| relationship_json(node, false, &[]))
            .collect::<Result<Vec<_>>>()
            .unwrap();
        sort_relationships(&mut relationships);
        let shown: Vec<Value> = relationships
            .iter()
            .map(|relationship| serde_json::to_value(relationship).unwrap())
            .map(|value| {
                json!([
                    value["key"],
                    value["status"],
                    value["decision"],
                    value["confidence"],
                    value["cardinality"],
                ])
            })
            .collect();
        assert_eq!(
            shown,
            [
                json!(["d.a_id->a.id", "approved", "accepted", 40, "one-to-one"]),
                json!(["c.b_id->b.id", "inferred", null, 10, "many-to-one"]),
                json!(["a.x_id->x.id", "approved", "accepted", null, null]),
                json!(["b.a_id->a.id", "approved", "rejected", null, null]),
            ]
        );
        // The keys keep their place and order, with null values.
        let text = serde_json::to_string(&relationships[2]).unwrap();
        assert!(
            text.contains(
                r#""decidedAt":0,"confidence":null,"cardinality":null,"kind":"inferred""#
            ),
            "{text}"
        );
    }

    #[test]
    fn an_undecided_relationship_without_facts_is_malformed() {
        let node = relationship(("b", "a_id"), ("a", "id"), None);
        assert!(relationship_json(&node, false, &[]).is_err());
    }
}
