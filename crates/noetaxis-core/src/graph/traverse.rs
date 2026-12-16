//! Traversal: the part of a graph that is relevant to some business terms or
//! some tables, as one [`Subgraph`].
//!
//! # Selection
//!
//! - [`Selector::Tables`] names tables by their bare name; every table node of
//!   that name is selected, and a name that no table has selects nothing.
//! - [`Selector::Terms`] resolves each term with [`resolve_terms`] (at most
//!   five matches, as `noetaxis resolve` prints them) over the catalog
//!   [`build_term_catalog`] builds from the semantic model rebuilt from the
//!   graph, [`GraphView::semantic_model`], with the graph's glossary term
//!   nodes merged by [`merge_glossary`] at [`GLOSSARY_CONFIDENCE_FLOOR`]; the
//!   table of every match is selected.
//!
//! From the selected tables, the subgraph holds:
//!
//! - `tables`: the selected tables, and the table at the other end of every
//!   relationship below, when the graph holds it;
//! - `columns`: the columns of the selected tables;
//! - `relationships`: every relationship of the graph with an endpoint in a
//!   selected table, decided ones included, as [`GraphView`] shows them;
//! - `entities`: the entities of the model whose table is one of `tables`;
//! - `measures`: the measures of those entities.
//!
//! # Fields and order
//!
//! Every list is sorted in a total order, so the same graph and the same input
//! give the same subgraph:
//!
//! - [`SubgraphTable`] (`schema`, `name`, `status`), by schema, then name;
//! - [`SubgraphColumn`] (`schema`, `table`, `name`, `status`,
//!   `declared_type`), by schema, then table, then name;
//! - [`SubgraphRelationship`] (`key`, `from`, `to`, `status`, `decision`,
//!   `confidence`, `cardinality`, `stale`), by key, then node identifier;
//!   `from` and `to` are `table.column` with the bare table name, `decision`
//!   the latest verdict of a decided relationship, `confidence` from 0 to
//!   100, `confidence` and `cardinality` of a decided relationship those of
//!   its decision (`None` for a decision without facts), and `stale` whether
//!   the latest revision recorded a conflict for it;
//! - [`SubgraphEntity`] (`name`, `table`, `belongs_to`, `has_many`,
//!   `has_one`), by name, then table;
//! - [`SubgraphMeasure`] (`name`, `agg`, `column`, `grain`), by grain, then
//!   name.

use std::collections::{BTreeSet, HashSet};

use serde_json::Value;

use super::model::{GraphView, Node, NodeKind, Status, parse_cardinality};
use super::record::{optional_text, optional_texts, text};
use crate::error::{Error, Result};
use crate::intelligence::{
    Aggregation, Cardinality, GLOSSARY_CONFIDENCE_FLOOR, GlossaryEntry, GlossaryMapping,
    ResolveOptions, Verdict, build_term_catalog, merge_glossary, resolve_terms,
};

/// What a traversal starts from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selector {
    /// Business terms, each resolved against the graph's term catalog.
    Terms(Vec<String>),
    /// Bare table names.
    Tables(Vec<String>),
}

/// The part of a graph a [`Selector`] reaches; see the module documentation
/// for its fields and their order.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Subgraph {
    /// The selected tables and the tables at the other end of their
    /// relationships.
    pub tables: Vec<SubgraphTable>,
    /// The columns of the selected tables.
    pub columns: Vec<SubgraphColumn>,
    /// The relationships with an endpoint in a selected table.
    pub relationships: Vec<SubgraphRelationship>,
    /// The entities of `tables`.
    pub entities: Vec<SubgraphEntity>,
    /// The measures of those entities.
    pub measures: Vec<SubgraphMeasure>,
}

/// A table of a [`Subgraph`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubgraphTable {
    /// The schema name.
    pub schema: String,
    /// The bare table name.
    pub name: String,
    /// Observed when profiling measured it, declared otherwise.
    pub status: Status,
}

/// A column of a [`Subgraph`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubgraphColumn {
    /// The schema name.
    pub schema: String,
    /// The bare table name.
    pub table: String,
    /// The column name.
    pub name: String,
    /// Observed when profiling measured it, declared otherwise.
    pub status: Status,
    /// The declared type, verbatim.
    pub declared_type: Option<String>,
}

