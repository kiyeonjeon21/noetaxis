//! The Data Context Graph: what discovery found in a source, as typed nodes and
//! edges with an explicit status, recorded run after run as revisions, with
//! the user's decisions on relationships kept apart from them.
//!
//! The model is engine-free and always compiled; the SQLite persistence,
//! `store`, is compiled only with the off-by-default `graph-store` feature,
//! which is the only thing besides `sqlite` that pulls in `rusqlite`.
//!
//! # Nodes, edges and identifiers
//!
//! A [`Node`] has a [`NodeKind`]: `source`, `table`, `column`,
//! `relationship`, `entity`, `dimension`, `measure`, `glossary-term` or
//! `observation`.
//! An [`Edge`] has an [`EdgeKind`], such as `contains` (source to table),
//! `has-column` (table to column), `from-column` and `to-column`
//! (relationship to its two columns), `describes-table` (entity to table),
//! `has-dimension`, `has-measure`, `belongs-to`, `has-many`, `has-one`,
//! `maps-to` (glossary term to table or column) and `about` (observation to
//! table or column).
//! Both carry a [`Status`], an optional confidence and their facts as a JSON
//! object of properties.
//!
//! A [`NodeId`] is the kind's name, a colon and the
//! [`Display`](std::fmt::Display) of the [`ident`](crate::ident) types it is
//! built on, every part double-quoted, such as
//! `column:"shop.db"."main"."Orders"."customer_id"`.
//! It is therefore source-qualified, keeps every name verbatim, case
//! included, and is the same on every run over the same source.
//! A relationship's identifier joins its two columns with `->`; its
//! `relationshipKey`, `from_table.from_column->to_table.to_column` with bare
//! table names, is its `key` property, and [`Node::relationship`] writes the
//! property shape a relationship node has.
//! An [`EdgeId`] is `<kind>(<from>, <to>)`.
//!
//! # Statuses
//!
//! - `declared`: the source states it, such as a foreign key constraint, or a
//!   table or a column that profiling could not measure.
//! - `observed`: profiling measured it, such as a profiled table or column,
//!   which carries its statistics, or an observation.
//! - `inferred`: discovery or the semantic model derived it, such as an
//!   inferred relationship, an entity, a dimension or a measure.
//! - `generated`: a generator wrote it, such as a glossary term, whatever its
//!   `source` names (a language model included).
//! - `approved`: a user decided on it.
//!
//! Approved is produced only by a decision on a relationship: one private
//! function of the store writes it, reached only from `GraphStore::decide`,
//! a user's decision, from `GraphStore::import_datactx`, for the verdicts of
//! the verdicts.json of a `.datactx` folder a user imports, and from
//! `GraphStore::import_portable`, for the decision history of a portable
//! graph a user imports.
//! Every other write path, and every other part of an import, refuses an item
//! that claims status approved or carries a [`Decision`], with
//! [`Error::GraphInput`](crate::Error::GraphInput), or for a portable graph
//! [`Error::Config`](crate::Error::Config) naming its JSON path, before
//! anything is written; the graph file's tables also refuse status approved
//! anywhere but in the decisions table.
//! Both an accepted and a rejected relationship are approved: the status says
//! that a user decided, and the [`Decision`] says what.
//!
//! # Revisions, decisions and conflicts
//!
//! A graph file is bound to the [`SourceId`](crate::SourceId) of its first
//! recording run; a run over another source is refused, naming both.
//! Each recording run, a [`RunSnapshot`], appends exactly one [`Revision`],
//! numbered from 1, holding the full set of nodes and edges the run found, so
//! the content of every earlier revision stays readable, including an item a
//! later run no longer finds.
//!
//! A decision names a relationship by its `relationshipKey`, which is looked
//! up among the relationships of the latest revision and those already
//! decided; a key that names none, or more than one, is refused.
//! Decisions are appended beside the revisions, never rewritten, each with
//! its verdict, who recorded it, when, and its [`DecisionFacts`]: the
//! confidence, cardinality and signals the relationship had at that time.
//! The facts are all present or all absent; a decision on a relationship
//! known only by its key has none, and `GraphStore::decide` still refuses a
//! relationship without them.
//! A later decision on the same key is kept in the history and the latest one
//! counts.
//! A run never changes or removes a decided relationship: the latest state,
//! [`GraphView`], shows it as approved with its decision and the facts it had
//! when decided, whatever the run found, and keeps it when the latest
//! revision no longer holds it; a decided relationship without facts has no
//! confidence there.
//!
//! A run passes the contradictions it measured as
//! [`ConflictCandidate`]s; the store records, as a [`Conflict`] of the new
//! revision, an [`ConflictReason::EndpointMissing`] of any decided
//! relationship and an [`ConflictReason::OverlapBelowFloor`] of an accepted
//! one, and drops the rest.
//! A decided relationship is stale when the latest revision recorded a
//! conflict for it, see [`GraphView::is_stale`]; stale is a marker, not a
//! status, a later run without the conflict clears it, and the conflict stays
//! in the history of its revision.
//!
//! Items supplied from outside a run, and the glossary terms of a glossary,
//! are kept apart from the revisions, one current copy per identifier.
//!
//! # Storage
//!
//! The store keeps one SQLite file in WAL mode, at a path the caller always
//! gives; a path with a `.datactx` component, as written or once its parent
//! is resolved, is refused before anything is created, and no parent
//! directory is ever created.
//! The schema version, [`GRAPH_SCHEMA_VERSION`], is the file's
//! `PRAGMA user_version`; it is read before anything is written and before
//! the journal mode is set, so a file of a newer version is refused with the
//! version found and the highest supported and stays byte for byte
//! unchanged, and a file of an older version is migrated by the explicit,
//! numbered migration steps in order, inside one transaction that also sets
//! the new version.
//! Version 1 holds the source, the revisions and the decisions, version 2
//! adds the conflicts and the items kept outside the revisions, and version 3
//! rebuilds the decisions table, keeping every row, so that a decision's
//! confidence, cardinality and signals may be null, all three together.
//! A database that holds tables but no schema version is not a graph file and
//! is refused unchanged.
//! Every logical write, one recording run, one decision, one ingest, one
//! glossary or one import, of a `.datactx` folder or of a portable graph, is
//! one transaction, so a write that fails or is abandoned leaves the last
//! committed state.
//!
//! # Recording and traversal
//!
//! [`record`] turns one run of discovery over a source into a
//! [`RunSnapshot`], measures the conflicts of decided relationships, and
//! rebuilds the semantic model from a graph, [`GraphView::semantic_model`];
//! `GraphStore::record_discovery` runs it and records the snapshot in one
//! transaction.
//! [`traverse`](mod@traverse) returns the part of a graph relevant to some
//! terms or tables.
//!
//! # Importing a `.datactx` folder
//!
//! [`datactx`] parses the files the TypeScript oracle's `inspect` writes,
//! each from its JSON text, and [`datactx::build_import`] turns them into
//! one import for a source, every table in the schema `main`: a
//! [`RunSnapshot`] of schema.json (the source declared, tables and columns
//! observed with the oracle's profile facts), relationships.json and the
//! overrides of verdicts.json (relationships inferred) and
//! semantic-model.json (entities, dimensions and measures inferred), with the
//! identifiers, edge kinds and property shapes a recording run writes; the
//! verdicts of verdicts.json; and the entries of glossary.json.
//! Every imported node and edge carries `importedFrom`, the file it came from
//! and that file's `generatedAt`.
//! A file with invalid JSON, a wrong shape, a version field or, outside
//! verdicts.json, an item claiming a status, a decision or a verdict, and a
//! reference to what another file does not hold, are refused before anything
//! is written, naming the file and the JSON path at fault.
//!
//! `GraphStore::import_datactx` writes one import in one transaction: the
//! snapshot as a new revision, observed at schema.json's `generatedAt`; each
//! verdict as a decision recorded by `import:verdicts.json` at that time, on
//! the relationship of its key or, for a key no relationship of the graph
//! has, such as a rejected relationship `inspect` no longer lists, on a
//! relationship node built from the key, without facts; and each glossary
//! entry as a glossary term, generated.
//! Any failure leaves the graph as it was.
//!
//! # The portable form
//!
//! [`portable`] holds a whole graph as one versioned JSON document,
//! `docs/graph-export-format.md`: its format, `noetaxis-graph`, and format
//! version, [`portable::PORTABLE_FORMAT_VERSION`]; the graph schema version,
//! [`GRAPH_SCHEMA_VERSION`]; the bound source; every revision with its
//! number, time, nodes, edges and conflicts; the whole decision history, each
//! decision with its verdict, who recorded it, when, its facts or none, and
//! the relationship node as decided; and the items kept outside the
//! revisions, in stored order.
//! [`portable::to_json`] writes it from structs in declaration order, so the
//! same graph gives the same bytes, and [`portable::parse`] reads it,
//! refusing with [`Error::Config`](crate::Error::Config) and the JSON path at
//! fault invalid JSON, a wrong shape, an unknown format, format version or
//! graph schema version (naming the one found and the one supported), an
//! unknown kind or status, status approved on a node, an edge or an item,
//! revision numbers other than 1 to n in order, and a conflict or a decision
//! that names no revision or a node that is not a relationship.
//!
//! `GraphStore::export_portable` reads the whole graph from one snapshot of
//! the file.
//! `GraphStore::import_portable` refuses a graph file that holds a source, a
//! revision, a decision or an item, so a portable graph is never merged, and
//! writes the document in one transaction: the source, each revision with its
//! nodes, edges and conflicts as recorded, each decision in order through the
//! single approval function, and the items.
//! An export, an import into an empty graph file and a second export give the
//! same bytes.

pub mod datactx;
mod json_fields;
pub mod model;
pub mod portable;
pub mod record;
#[cfg(feature = "graph-store")]
pub mod store;
pub mod traverse;

pub use model::{
    Conflict, ConflictCandidate, ConflictReason, Decision, DecisionFacts, DecisionRecord, Edge,
    EdgeId, EdgeKind, GRAPH_SCHEMA_VERSION, GraphView, IngestItem, Node, NodeId, NodeKind,
    RelationshipFacts, Revision, RunSnapshot, Status,
};
pub use record::{DecidedRelationship, conflict_candidates, observe};
pub use traverse::{
    Selector, Subgraph, SubgraphColumn, SubgraphEntity, SubgraphMeasure, SubgraphRelationship,
    SubgraphTable, traverse,
};