/// A relationship of a [`Subgraph`].
#[derive(Debug, Clone, PartialEq)]
pub struct SubgraphRelationship {
    /// The `relationshipKey`.
    pub key: String,
    /// The referencing column, `table.column`.
    pub from: String,
    /// The referenced key column, `table.column`.
    pub to: String,
    /// Declared, inferred, or approved once a user decided on it.
    pub status: Status,
    /// The latest verdict of a decided relationship.
    pub decision: Option<Verdict>,
    /// The confidence from 0 to 100; for a decided relationship, the one it
    /// had when decided, `None` when its decision has no facts.
    pub confidence: Option<f64>,
    /// The cardinality; for a decided relationship, the one it had when
    /// decided, `None` when its decision has no facts.
    pub cardinality: Option<Cardinality>,
    /// Whether the latest revision recorded a conflict for it.
    pub stale: bool,
}

/// An entity of a [`Subgraph`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubgraphEntity {
    /// The entity name.
    pub name: String,
    /// The bare table name.
    pub table: String,
    /// The entities it references.
    pub belongs_to: Vec<String>,
    /// The entities that reference it many-to-one.
    pub has_many: Vec<String>,
    /// The entities that reference it one-to-one.
    pub has_one: Vec<String>,
}

/// A measure of a [`Subgraph`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubgraphMeasure {
    /// The measure name.
    pub name: String,
    /// The aggregation.
    pub agg: Aggregation,
    /// The summed column, and `None` for a count.
    pub column: Option<String>,
    /// The table the measure is counted once per row of.
    pub grain: String,
}

/// A table by schema and bare name.
type TableKey = (String, String);

/// The subgraph of `view` that `selector` reaches; see the module
/// documentation.
///
/// A node without a property the recording writes is refused with
/// [`Error::GraphInput`].
pub fn traverse(view: &GraphView, selector: &Selector) -> Result<Subgraph> {
    let model = view.semantic_model()?;
    let names: BTreeSet<String> = match selector {
        Selector::Tables(names) => names.iter().cloned().collect(),
        Selector::Terms(terms) => {
            let glossary = view
                .nodes
                .iter()
                .filter(|node| node.kind == NodeKind::GlossaryTerm)
                .map(glossary_entry)
                .collect::<Result<Vec<_>>>()?;
            let merged = merge_glossary(&model, &glossary, GLOSSARY_CONFIDENCE_FLOOR).model;
            let catalog = build_term_catalog(&merged);
            terms
                .iter()
                .flat_map(|term| resolve_terms(&catalog, term, &ResolveOptions::default()))
                .map(|resolved| resolved.entry.target.table.clone())
                .collect()
        }
    };

    let table_nodes: Vec<(TableKey, &Node)> = view
        .nodes
        .iter()
        .filter(|node| node.kind == NodeKind::Table)
        .map(|node| Ok(((text(node, "schema")?, text(node, "name")?), node)))
        .collect::<Result<_>>()?;
    let selected: HashSet<TableKey> = table_nodes
        .iter()
        .filter(|((_, name), _)| names.contains(name))
        .map(|(key, _)| key.clone())
        .collect();

    let mut reached = selected.clone();
    let mut relationships = Vec::new();
    for node in view.relationships() {
        let from = endpoint(node, "from")?;
        let to = endpoint(node, "to")?;
        if !selected.contains(&from.0) && !selected.contains(&to.0) {
            continue;
        }
        relationships.push((
            node.id.clone(),
            SubgraphRelationship {
                key: node
                    .relationship_key()
                    .map(str::to_owned)
                    .ok_or_else(|| missing(node, "key"))?,
                from: format!("{}.{}", from.0.1, from.1),
                to: format!("{}.{}", to.0.1, to.1),
                status: node.status,
                decision: node.decision.as_ref().map(|decision| decision.verdict),
                confidence: node.confidence,
                cardinality: match &node.decision {
                    Some(decision) => decision.facts.map(|facts| facts.cardinality),
                    None => cardinality(node)?,
                },
                stale: view.is_stale(&node.id),
            },
        ));
        reached.insert(from.0);
        reached.insert(to.0);
    }
    relationships.sort_by(|(a_id, a), (b_id, b)| a.key.cmp(&b.key).then_with(|| a_id.cmp(b_id)));

    let mut tables: Vec<SubgraphTable> = table_nodes
        .iter()
        .filter(|(key, _)| reached.contains(key))
        .map(|((schema, name), node)| SubgraphTable {
            schema: schema.clone(),
            name: name.clone(),
            status: node.status,
        })
        .collect();
    tables.sort_by(|a, b| (&a.schema, &a.name).cmp(&(&b.schema, &b.name)));

    let mut columns = Vec::new();
    for node in view
        .nodes
        .iter()
        .filter(|node| node.kind == NodeKind::Column)
    {
        let key = (text(node, "schema")?, text(node, "table")?);
        if !selected.contains(&key) {
            continue;
        }
        columns.push(SubgraphColumn {
            schema: key.0,
            table: key.1,
            name: text(node, "name")?,
            status: node.status,
            declared_type: optional_text(node, "declaredType")?,
        });
    }
    columns.sort_by(|a, b| (&a.schema, &a.table, &a.name).cmp(&(&b.schema, &b.table, &b.name)));

    let table_names: HashSet<&str> = tables.iter().map(|table| table.name.as_str()).collect();
    let mut entities = Vec::new();
    let mut measures = Vec::new();
    for entity in model
        .entities
        .iter()
        .filter(|entity| table_names.contains(entity.table.as_str()))
    {
        entities.push(SubgraphEntity {
            name: entity.name.clone(),
            table: entity.table.clone(),
            belongs_to: entity.belongs_to.clone(),
            has_many: entity.has_many.clone(),
            has_one: entity.has_one.clone(),
        });
        measures.extend(entity.measures.iter().map(|measure| SubgraphMeasure {
            name: measure.name.clone(),
            agg: measure.agg,
            column: measure.column.clone(),
            grain: measure.grain.clone(),
        }));
    }
    entities.sort_by(|a, b| (&a.name, &a.table).cmp(&(&b.name, &b.table)));
    measures.sort_by(|a, b| (&a.grain, &a.name).cmp(&(&b.grain, &b.name)));

    Ok(Subgraph {
        tables,
        columns,
        relationships: relationships
            .into_iter()
            .map(|(_, relationship)| relationship)
            .collect(),
        entities,
        measures,
    })
}

/// The table and the column of the `side` endpoint of a relationship node.
fn endpoint(node: &Node, side: &str) -> Result<(TableKey, String)> {
    let value = node.properties.get(side);
    let part = |name: &str| {
        value
            .and_then(|value| value.get(name)?.as_str())
            .map(str::to_owned)
    };
    match (part("schema"), part("table"), part("column")) {
        (Some(schema), Some(table), Some(column)) => Ok(((schema, table), column)),
        _ => Err(missing(node, side)),
    }
}

/// The cardinality of a relationship node, `None` when it has none.
fn cardinality(node: &Node) -> Result<Option<Cardinality>> {
    match node.properties.get("cardinality") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_str()
            .and_then(parse_cardinality)
            .map(Some)
            .ok_or_else(|| missing(node, "cardinality")),
    }
}

/// The glossary entry of a glossary term node, as the store records it.
fn glossary_entry(node: &Node) -> Result<GlossaryEntry> {
    let maps_to = match node.properties.get("mapsTo") {
        None | Some(Value::Null) => None,
        Some(mapping) => {
            let table = mapping
                .get("table")
                .and_then(Value::as_str)
                .ok_or_else(|| missing(node, "mapsTo"))?;
            let column = match mapping.get("column") {
                None | Some(Value::Null) => None,
                Some(column) => Some(
                    column
                        .as_str()
                        .ok_or_else(|| missing(node, "mapsTo"))?
                        .to_owned(),
                ),
            };
            Some(GlossaryMapping {
                table: table.to_owned(),
                column,
            })
        }
    };
    let source = match node
        .properties
        .get("provenance")
        .and_then(|p| p.get("source"))
    {
        None | Some(Value::Null) => None,
        Some(source) => Some(
            source
                .as_str()
                .ok_or_else(|| missing(node, "provenance"))?
                .to_owned(),
        ),
    };
    Ok(GlossaryEntry {
        term: text(node, "term")?,
        definition: text(node, "definition")?,
        synonyms: optional_texts(node, "synonyms")?.unwrap_or_default(),
        maps_to,
        confidence: node.confidence.ok_or_else(|| missing(node, "confidence"))?,
        source,
    })
}

fn missing(node: &Node, property: &str) -> Error {
    Error::graph_input(
        node.id.as_str(),
        format!("the node has no valid {property}"),
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::graph::model::{Decision, DecisionFacts, Edge, EdgeKind, NodeId};
    use crate::ident::{SchemaId, SourceId};
    use crate::intelligence::Signals;

    fn table(schema: &SchemaId, name: &str) -> Node {
        Node::new(NodeId::table(&schema.table(name)), Status::Observed)
            .with_properties(json!({"schema": "main", "name": name, "profile": null}))
    }

    fn column(schema: &SchemaId, table: &str, name: &str) -> Node {
        Node::new(
            NodeId::column(&schema.table(table).column(name)),
            Status::Observed,
        )
        .with_properties(json!({
            "schema": "main",
            "table": table,
            "name": name,
            "declaredType": "BIGINT",
        }))
    }

    fn relationship(schema: &SchemaId, from: (&str, &str), to: (&str, &str)) -> Node {
        Node::new(
            NodeId::relationship(
                &schema.table(from.0).column(from.1),
                &schema.table(to.0).column(to.1),
            ),
            Status::Inferred,
        )
        .with_confidence(90.0)
        .with_properties(json!({
            "key": format!("{}.{}->{}.{}", from.0, from.1, to.0, to.1),
            "from": {"schema": "main", "table": from.0, "column": from.1},
            "to": {"schema": "main", "table": to.0, "column": to.1},
            "cardinality": "many-to-one",
        }))
    }

    fn entity(source: &SourceId, name: &str, table: &str) -> Node {
        Node::new(NodeId::entity(source, name), Status::Inferred).with_properties(json!({
            "name": name,
            "table": table,
            "description": null,
            "synonyms": [table],
            "dimensions": [],
            "measures": [format!("{table}_count")],
            "belongsTo": [],
            "hasMany": [],
            "hasOne": [],
        }))
    }

    fn measure(source: &SourceId, entity: &str, table: &str) -> Node {
        let name = format!("{table}_count");
        Node::new(NodeId::measure(source, entity, &name), Status::Inferred).with_properties(json!({
            "entity": entity,
            "name": name,
            "agg": "count",
            "column": null,
            "grain": table,
            "description": null,
            "synonyms": null,
        }))
    }

    /// Three tables in a chain, `c` to `b` to `a`, each with an entity and
    /// its count, and a glossary term naming `c` as "widgets".
    fn view() -> GraphView {
        let source = SourceId::new("shop");
        let schema = SchemaId::new(source.clone(), "main");
        let mut nodes = Vec::new();
        let mut edges = Vec::new();
        for (name, entity_name) in [("a", "A"), ("b", "B"), ("c", "C")] {
            nodes.push(table(&schema, name));
            nodes.push(column(&schema, name, "id"));
            let entity_node = entity(&source, entity_name, name);
            let measure_node = measure(&source, entity_name, name);
            edges.push(Edge::new(
                EdgeKind::HasMeasure,
                entity_node.id.clone(),
                measure_node.id.clone(),
                Status::Inferred,
            ));
            nodes.push(entity_node);
            nodes.push(measure_node);
        }
        nodes.push(relationship(&schema, ("c", "id"), ("b", "id")));
        nodes.push(relationship(&schema, ("b", "id"), ("a", "id")));
        nodes.push(
            Node::new(NodeId::glossary_term(&source, "Widgets"), Status::Generated)
                .with_confidence(0.9)
                .with_properties(json!({
                    "term": "Widgets",
                    "definition": "Things we make",
                    "synonyms": ["gadgets"],
                    "mapsTo": {"table": "c", "column": null},
                    "provenance": {"source": "llm"},
                })),
        );
        GraphView {
            nodes,
            edges,
            ..GraphView::default()
        }
    }

    fn names(subgraph: &Subgraph) -> Vec<&str> {
        subgraph
            .tables
            .iter()
            .map(|table| table.name.as_str())
            .collect()
    }

    #[test]
    fn a_table_reaches_its_neighbours_and_no_further() {
        let subgraph = traverse(&view(), &Selector::Tables(vec!["a".into()])).unwrap();
        assert_eq!(names(&subgraph), ["a", "b"]);
        assert_eq!(subgraph.columns.len(), 1);
        assert_eq!(subgraph.columns[0].table, "a");
        assert_eq!(subgraph.relationships.len(), 1);
        assert_eq!(subgraph.relationships[0].key, "b.id->a.id");
        assert_eq!(subgraph.relationships[0].from, "b.id");
        assert_eq!(
            subgraph.relationships[0].cardinality,
            Some(Cardinality::ManyToOne)
        );
        assert!(!subgraph.relationships[0].stale);
        let entities: Vec<&str> = subgraph.entities.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(entities, ["A", "B"]);
        let measures: Vec<&str> = subgraph.measures.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(measures, ["a_count", "b_count"]);

        let none = traverse(&view(), &Selector::Tables(vec!["nothing".into()])).unwrap();
        assert_eq!(none, Subgraph::default());
    }

    #[test]
    fn a_term_reaches_tables_through_the_recorded_glossary() {
        let subgraph = traverse(&view(), &Selector::Terms(vec!["gadgets".into()])).unwrap();
        assert_eq!(names(&subgraph), ["b", "c"]);
        assert_eq!(subgraph.relationships[0].key, "c.id->b.id");
    }

    #[test]
    fn the_same_input_gives_the_same_subgraph_in_any_node_order() {
        let selector = Selector::Tables(vec!["b".into()]);
        let mut reversed = view();
        reversed.nodes.reverse();
        let forward = traverse(&view(), &selector).unwrap();
        let backward = traverse(&reversed, &selector).unwrap();
        assert_eq!(names(&forward), ["a", "b", "c"]);
        let keys: Vec<&str> = forward
            .relationships
            .iter()
            .map(|relationship| relationship.key.as_str())
            .collect();
        assert_eq!(keys, ["b.id->a.id", "c.id->b.id"]);
        assert_eq!(forward, backward);
    }

    #[test]
    fn a_decided_relationship_shows_the_facts_of_its_decision_or_none() {
        let signals = Signals {
            value_overlap: 1.0,
            name_similarity: 1.0,
            type_match: 1.0,
            cardinality_shape: 1.0,
        };
        let decide = |node: &mut Node, verdict, facts: Option<DecisionFacts>| {
            node.status = Status::Approved;
            node.confidence = facts.map(|facts| f64::from(facts.confidence));
            node.decision = Some(Decision {
                verdict,
                recorded_by: "cli".into(),
                decided_at: std::time::UNIX_EPOCH,
                facts,
            });
        };
        let mut graph = view();
        for node in &mut graph.nodes {
            match node.relationship_key() {
                Some("c.id->b.id") => decide(
                    node,
                    Verdict::Accepted,
                    Some(DecisionFacts {
                        confidence: 75,
                        cardinality: Cardinality::OneToOne,
                        signals,
                    }),
                ),
                Some("b.id->a.id") => decide(node, Verdict::Rejected, None),
                _ => {}
            }
        }
        let subgraph = traverse(&graph, &Selector::Tables(vec!["b".into()])).unwrap();
        let facts: Vec<_> = subgraph
            .relationships
            .iter()
            .map(|relationship| {
                (
                    relationship.key.as_str(),
                    relationship.status,
                    relationship.decision,
                    relationship.confidence,
                    relationship.cardinality,
                )
            })
            .collect();
        assert_eq!(
            facts,
            [
                (
                    "b.id->a.id",
                    Status::Approved,
                    Some(Verdict::Rejected),
                    None,
                    None
                ),
                (
                    "c.id->b.id",
                    Status::Approved,
                    Some(Verdict::Accepted),
                    Some(75.0),
                    Some(Cardinality::OneToOne)
                ),
            ]
        );
    }
}
