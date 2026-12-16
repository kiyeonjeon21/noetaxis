//! The SQLite persistence of the graph, compiled only with the `graph-store`
//! feature; the [`graph`](super) module documentation is the specification.
//!
//! The store opens its own read-write connection to its own file and shares
//! nothing with the read-only `sqlite` connector.
//! The file holds:
//!
//! - `meta`: one row, `source`, the source the graph is bound to;
//! - `revisions`, `nodes` and `edges`: one full snapshot per revision, keyed by
//!   revision number;
//! - `decisions`: the append-only decisions, each with the relationship node
//!   as it was when decided and its confidence, cardinality and signals, all
//!   three or none;
//! - `conflicts`: keyed by relationship and revision;
//! - `items`: the ingested items and glossary terms, outside the revisions,
//!   the imported glossary terms included.
//!
//! Only `decisions.status` may hold `approved`: a `CHECK` constraint on every
//! other status column refuses it, and triggers refuse an update or a delete
//! of a decision.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};
use serde_json::{Value, json};

use super::datactx::{
    DatactxImport, GLOSSARY, RECORDED_BY, imported_from, keyed_relationship, with_import,
};
use super::model::{
    Conflict, ConflictReason, Decision, DecisionFacts, DecisionRecord, Edge, EdgeId, EdgeKind,
    GRAPH_SCHEMA_VERSION, GraphView, IngestItem, Node, NodeId, NodeKind, Revision, RunSnapshot,
    Status, parse_cardinality, parse_signals, signals_json, unix_millis,
};
use super::portable::{self, PortableDecision, PortableGraph, PortableRevision};
use super::record::{DecidedRelationship, observe};
use crate::connector;
use crate::error::{Error, Result};
use crate::ident::SourceId;
use crate::intelligence::{GlossaryEntry, ProfileOptions, Verdict, VerdictsDocument};
use crate::metadata::TableMetadata;
use crate::stream::QueryOptions;

/// One numbered step of the graph file's schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Migration {
    /// The schema version the step brings the file to.
    pub version: u32,
    /// The statements of the step.
    pub sql: &'static str,
}

/// The migration steps, in order; the last one's version is
/// [`GRAPH_SCHEMA_VERSION`].
///
/// A file at version `n` is migrated by every step above `n`, in one
/// transaction that also sets `PRAGMA user_version`.
pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        sql: MIGRATION_1,
    },
    Migration {
        version: 2,
        sql: MIGRATION_2,
    },
    Migration {
        version: 3,
        sql: MIGRATION_3,
    },
];

/// Version 1: the bound source, the revisions with their snapshots, and the
/// append-only decisions.
const MIGRATION_1: &str = "
CREATE TABLE meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
) STRICT;
CREATE TABLE revisions (
    number INTEGER PRIMARY KEY,
    observed_at INTEGER NOT NULL
) STRICT;
CREATE TABLE nodes (
    revision INTEGER NOT NULL REFERENCES revisions (number),
    id TEXT NOT NULL,
    kind TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('declared', 'observed', 'inferred', 'generated')),
    confidence REAL,
    properties TEXT NOT NULL,
    PRIMARY KEY (revision, id)
) STRICT;
CREATE TABLE edges (
    revision INTEGER NOT NULL REFERENCES revisions (number),
    id TEXT NOT NULL,
    kind TEXT NOT NULL,
    from_node TEXT NOT NULL,
    to_node TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('declared', 'observed', 'inferred', 'generated')),
    confidence REAL,
    properties TEXT NOT NULL,
    PRIMARY KEY (revision, id)
) STRICT;
CREATE TABLE decisions (
    sequence INTEGER PRIMARY KEY,
    relationship TEXT NOT NULL,
    key TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status = 'approved'),
    verdict TEXT NOT NULL CHECK (verdict IN ('accepted', 'rejected')),
    recorded_by TEXT NOT NULL,
    decided_at INTEGER NOT NULL,
    confidence INTEGER NOT NULL,
    cardinality TEXT NOT NULL,
    signals TEXT NOT NULL,
    node_status TEXT NOT NULL CHECK (node_status IN ('declared', 'observed', 'inferred', 'generated')),
    node_confidence REAL,
    node_properties TEXT NOT NULL
) STRICT;
CREATE INDEX decisions_by_relationship ON decisions (relationship, sequence);
CREATE TRIGGER decisions_are_not_updated BEFORE UPDATE ON decisions
BEGIN
    SELECT RAISE(ABORT, 'decisions are append-only');
END;
CREATE TRIGGER decisions_are_not_deleted BEFORE DELETE ON decisions
BEGIN
    SELECT RAISE(ABORT, 'decisions are append-only');
END;
";

/// Version 2: the conflicts of each revision, and the items kept outside the
/// revisions.
const MIGRATION_2: &str = "
CREATE TABLE conflicts (
    relationship TEXT NOT NULL,
    revision INTEGER NOT NULL REFERENCES revisions (number),
    key TEXT NOT NULL,
    reason TEXT NOT NULL CHECK (reason IN ('endpoint-missing', 'overlap-below-floor')),
    overlap REAL,
    PRIMARY KEY (relationship, revision)
) STRICT;
CREATE TABLE items (
    id TEXT PRIMARY KEY,
    element TEXT NOT NULL CHECK (element IN ('node', 'edge')),
    kind TEXT NOT NULL,
    from_node TEXT,
    to_node TEXT,
    status TEXT NOT NULL CHECK (status IN ('declared', 'observed', 'inferred', 'generated')),
    confidence REAL,
    properties TEXT NOT NULL
) STRICT;
";

/// Version 3: the decisions table rebuilt so that a decision on a
/// relationship known only by its key holds no confidence, cardinality or
/// signals; the three are null together or not at all.
///
/// Every row is copied with its sequence, and the index and both append-only
/// triggers, dropped with the old table, are created again.
const MIGRATION_3: &str = "
CREATE TABLE decisions_v3 (
    sequence INTEGER PRIMARY KEY,
    relationship TEXT NOT NULL,
    key TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status = 'approved'),
    verdict TEXT NOT NULL CHECK (verdict IN ('accepted', 'rejected')),
    recorded_by TEXT NOT NULL,
    decided_at INTEGER NOT NULL,
    confidence INTEGER,
    cardinality TEXT,
    signals TEXT,
    node_status TEXT NOT NULL CHECK (node_status IN ('declared', 'observed', 'inferred', 'generated')),
    node_confidence REAL,
    node_properties TEXT NOT NULL,
    CHECK (
        (confidence IS NULL AND cardinality IS NULL AND signals IS NULL)
        OR (confidence IS NOT NULL AND cardinality IS NOT NULL AND signals IS NOT NULL)
    )
) STRICT;
INSERT INTO decisions_v3 (sequence, relationship, key, status, verdict, recorded_by, decided_at,
    confidence, cardinality, signals, node_status, node_confidence, node_properties)
SELECT sequence, relationship, key, status, verdict, recorded_by, decided_at,
    confidence, cardinality, signals, node_status, node_confidence, node_properties
FROM decisions ORDER BY sequence;
DROP TABLE decisions;
ALTER TABLE decisions_v3 RENAME TO decisions;
CREATE INDEX decisions_by_relationship ON decisions (relationship, sequence);
CREATE TRIGGER decisions_are_not_updated BEFORE UPDATE ON decisions
BEGIN
    SELECT RAISE(ABORT, 'decisions are append-only');
END;
CREATE TRIGGER decisions_are_not_deleted BEFORE DELETE ON decisions
BEGIN
    SELECT RAISE(ABORT, 'decisions are append-only');
END;
";

/// What [`GraphStore::record_run`] recorded.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordOutcome {
    /// The revision the run appended.
    pub revision: Revision,
    /// The conflicts of decided relationships the run found.
    pub conflicts: Vec<Conflict>,
}

/// What [`GraphStore::import_datactx`] recorded.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportOutcome {
    /// The revision the import appended.
    pub revision: Revision,
    /// The decisions of its verdicts, in key order.
    pub decisions: Vec<DecisionRecord>,
    /// The glossary terms it stored, in entry order.
    pub terms: Vec<NodeId>,
}

/// A graph file, open for reading and writing.
#[derive(Debug)]
pub struct GraphStore {
    path: PathBuf,
    connection: Connection,
}

/// A decision as stored: the record, the status it wrote and the
/// relationship node as it was when decided.
struct StoredDecision {
    record: DecisionRecord,
    status: Status,
    node: Node,
}

impl GraphStore {
    /// Opens the graph file at `path`, creating it when it does not exist,
    /// and migrates it to [`GRAPH_SCHEMA_VERSION`].
    ///
    /// A path inside a `.datactx` folder, a missing parent directory, a file
    /// of a newer schema version and a database that is not a graph file are
    /// refused, and nothing is created or changed.
    pub fn create_or_open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        refuse_datactx(path)?;
        Self::open(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
    }

    /// Opens the existing graph file at `path` and migrates it to
    /// [`GRAPH_SCHEMA_VERSION`]; a missing file is refused and nothing is
    /// created.
    pub fn open_existing(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        refuse_datactx(path)?;
        if !path.is_file() {
            return Err(store_error(path, "no graph file exists at this path"));
        }
        Self::open(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
    }

    fn open(path: &Path, flags: OpenFlags) -> Result<Self> {
        let connection = Connection::open_with_flags(path, flags)
            .map_err(|error| sql_error(path, "cannot open the graph file", error))?;
        // Nothing is written before the version is known to be supported.
        let found = read_version(&connection, path)?;
        if found > GRAPH_SCHEMA_VERSION {
            return Err(newer_version(path, found));
        }
        if found == 0 {
            let has_schema: bool = connection
                .query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema)", [], |row| {
                    row.get(0)
                })
                .map_err(|error| sql_error(path, "cannot read the schema", error))?;
            if has_schema {
                return Err(store_error(
                    path,
                    "the file is a database without a graph schema version, not a graph file",
                ));
            }
        }
        let mode: String = connection
            .pragma_update_and_check(None, "journal_mode", "wal", |row| row.get(0))
            .map_err(|error| sql_error(path, "cannot set WAL mode", error))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(store_error(
                path,
                format!("the journal mode stays {mode} instead of wal"),
            ));
        }
        connection
            .pragma_update(None, "foreign_keys", true)
            .map_err(|error| sql_error(path, "cannot enable foreign keys", error))?;
        let mut store = Self {
            path: path.to_path_buf(),
            connection,
        };
        if found < GRAPH_SCHEMA_VERSION {
            store.migrate()?;
        }
        Ok(store)
    }

    /// Applies every migration step above the file's version in one
    /// transaction that also sets the new version.
    fn migrate(&mut self) -> Result<()> {
        let path = &self.path;
        let transaction = begin(&mut self.connection, path)?;
        let current = read_version(&transaction, path)?;
        if current > GRAPH_SCHEMA_VERSION {
            return Err(newer_version(path, current));
        }
        for step in MIGRATIONS.iter().filter(|step| step.version > current) {
            transaction.execute_batch(step.sql).map_err(|error| {
                sql_error(
                    path,
                    format_args!("cannot migrate to version {}", step.version),
                    error,
                )
            })?;
        }
        transaction
            .pragma_update(None, "user_version", GRAPH_SCHEMA_VERSION)
            .map_err(|error| sql_error(path, "cannot set the schema version", error))?;
        commit(transaction, path)
    }

    /// The path the store was opened at.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The schema version of the file.
    pub fn schema_version(&self) -> Result<u32> {
        read_version(&self.connection, &self.path)
    }

    /// The source the graph is bound to, or `None` before its first
    /// recording run.
    pub fn source(&self) -> Result<Option<SourceId>> {
        read_source(&self.connection, &self.path)
    }

    /// Records one run of discovery as a new revision, in one transaction,
    /// and returns it with the conflicts of decided relationships it found.
    ///
    /// The first run binds the graph to its source; a run over another source
    /// is refused, naming both.
    /// A node or an edge with status approved, or a node carrying a decision,
    /// is refused before anything is written.
    /// Decisions are never touched.
    pub fn record_run(&mut self, snapshot: &RunSnapshot) -> Result<RecordOutcome> {
        refuse_promoted(snapshot)?;
        let path = &self.path;
        let transaction = begin(&mut self.connection, path)?;
        let outcome = record_in(&transaction, path, snapshot)?;
        commit(transaction, path)?;
        Ok(outcome)
    }

    /// Runs discovery on `tables` of `connection` with `options` and
    /// `profile_options`, observed at `observed_at`, and records it as a new
    /// revision, in one transaction that reads the graph's decisions, runs
    /// [`observe`] with them and records its snapshot as
    /// [`record_run`](Self::record_run) does; it returns the revision and the
    /// conflicts of decided relationships the run found, each with its
    /// `relationshipKey` and reason.
    ///
    /// Tables of a source other than the one the graph is bound to are
    /// refused, naming both, before any statement runs.
    /// Any failed statement ends the run with its error, and nothing is
    /// recorded.
    pub fn record_discovery<'a>(
        &mut self,
        connection: &mut (impl connector::Connection + ?Sized),
        tables: impl IntoIterator<Item = &'a TableMetadata>,
        options: &QueryOptions,
        profile_options: &ProfileOptions,
        observed_at: SystemTime,
    ) -> Result<RecordOutcome> {
        let tables: Vec<&TableMetadata> = tables.into_iter().collect();
        let path = &self.path;
        let transaction = begin(&mut self.connection, path)?;
        let bound = read_source(&transaction, path)?;
        let decided = match &bound {
            Some(bound) => {
                if let Some(table) = tables.first() {
                    refuse_other_source(bound, table.id.schema().source())?;
                }
                latest_decisions(&transaction, path)?
                    .iter()
                    .map(|stored| {
                        DecidedRelationship::from_node(
                            bound,
                            &stored.node,
                            stored.record.decision.verdict,
                        )
                    })
                    .collect::<Result<Vec<_>>>()?
            }
            None => Vec::new(),
        };
        let snapshot = observe(
            connection,
            tables,
            options,
            profile_options,
            &decided,
            observed_at,
        )?;
        refuse_promoted(&snapshot)?;
        let outcome = record_in(&transaction, path, &snapshot)?;
        commit(transaction, path)?;
        Ok(outcome)
    }

    /// Stores items supplied from outside a recording run, in one
    /// transaction, replacing a stored item with the same identifier.
    ///
    /// An item with status approved, or a node carrying an accepted or a
    /// rejected decision, is refused before anything is written.
    pub fn ingest(&mut self, items: &[IngestItem]) -> Result<()> {
        for item in items {
            match item {
                IngestItem::Node(node) => refuse_promoted_node(node)?,
                IngestItem::Edge(edge) => refuse_promoted_edge(edge)?,
            }
        }
        let path = &self.path;
        let transaction = begin(&mut self.connection, path)?;
        for item in items {
            match item {
                IngestItem::Node(node) => write_item_node(&transaction, path, node)?,
                IngestItem::Edge(edge) => write_item_edge(&transaction, path, edge)?,
            }
        }
        commit(transaction, path)
    }

    /// Stores the terms of a glossary, in one transaction, as glossary term
    /// nodes of the bound source with status generated and the entry's
    /// `source` as their provenance, whatever it names, and returns their
    /// identifiers in entry order.
    ///
    /// A term replaces the stored term of the same name; a graph not yet
    /// bound to a source is refused.
    pub fn record_glossary(
        &mut self,
        entries: &[GlossaryEntry],
        at: SystemTime,
    ) -> Result<Vec<NodeId>> {
        let recorded_at = unix_millis(at)?;
        let path = &self.path;
        let transaction = begin(&mut self.connection, path)?;
        let source = read_source(&transaction, path)?.ok_or_else(|| {
            Error::graph_input(
                "glossary",
                "a glossary is recorded only into a graph that holds a recorded source",
            )
        })?;
        let nodes: Vec<Node> = entries
            .iter()
            .map(|entry| glossary_node(&source, entry, recorded_at))
            .collect();
        for node in &nodes {
            refuse_promoted_node(node)?;
        }
        for node in &nodes {
            write_item_node(&transaction, path, node)?;
        }
        commit(transaction, path)?;
        Ok(nodes.into_iter().map(|node| node.id).collect())
    }

    /// Records a user's `verdict` on the relationship whose `relationshipKey`
    /// is `key`, in one transaction, with the confidence, cardinality and
    /// signals it has now, and returns the record.
    ///
    /// The key is looked up among the relationships of the latest revision
    /// and the relationships already decided; a key that names none or more
    /// than one is refused and nothing is written.
    /// A later decision on the same key is kept beside the earlier one.
    pub fn decide(
        &mut self,
        key: &str,
        verdict: Verdict,
        recorded_by: &str,
        at: SystemTime,
    ) -> Result<DecisionRecord> {
        let decided_at = from_millis(unix_millis(at)?, &self.path)?;
        let path = &self.path;
        let transaction = begin(&mut self.connection, path)?;

        let node = relationship_with_key(&transaction, path, key)?
            .ok_or_else(|| Error::graph_input(key, "no relationship of the graph has this key"))?;
        let facts = node.relationship_facts().ok_or_else(|| {
            Error::graph_input(
                key,
                "the relationship has no confidence, cardinality or signals to decide on",
            )
        })?;
        let decision = Decision {
            verdict,
            recorded_by: recorded_by.to_owned(),
            decided_at,
            facts: Some(DecisionFacts {
                confidence: facts.confidence,
                cardinality: facts.cardinality,
                signals: facts.signals,
            }),
        };
        approve(&transaction, path, &node, &facts.key, &decision)?;
        commit(transaction, path)?;
        Ok(DecisionRecord {
            relationship: node.id,
            key: facts.key,
            decision,
        })
    }

    /// Records the import of a `.datactx` folder, built by
    /// [`build_import`](super::datactx::build_import), in one transaction, and
    /// returns the revision, the decisions and the glossary terms it wrote.
    ///
    /// The snapshot is checked as [`record_run`](Self::record_run) checks it,
    /// and the glossary terms as [`record_glossary`](Self::record_glossary)
    /// builds them, before anything is written.
    /// Then, in one transaction:
    ///
    /// 1. the snapshot is recorded as a new revision, binding the graph to
    ///    its source or refused when the graph holds another;
    /// 2. each verdict, in key order, is appended as a decision recorded by
    ///    `import:verdicts.json` at the snapshot's observation time, on the
    ///    relationship of that key among the new revision and the decided
    ///    relationships, with its confidence, cardinality and signals when it
    ///    has them; a key that names none gets the relationship node
    ///    [`keyed_relationship`] builds, without facts, and a key that names
    ///    more than one, or cannot be split into its endpoints, is refused;
    /// 3. each glossary entry is stored as a glossary term, generated, with
    ///    its `source` as its provenance, glossary.json as its
    ///    `importedFrom`, and glossary.json's `generatedAt` as its
    ///    `recordedAt`, or the snapshot's observation time when the file has
    ///    none.
    ///
    /// Any failure leaves the graph as it was: no revision, decision or term
    /// of the import is written.
    pub fn import_datactx(&mut self, import: &DatactxImport) -> Result<ImportOutcome> {
        refuse_promoted(&import.snapshot)?;
        let observed_at = unix_millis(import.snapshot.observed_at)?;
        let decided_at = from_millis(observed_at, &self.path)?;
        let source = &import.snapshot.source;
        let terms: Vec<Node> = match &import.glossary {
            Some(glossary) => {
                let recorded_at = match glossary.generated_at {
                    Some(millis) => i64::try_from(millis).map_err(|_| {
                        Error::graph_input("time", "the time is too far in the future to record")
                    })?,
                    None => observed_at,
                };
                let from = imported_from(GLOSSARY, glossary.generated_at);
                glossary
                    .entries
                    .iter()
                    .map(|entry| with_import(glossary_node(source, entry, recorded_at), &from))
                    .collect()
            }
            None => Vec::new(),
        };
        for node in &terms {
            refuse_promoted_node(node)?;
        }

        let path = &self.path;
        let transaction = begin(&mut self.connection, path)?;
        let outcome = record_in(&transaction, path, &import.snapshot)?;
        let mut decisions = Vec::new();
        for (key, verdict) in &import.verdicts {
            let node = match relationship_with_key(&transaction, path, key)? {
                Some(node) => node,
                None => keyed_relationship(source, key).ok_or_else(|| {
                    Error::graph_input(
                        key.as_str(),
                        "the key is not of the form from_table.from_column->to_table.to_column",
                    )
                })?,
            };
            let decision = Decision {
                verdict: *verdict,
                recorded_by: RECORDED_BY.to_owned(),
                decided_at,
                facts: node.relationship_facts().map(|facts| DecisionFacts {
                    confidence: facts.confidence,
                    cardinality: facts.cardinality,
                    signals: facts.signals,
                }),
            };
            approve(&transaction, path, &node, key, &decision)?;
            decisions.push(DecisionRecord {
                relationship: node.id,
                key: key.clone(),
                decision,
            });
        }
        for node in &terms {
            write_item_node(&transaction, path, node)?;
        }
        commit(transaction, path)?;
        Ok(ImportOutcome {
            revision: outcome.revision,
            decisions,
            terms: terms.into_iter().map(|node| node.id).collect(),
        })
    }

    /// Everything the graph holds, in its portable form: the bound source,
    /// every revision with its nodes, edges and conflicts as its run recorded
    /// them, the whole decision history with each relationship node as it
    /// was when decided, and the ingested items and glossary terms in stored
    /// order, all read from one snapshot of the file.
    pub fn export_portable(&self) -> Result<PortableGraph> {
        let path = &self.path;
        // One read transaction, so a concurrent write is either wholly in the
        // export or wholly out of it.
        let snapshot = self
            .connection
            .unchecked_transaction()
            .map_err(|error| sql_error(path, "cannot begin a read", error))?;
        let source = read_source(&snapshot, path)?;
        let revisions = read_revisions(&snapshot, path)?
            .into_iter()
            .map(|revision| {
                let number = sql_number(revision.number, path)?;
                Ok(PortableRevision {
                    revision,
                    nodes: read_nodes(&snapshot, path, number, None)?,
                    edges: read_revision_edges(&snapshot, path, number)?,
                    conflicts: read_conflicts(&snapshot, path, Some(number))?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let decisions = read_decisions(&snapshot, path, false)?
            .into_iter()
            .map(|stored| PortableDecision {
                record: stored.record,
                node: stored.node,
            })
            .collect();
        let items = read_items(&snapshot, path)?;
        snapshot
            .finish()
            .map_err(|error| sql_error(path, "cannot end the read", error))?;
        Ok(PortableGraph {
            source,
            revisions,
            decisions,
            items,
        })
    }

    /// Writes the portable `graph` into this graph file, which must be empty,
    /// in one transaction.
    ///
    /// `graph` is checked with [`portable::check`] first, and a graph that
    /// holds a source, a revision, a decision or an item is refused, naming
    /// what it holds: a portable graph is never merged into another.
    /// Then, in one transaction, the source is bound and every revision is
    /// written with its number, time, nodes, edges and conflicts as recorded;
    /// every decision is appended in order through the one function that
    /// writes status approved, with its verdict, recorded-by, time, facts and
    /// node as decided; and every item is stored in order.
    ///
    /// Any failure leaves the graph empty as it was.
    pub fn import_portable(&mut self, graph: &PortableGraph) -> Result<()> {
        portable::check(graph)?;
        let path = &self.path;
        let transaction = begin(&mut self.connection, path)?;
        refuse_non_empty(&transaction, path)?;
        if let Some(source) = &graph.source {
            bind_source(&transaction, path, source)?;
        }
        for revision in &graph.revisions {
            let number = sql_number(revision.revision.number, path)?;
            transaction
                .execute(
                    "INSERT INTO revisions (number, observed_at) VALUES (?1, ?2)",
                    params![number, unix_millis(revision.revision.observed_at)?],
                )
                .map_err(|error| sql_error(path, "cannot write the revision", error))?;
            write_nodes(&transaction, path, number, &revision.nodes)?;
            write_edges(&transaction, path, number, &revision.edges)?;
            for conflict in &revision.conflicts {
                write_conflict(&transaction, path, number, conflict)?;
            }
        }
        for decision in &graph.decisions {
            approve(
                &transaction,
                path,
                &decision.node,
                &decision.record.key,
                &decision.record.decision,
            )?;
        }
        for item in &graph.items {
            match item {
                IngestItem::Node(node) => write_item_node(&transaction, path, node)?,
                IngestItem::Edge(edge) => write_item_edge(&transaction, path, edge)?,
            }
        }
        commit(transaction, path)
    }

    /// The latest revision, or `None` before the first recording run.
    pub fn latest_revision(&self) -> Result<Option<Revision>> {
        let row: Option<(i64, i64)> = self
            .connection
            .query_row(
                "SELECT number, observed_at FROM revisions ORDER BY number DESC LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|error| sql_error(&self.path, "cannot read the revisions", error))?;
        row.map(|(number, observed_at)| revision(number, observed_at, &self.path))
            .transpose()
    }

    /// Every revision, in order.
    pub fn revisions(&self) -> Result<Vec<Revision>> {
        read_revisions(&self.connection, &self.path)
    }

    /// The nodes of `revision` as its run recorded them, in run order.
    pub fn nodes_at(&self, revision: u64) -> Result<Vec<Node>> {
        let number = self.existing_revision(revision)?;
        read_nodes(&self.connection, &self.path, number, None)
    }

    /// The edges of `revision` as its run recorded them, in run order.
    pub fn edges_at(&self, revision: u64) -> Result<Vec<Edge>> {
        let number = self.existing_revision(revision)?;
        read_revision_edges(&self.connection, &self.path, number)
    }

    /// The relationship nodes of `revision` as its run recorded them, with
    /// their status declared or inferred, in run order.
    pub fn relationships_at(&self, revision: u64) -> Result<Vec<Node>> {
        let number = self.existing_revision(revision)?;
        read_nodes(
            &self.connection,
            &self.path,
            number,
            Some(NodeKind::Relationship),
        )
    }

    /// Every decision, in the order recorded.
    pub fn decisions(&self) -> Result<Vec<DecisionRecord>> {
        Ok(read_decisions(&self.connection, &self.path, false)?
            .into_iter()
            .map(|stored| stored.record)
            .collect())
    }

    /// Every recorded conflict, by revision, then in the order recorded.
    pub fn conflicts(&self) -> Result<Vec<Conflict>> {
        read_conflicts(&self.connection, &self.path, None)
    }

    /// The latest state of the graph: the nodes and edges of the latest
    /// revision, then the ingested items and glossary terms, with every
    /// decided relationship shown as approved, with its latest decision and
    /// the node as it was when decided, appended when the latest revision no
    /// longer holds it, and the conflicts of the latest revision.
    ///
    /// A decided relationship has the confidence of its decision, `None` for
    /// a decision without facts.
    pub fn view(&self) -> Result<GraphView> {
        let connection = &self.connection;
        let path = &self.path;
        let revision = self.latest_revision()?;
        let (mut nodes, mut edges, conflicts) = match revision {
            Some(revision) => {
                let number = sql_number(revision.number, path)?;
                (
                    read_nodes(connection, path, number, None)?,
                    read_revision_edges(connection, path, number)?,
                    read_conflicts(connection, path, Some(number))?,
                )
            }
            None => (Vec::new(), Vec::new(), Vec::new()),
        };
        nodes.extend(read_item_nodes(connection, path)?);
        edges.extend(read_edges(
            connection,
            path,
            "SELECT id, kind, from_node, to_node, status, confidence, properties
             FROM items WHERE element = 'edge' ORDER BY rowid",
            [],
        )?);
        for stored in latest_decisions(connection, path)? {
            let decided = Node {
                id: stored.node.id,
                kind: stored.node.kind,
                status: stored.status,
                confidence: stored
                    .record
                    .decision
                    .facts
                    .map(|facts| f64::from(facts.confidence)),
                properties: stored.node.properties,
                decision: Some(stored.record.decision),
            };
            match nodes.iter_mut().find(|node| node.id == decided.id) {
                Some(node) => *node = decided,
                None => nodes.push(decided),
            }
        }
        Ok(GraphView {
            revision,
            nodes,
            edges,
            conflicts,
        })
    }

    /// The latest verdict of every decided relationship, by
    /// `relationshipKey`, as a verdicts document without overrides.
    pub fn verdicts(&self) -> Result<VerdictsDocument> {
        let verdicts = latest_decisions(&self.connection, &self.path)?
            .into_iter()
            .map(|stored| (stored.record.key, stored.record.decision.verdict))
            .collect::<BTreeMap<_, _>>();
        Ok(VerdictsDocument {
            verdicts,
            overrides: Vec::new(),
        })
    }

    /// The SQL number of `revision`, refused when the graph has no such
    /// revision.
    fn existing_revision(&self, revision: u64) -> Result<i64> {
        let number = sql_number(revision, &self.path)?;
        let exists: bool = self
            .connection
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM revisions WHERE number = ?1)",
                [number],
                |row| row.get(0),
            )
            .map_err(|error| sql_error(&self.path, "cannot read the revisions", error))?;
        if exists {
            Ok(number)
        } else {
            Err(Error::graph_input(
                format!("revision {revision}"),
                "the graph has no such revision",
            ))
        }
    }
}

/// Refuses a snapshot with a node or an edge that claims status approved, or a
/// node that carries a decision, before anything is written.
fn refuse_promoted(snapshot: &RunSnapshot) -> Result<()> {
    for node in &snapshot.nodes {
        refuse_promoted_node(node)?;
    }
    for edge in &snapshot.edges {
        refuse_promoted_edge(edge)?;
    }
    Ok(())
}

/// Refuses a run over `source` into a graph bound to `bound`, naming both.
fn refuse_other_source(bound: &SourceId, source: &SourceId) -> Result<()> {
    if bound == source {
        return Ok(());
    }
    Err(Error::graph_input(
        source.as_str(),
        format!("the graph holds source {bound}, so source {source} cannot be recorded into it"),
    ))
}

/// Records `snapshot` as a new revision inside `transaction` and returns it
/// with the conflicts of decided relationships it recorded.
///
/// The first run binds the graph to its source; a run over another source is
/// refused, naming both.
/// Decisions are never touched.
fn record_in(
    transaction: &Transaction<'_>,
    path: &Path,
    snapshot: &RunSnapshot,
) -> Result<RecordOutcome> {
    let observed_at = unix_millis(snapshot.observed_at)?;
    match read_source(transaction, path)? {
        Some(bound) => refuse_other_source(&bound, &snapshot.source)?,
        None => bind_source(transaction, path, &snapshot.source)?,
    }

    let number: i64 = transaction
        .query_row(
            "SELECT COALESCE(MAX(number), 0) + 1 FROM revisions",
            [],
            |row| row.get(0),
        )
        .map_err(|error| sql_error(path, "cannot read the revisions", error))?;
    transaction
        .execute(
            "INSERT INTO revisions (number, observed_at) VALUES (?1, ?2)",
            params![number, observed_at],
        )
        .map_err(|error| sql_error(path, "cannot write the revision", error))?;
    write_nodes(transaction, path, number, &snapshot.nodes)?;
    write_edges(transaction, path, number, &snapshot.edges)?;

    let decided = latest_decisions(transaction, path)?;
    let revision = revision_number(number, path)?;
    let mut conflicts: Vec<Conflict> = Vec::new();
    for candidate in &snapshot.conflict_candidates {
        let Some(stored) = decided
            .iter()
            .find(|stored| stored.record.relationship == candidate.relationship)
        else {
            continue;
        };
        let applies = match candidate.reason {
            ConflictReason::EndpointMissing => true,
            ConflictReason::OverlapBelowFloor { .. } => {
                stored.record.decision.verdict == Verdict::Accepted
            }
        };
        if !applies
            || conflicts
                .iter()
                .any(|conflict| conflict.relationship == candidate.relationship)
        {
            continue;
        }
        let conflict = Conflict {
            relationship: candidate.relationship.clone(),
            key: stored.record.key.clone(),
            reason: candidate.reason,
            revision,
        };
        write_conflict(transaction, path, number, &conflict)?;
        conflicts.push(conflict);
    }
    Ok(RecordOutcome {
        revision: Revision {
            number: revision,
            observed_at: from_millis(observed_at, path)?,
        },
        conflicts,
    })
}

/// Binds the graph to `source`.
fn bind_source(transaction: &Transaction<'_>, path: &Path, source: &SourceId) -> Result<()> {
    transaction
        .execute(
            "INSERT INTO meta (key, value) VALUES ('source', ?1)",
            [source.as_str()],
        )
        .map_err(|error| sql_error(path, "cannot bind the source", error))?;
    Ok(())
}

/// Writes `conflict` as one of the revision numbered `number`.
fn write_conflict(
    transaction: &Transaction<'_>,
    path: &Path,
    number: i64,
    conflict: &Conflict,
) -> Result<()> {
    let overlap = match conflict.reason {
        ConflictReason::OverlapBelowFloor { overlap } => Some(overlap),
        ConflictReason::EndpointMissing => None,
    };
    transaction
        .execute(
            "INSERT INTO conflicts (relationship, revision, key, reason, overlap)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                conflict.relationship.as_str(),
                number,
                conflict.key,
                conflict.reason.as_str(),
                overlap,
            ],
        )
        .map_err(|error| sql_error(path, "cannot write a conflict", error))?;
    Ok(())
}

/// Refuses a graph that holds a source, a revision, a decision or an item,
/// naming what it holds.
fn refuse_non_empty(connection: &Connection, path: &Path) -> Result<()> {
    let source = read_source(connection, path)?;
    let count = |table: &str| -> Result<i64> {
        connection
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .map_err(|error| sql_error(path, format_args!("cannot read the {table}"), error))
    };
    let (revisions, decisions, items) = (count("revisions")?, count("decisions")?, count("items")?);
    if source.is_none() && revisions == 0 && decisions == 0 && items == 0 {
        return Ok(());
    }
    let source = source.map_or_else(
        || "no source".to_owned(),
        |source| format!("source {source}"),
    );
    Err(store_error(
        path,
        format!(
            "the graph is not empty: it holds {source}, {revisions} revisions, {decisions} \
             decisions and {items} items, and a portable graph is imported only into an empty \
             graph, never merged"
        ),
    ))
}

/// The relationship whose `relationshipKey` is `key` among the relationships
/// of the latest revision and the relationships already decided, as the
/// latest revision holds it or, when it does not, as last decided; `None`
/// when no relationship has the key, and refused when more than one has it.
fn relationship_with_key(connection: &Connection, path: &Path, key: &str) -> Result<Option<Node>> {
    let mut matches: Vec<Node> = Vec::new();
    if let Some(latest) = latest_number(connection, path)? {
        matches.extend(
            read_nodes(connection, path, latest, Some(NodeKind::Relationship))?
                .into_iter()
                .filter(|node| node.relationship_key() == Some(key)),
        );
    }
    for stored in latest_decisions(connection, path)? {
        if stored.record.key == key && !matches.iter().any(|node| node.id == stored.node.id) {
            matches.push(stored.node);
        }
    }
    match <[Node; 1]>::try_from(matches) {
        Ok([node]) => Ok(Some(node)),
        Err(matches) if matches.is_empty() => Ok(None),
        Err(matches) => Err(Error::graph_input(
            key,
            format!(
                "{} relationships of the graph have this key, so it names none of them",
                matches.len()
            ),
        )),
    }
}

/// The one function that writes status approved: it appends `decision` on
/// the relationship `node`, kept as it is now, inside `transaction`, with
/// its confidence, cardinality and signals, or none of them when the
/// decision has no facts.
///
/// Only [`GraphStore::decide`], a user's decision,
/// [`GraphStore::import_datactx`], the decisions a user wrote in the
/// verdicts.json of the folder that the user asked to import, and
/// [`GraphStore::import_portable`], the decision history of the portable
/// graph that the user asked to import, call it.
fn approve(
    transaction: &Transaction<'_>,
    path: &Path,
    node: &Node,
    key: &str,
    decision: &Decision,
) -> Result<()> {
    let facts = decision.facts.as_ref();
    let signals = facts
        .map(|facts| json_text(&signals_json(&facts.signals), path))
        .transpose()?;
    transaction
        .execute(
            "INSERT INTO decisions (relationship, key, status, verdict, recorded_by, decided_at,
                 confidence, cardinality, signals, node_status, node_confidence, node_properties)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                node.id.as_str(),
                key,
                Status::Approved.as_str(),
                decision.verdict.as_str(),
                decision.recorded_by,
                unix_millis(decision.decided_at)?,
                facts.map(|facts| facts.confidence),
                facts.map(|facts| facts.cardinality.as_str()),
                signals,
                node.status.as_str(),
                node.confidence,
                json_text(&node.properties, path)?,
            ],
        )
        .map_err(|error| sql_error(path, "cannot write the decision", error))?;
    Ok(())
}

/// Refuses `node` when it claims status approved or carries a decision,
/// which only a decision produces, or its kind is not its identifier's.
fn refuse_promoted_node(node: &Node) -> Result<()> {
    if node.status == Status::Approved {
        return Err(Error::graph_input(
            node.id.as_str(),
            "status approved is produced only by a decision on a relationship",
        ));
    }
    if let Some(decision) = &node.decision {
        return Err(Error::graph_input(
            node.id.as_str(),
            format!(
                "the node carries the verdict {}, which only a decision on a relationship records",
                decision.verdict.as_str()
            ),
        ));
    }
    if node.id.kind() != node.kind {
        return Err(Error::graph_input(
            node.id.as_str(),
            format!(
                "the node has kind {} but its identifier names kind {}",
                node.kind,
                node.id.kind()
            ),
        ));
    }
    Ok(())
}

/// Refuses `edge` when it claims status approved or its identifier is not
/// the one of its kind and nodes.
fn refuse_promoted_edge(edge: &Edge) -> Result<()> {
    if edge.status == Status::Approved {
        return Err(Error::graph_input(
            edge.id.as_str(),
            "status approved is produced only by a decision on a relationship",
        ));
    }
    if edge.id != EdgeId::new(edge.kind, &edge.from, &edge.to) {
        return Err(Error::graph_input(
            edge.id.as_str(),
            "the edge identifier does not match its kind and nodes",
        ));
    }
    Ok(())
}

/// The glossary term node of `entry` in `source`.
fn glossary_node(source: &SourceId, entry: &GlossaryEntry, recorded_at: i64) -> Node {
    let maps_to = entry.maps_to.as_ref().map(|mapping| {
        json!({
            "table": mapping.table,
            "column": mapping.column,
        })
    });
    Node::new(
        NodeId::glossary_term(source, &entry.term),
        Status::Generated,
    )
    .with_confidence(entry.confidence)
    .with_properties(json!({
        "term": entry.term,
        "definition": entry.definition,
        "synonyms": entry.synonyms,
        "mapsTo": maps_to,
        "provenance": { "source": entry.source },
        "recordedAt": recorded_at,
    }))
}

/// Refuses a path with a `.datactx` component as written, or once the path or
/// its parent directory is resolved, when it exists.
fn refuse_datactx(path: &Path) -> Result<()> {
    let inside = |path: &Path| {
        path.components().any(|component| {
            matches!(component, Component::Normal(name) if name.eq_ignore_ascii_case(".datactx"))
        })
    };
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let resolved = [path.canonicalize().ok(), parent.canonicalize().ok()];
    if inside(path) || resolved.iter().flatten().any(|path| inside(path)) {
        return Err(store_error(
            path,
            "a graph file is never created or opened inside a .datactx folder",
        ));
    }
    Ok(())
}

fn begin<'a>(connection: &'a mut Connection, path: &Path) -> Result<Transaction<'a>> {
    connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|error| sql_error(path, "cannot begin a write", error))
}

fn commit(transaction: Transaction<'_>, path: &Path) -> Result<()> {
    transaction
        .commit()
        .map_err(|error| sql_error(path, "cannot commit the write", error))
}

fn read_version(connection: &Connection, path: &Path) -> Result<u32> {
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|error| sql_error(path, "cannot read the schema version", error))?;
    u32::try_from(version)
        .map_err(|_| store_error(path, format!("the schema version {version} is not valid")))
}

fn newer_version(path: &Path, found: u32) -> Error {
    Error::GraphSchemaVersion {
        path: path.display().to_string(),
        found,
        supported: GRAPH_SCHEMA_VERSION,
    }
}

fn read_source(connection: &Connection, path: &Path) -> Result<Option<SourceId>> {
    connection
        .query_row("SELECT value FROM meta WHERE key = 'source'", [], |row| {
            row.get::<_, String>(0)
        })
        .optional()
        .map(|source| source.map(SourceId::new))
        .map_err(|error| sql_error(path, "cannot read the bound source", error))
}

fn read_revisions(connection: &Connection, path: &Path) -> Result<Vec<Revision>> {
    let rows: Vec<(i64, i64)> = query_all(
        connection,
        path,
        "SELECT number, observed_at FROM revisions ORDER BY number",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    rows.into_iter()
        .map(|(number, observed_at)| revision(number, observed_at, path))
        .collect()
}

fn latest_number(connection: &Connection, path: &Path) -> Result<Option<i64>> {
    connection
        .query_row("SELECT MAX(number) FROM revisions", [], |row| row.get(0))
        .map_err(|error| sql_error(path, "cannot read the revisions", error))
}

fn write_nodes(
    transaction: &Transaction<'_>,
    path: &Path,
    revision: i64,
    nodes: &[Node],
) -> Result<()> {
    let mut statement = transaction
        .prepare(
            "INSERT INTO nodes (revision, id, kind, status, confidence, properties)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .map_err(|error| sql_error(path, "cannot write the nodes", error))?;
    for node in nodes {
        statement
            .execute(params![
                revision,
                node.id.as_str(),
                node.kind.as_str(),
                node.status.as_str(),
                node.confidence,
                json_text(&node.properties, path)?,
            ])
            .map_err(|error| {
                sql_error(path, format_args!("cannot write node {}", node.id), error)
            })?;
    }
    Ok(())
}

fn write_edges(
    transaction: &Transaction<'_>,
    path: &Path,
    revision: i64,
    edges: &[Edge],
) -> Result<()> {
    let mut statement = transaction
        .prepare(
            "INSERT INTO edges (revision, id, kind, from_node, to_node, status, confidence, properties)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .map_err(|error| sql_error(path, "cannot write the edges", error))?;
    for edge in edges {
        statement
            .execute(params![
                revision,
                edge.id.as_str(),
                edge.kind.as_str(),
                edge.from.as_str(),
                edge.to.as_str(),
                edge.status.as_str(),
                edge.confidence,
                json_text(&edge.properties, path)?,
            ])
            .map_err(|error| {
                sql_error(path, format_args!("cannot write edge {}", edge.id), error)
            })?;
    }
    Ok(())
}

fn write_item_node(transaction: &Transaction<'_>, path: &Path, node: &Node) -> Result<()> {
    transaction
        .execute(
            "INSERT OR REPLACE INTO items (id, element, kind, from_node, to_node, status, confidence, properties)
             VALUES (?1, 'node', ?2, NULL, NULL, ?3, ?4, ?5)",
            params![
                node.id.as_str(),
                node.kind.as_str(),
                node.status.as_str(),
                node.confidence,
                json_text(&node.properties, path)?,
            ],
        )
        .map_err(|error| sql_error(path, format_args!("cannot write node {}", node.id), error))?;
    Ok(())
}

fn write_item_edge(transaction: &Transaction<'_>, path: &Path, edge: &Edge) -> Result<()> {
    transaction
        .execute(
            "INSERT OR REPLACE INTO items (id, element, kind, from_node, to_node, status, confidence, properties)
             VALUES (?1, 'edge', ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                edge.id.as_str(),
                edge.kind.as_str(),
                edge.from.as_str(),
                edge.to.as_str(),
                edge.status.as_str(),
                edge.confidence,
                json_text(&edge.properties, path)?,
            ],
        )
        .map_err(|error| sql_error(path, format_args!("cannot write edge {}", edge.id), error))?;
    Ok(())
}

/// A node row: identifier, kind, status, confidence and properties.
type NodeRow = (String, String, String, Option<f64>, String);

fn read_nodes(
    connection: &Connection,
    path: &Path,
    revision: i64,
    kind: Option<NodeKind>,
) -> Result<Vec<Node>> {
    let rows: Vec<NodeRow> = query_all(
        connection,
        path,
        "SELECT id, kind, status, confidence, properties FROM nodes
         WHERE revision = ?1 AND (?2 IS NULL OR kind = ?2) ORDER BY rowid",
        params![revision, kind.map(NodeKind::as_str)],
        node_row,
    )?;
    rows.into_iter().map(|row| decode_node(row, path)).collect()
}

fn read_item_nodes(connection: &Connection, path: &Path) -> Result<Vec<Node>> {
    let rows: Vec<NodeRow> = query_all(
        connection,
        path,
        "SELECT id, kind, status, confidence, properties FROM items
         WHERE element = 'node' ORDER BY rowid",
        [],
        node_row,
    )?;
    rows.into_iter().map(|row| decode_node(row, path)).collect()
}

fn node_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<NodeRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
    ))
}

fn decode_node((id, kind, status, confidence, properties): NodeRow, path: &Path) -> Result<Node> {
    let node_id = NodeId::parse(&id).ok_or_else(|| invalid(path, "node identifier", &id))?;
    let kind = NodeKind::parse(&kind)
        .filter(|kind| *kind == node_id.kind())
        .ok_or_else(|| invalid(path, "node kind", &kind))?;
    Ok(Node {
        id: node_id,
        kind,
        status: decode_status(&status, path)?,
        confidence,
        properties: decode_json(&properties, path)?,
        decision: None,
    })
}

/// An edge row: identifier, kind, from, to, status, confidence and
/// properties.
type EdgeRow = (String, String, String, String, String, Option<f64>, String);

fn read_edges(
    connection: &Connection,
    path: &Path,
    sql: &str,
    parameters: impl rusqlite::Params,
) -> Result<Vec<Edge>> {
    let rows: Vec<EdgeRow> = query_all(connection, path, sql, parameters, |row| {
        Ok((
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
            row.get(5)?,
            row.get(6)?,
        ))
    })?;
    rows.into_iter().map(|row| decode_edge(row, path)).collect()
}

fn decode_edge(
    (id, kind, from, to, status, confidence, properties): EdgeRow,
    path: &Path,
) -> Result<Edge> {
    let kind = EdgeKind::parse(&kind).ok_or_else(|| invalid(path, "edge kind", &kind))?;
    let from = NodeId::parse(&from).ok_or_else(|| invalid(path, "node identifier", &from))?;
    let to = NodeId::parse(&to).ok_or_else(|| invalid(path, "node identifier", &to))?;
    let edge = Edge::new(kind, from, to, decode_status(&status, path)?);
    if edge.id.as_str() != id {
        return Err(invalid(path, "edge identifier", &id));
    }
    Ok(Edge {
        confidence,
        properties: decode_json(&properties, path)?,
        ..edge
    })
}

/// An item row: element, identifier, kind, from, to, status, confidence and
/// properties.
type ItemRow = (
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    String,
    Option<f64>,
    String,
);

/// The ingested items and glossary terms, nodes and edges, in stored order.
fn read_items(connection: &Connection, path: &Path) -> Result<Vec<IngestItem>> {
    let rows: Vec<ItemRow> = query_all(
        connection,
        path,
        "SELECT element, id, kind, from_node, to_node, status, confidence, properties
         FROM items ORDER BY rowid",
        [],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
            ))
        },
    )?;
    rows.into_iter()
        .map(
            |(element, id, kind, from, to, status, confidence, properties)| match (
                element.as_str(),
                from,
                to,
            ) {
                ("node", None, None) => {
                    decode_node((id, kind, status, confidence, properties), path)
                        .map(IngestItem::Node)
                }
                ("edge", Some(from), Some(to)) => {
                    decode_edge((id, kind, from, to, status, confidence, properties), path)
                        .map(IngestItem::Edge)
                }
                _ => Err(invalid(path, "item", &id)),
            },
        )
        .collect()
}

/// The edges the run of the revision numbered `number` recorded, in run
/// order.
fn read_revision_edges(connection: &Connection, path: &Path, number: i64) -> Result<Vec<Edge>> {
    read_edges(
        connection,
        path,
        "SELECT id, kind, from_node, to_node, status, confidence, properties
         FROM edges WHERE revision = ?1 ORDER BY rowid",
        [number],
    )
}

/// A decision row, in the column order of the decisions table after the
/// sequence.
type DecisionRow = (
    String,
    String,
    String,
    String,
    String,
    i64,
    Option<u32>,
    Option<String>,
    Option<String>,
    String,
    Option<f64>,
    String,
);

/// The latest decision of every decided relationship, in the order of those
/// latest decisions.
fn latest_decisions(connection: &Connection, path: &Path) -> Result<Vec<StoredDecision>> {
    read_decisions(connection, path, true)
}

fn read_decisions(
    connection: &Connection,
    path: &Path,
    latest_only: bool,
) -> Result<Vec<StoredDecision>> {
    let sql = if latest_only {
        "SELECT relationship, key, status, verdict, recorded_by, decided_at, confidence,
             cardinality, signals, node_status, node_confidence, node_properties
         FROM decisions
         WHERE sequence IN (SELECT MAX(sequence) FROM decisions GROUP BY relationship)
         ORDER BY sequence"
    } else {
        "SELECT relationship, key, status, verdict, recorded_by, decided_at, confidence,
             cardinality, signals, node_status, node_confidence, node_properties
         FROM decisions ORDER BY sequence"
    };
    let rows: Vec<DecisionRow> = query_all(connection, path, sql, [], |row| {
        Ok((
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
            row.get(5)?,
            row.get(6)?,
            row.get(7)?,
            row.get(8)?,
            row.get(9)?,
            row.get(10)?,
            row.get(11)?,
        ))
    })?;
    rows.into_iter()
        .map(|row| decode_decision(row, path))
        .collect()
}

fn decode_decision(
    (
        relationship,
        key,
        status,
        verdict,
        recorded_by,
        decided_at,
        confidence,
        cardinality,
        signals,
        node_status,
        node_confidence,
        node_properties,
    ): DecisionRow,
    path: &Path,
) -> Result<StoredDecision> {
    let node = decode_node(
        (
            relationship,
            NodeKind::Relationship.as_str().to_owned(),
            node_status,
            node_confidence,
            node_properties,
        ),
        path,
    )?;
    let verdict = [Verdict::Accepted, Verdict::Rejected]
        .into_iter()
        .find(|known| known.as_str() == verdict)
        .ok_or_else(|| invalid(path, "verdict", &verdict))?;
    let facts = match (confidence, cardinality, signals) {
        (Some(confidence), Some(cardinality), Some(signals)) => Some(DecisionFacts {
            confidence,
            cardinality: parse_cardinality(&cardinality)
                .ok_or_else(|| invalid(path, "cardinality", &cardinality))?,
            signals: parse_signals(&decode_json(&signals, path)?)
                .ok_or_else(|| invalid(path, "signals", &signals))?,
        }),
        (None, None, None) => None,
        _ => {
            return Err(invalid(
                path,
                "decision",
                "it holds some but not all of confidence, cardinality and signals",
            ));
        }
    };
    let decision = Decision {
        verdict,
        recorded_by,
        decided_at: from_millis(decided_at, path)?,
        facts,
    };
    Ok(StoredDecision {
        record: DecisionRecord {
            relationship: node.id.clone(),
            key,
            decision,
        },
        status: decode_status(&status, path)?,
        node,
    })
}

/// A conflict row: relationship, revision, key, reason and overlap.
type ConflictRow = (String, i64, String, String, Option<f64>);

fn read_conflicts(
    connection: &Connection,
    path: &Path,
    revision: Option<i64>,
) -> Result<Vec<Conflict>> {
    let rows: Vec<ConflictRow> = query_all(
        connection,
        path,
        "SELECT relationship, revision, key, reason, overlap FROM conflicts
         WHERE ?1 IS NULL OR revision = ?1 ORDER BY revision, rowid",
        [revision],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        },
    )?;
    rows.into_iter()
        .map(|(relationship, revision, key, reason, overlap)| {
            let reason = match (reason.as_str(), overlap) {
                ("endpoint-missing", _) => ConflictReason::EndpointMissing,
                ("overlap-below-floor", Some(overlap)) => {
                    ConflictReason::OverlapBelowFloor { overlap }
                }
                _ => return Err(invalid(path, "conflict reason", &reason)),
            };
            Ok(Conflict {
                relationship: NodeId::parse(&relationship)
                    .ok_or_else(|| invalid(path, "node identifier", &relationship))?,
                key,
                reason,
                revision: revision_number(revision, path)?,
            })
        })
        .collect()
}

fn query_all<T>(
    connection: &Connection,
    path: &Path,
    sql: &str,
    parameters: impl rusqlite::Params,
    map: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    let read = || -> rusqlite::Result<Vec<T>> {
        let mut statement = connection.prepare(sql)?;
        let rows = statement.query_map(parameters, map)?;
        rows.collect()
    };
    read().map_err(|error| sql_error(path, "cannot read the graph", error))
}

fn decode_status(status: &str, path: &Path) -> Result<Status> {
    Status::parse(status).ok_or_else(|| invalid(path, "status", status))
}

fn decode_json(text: &str, path: &Path) -> Result<Value> {
    serde_json::from_str(text).map_err(|error| Error::GraphStore {
        path: path.display().to_string(),
        message: format!("the graph file holds invalid properties: {error}"),
        source: Some(Box::new(error)),
    })
}

fn json_text(value: &Value, path: &Path) -> Result<String> {
    serde_json::to_string(value).map_err(|error| Error::GraphStore {
        path: path.display().to_string(),
        message: format!("cannot write properties: {error}"),
        source: Some(Box::new(error)),
    })
}

fn revision(number: i64, observed_at: i64, path: &Path) -> Result<Revision> {
    Ok(Revision {
        number: revision_number(number, path)?,
        observed_at: from_millis(observed_at, path)?,
    })
}

fn revision_number(number: i64, path: &Path) -> Result<u64> {
    u64::try_from(number).map_err(|_| invalid(path, "revision number", &number.to_string()))
}

fn sql_number(revision: u64, path: &Path) -> Result<i64> {
    i64::try_from(revision).map_err(|_| invalid(path, "revision number", &revision.to_string()))
}

fn from_millis(millis: i64, path: &Path) -> Result<SystemTime> {
    let millis = u64::try_from(millis).map_err(|_| invalid(path, "time", &millis.to_string()))?;
    Ok(UNIX_EPOCH + Duration::from_millis(millis))
}

fn invalid(path: &Path, what: &str, value: &str) -> Error {
    store_error(
        path,
        format!("the graph file holds an invalid {what}: {value}"),
    )
}

fn store_error(path: &Path, message: impl Into<String>) -> Error {
    Error::GraphStore {
        path: path.display().to_string(),
        message: message.into(),
        source: None,
    }
}

fn sql_error(path: &Path, message: impl fmt::Display, error: rusqlite::Error) -> Error {
    Error::GraphStore {
        path: path.display().to_string(),
        message: format!("{message}: {error}"),
        source: Some(Box::new(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::intelligence::{Cardinality, GlossaryMapping, Signals};

    fn relationship_node() -> Node {
        let source = SourceId::new("shop.db");
        let table = crate::ident::SchemaId::new(source, "main").table("orders");
        Node::new(
            NodeId::relationship(&table.column("customer_id"), &table.column("id")),
            Status::Inferred,
        )
        .with_confidence(80.0)
    }

    #[test]
    fn migrations_are_numbered_in_order_up_to_the_schema_version() {
        for (index, step) in MIGRATIONS.iter().enumerate() {
            assert_eq!(step.version as usize, index + 1);
        }
        assert!(MIGRATIONS.len() >= 3);
        assert_eq!(
            MIGRATIONS.last().map(|step| step.version),
            Some(GRAPH_SCHEMA_VERSION)
        );
    }

    #[test]
    fn a_node_claiming_approved_or_a_decision_is_refused() {
        let node = relationship_node();
        assert!(refuse_promoted_node(&node).is_ok());
        let approved = Node {
            status: Status::Approved,
            ..node.clone()
        };
        let error = refuse_promoted_node(&approved).unwrap_err();
        assert!(matches!(error, Error::GraphInput { .. }));
        assert!(error.to_string().contains("approved"), "{error}");
        for verdict in [Verdict::Accepted, Verdict::Rejected] {
            let decided = Node {
                decision: Some(Decision {
                    verdict,
                    recorded_by: "someone".into(),
                    decided_at: UNIX_EPOCH,
                    facts: Some(DecisionFacts {
                        confidence: 80,
                        cardinality: Cardinality::ManyToOne,
                        signals: Signals {
                            value_overlap: 1.0,
                            name_similarity: 1.0,
                            type_match: 1.0,
                            cardinality_shape: 1.0,
                        },
                    }),
                }),
                ..node.clone()
            };
            let error = refuse_promoted_node(&decided).unwrap_err();
            assert!(error.to_string().contains(verdict.as_str()), "{error}");
        }
        let mislabelled = Node {
            kind: NodeKind::Table,
            ..node
        };
        assert!(refuse_promoted_node(&mislabelled).is_err());
    }

    #[test]
    fn an_edge_claiming_approved_or_another_identifier_is_refused() {
        let source = NodeId::source(&SourceId::new("shop.db"));
        let table = NodeId::table(
            &crate::ident::SchemaId::new(SourceId::new("shop.db"), "main").table("orders"),
        );
        let edge = Edge::new(EdgeKind::Contains, source, table, Status::Declared);
        assert!(refuse_promoted_edge(&edge).is_ok());
        let approved = Edge {
            status: Status::Approved,
            ..edge.clone()
        };
        assert!(refuse_promoted_edge(&approved).is_err());
        let renamed = Edge {
            kind: EdgeKind::HasColumn,
            ..edge
        };
        assert!(refuse_promoted_edge(&renamed).is_err());
    }

    #[test]
    fn a_glossary_term_is_generated_with_its_source_as_provenance() {
        let entry = GlossaryEntry {
            term: "Revenue".into(),
            definition: "Money in".into(),
            synonyms: vec!["sales".into()],
            maps_to: Some(GlossaryMapping {
                table: "orders".into(),
                column: Some("amount".into()),
            }),
            confidence: 0.75,
            source: Some("llm".into()),
        };
        let node = glossary_node(&SourceId::new("shop.db"), &entry, 42);
        assert_eq!(node.kind, NodeKind::GlossaryTerm);
        assert_eq!(node.status, Status::Generated);
        assert_eq!(node.confidence, Some(0.75));
        assert_eq!(node.id.as_str(), "glossary-term:\"shop.db\".\"Revenue\"");
        assert_eq!(node.properties["provenance"], json!({"source": "llm"}));
        assert_eq!(
            node.properties["mapsTo"],
            json!({"table": "orders", "column": "amount"})
        );
        assert_eq!(node.properties["recordedAt"], json!(42));
    }

    #[test]
    fn a_path_inside_datactx_is_refused() {
        for path in [
            ".datactx/graph.db",
            "work/.datactx/graph.db",
            "work/.DataCtx/graph.db",
        ] {
            let error = refuse_datactx(Path::new(path)).unwrap_err();
            assert!(error.to_string().contains(".datactx"), "{error}");
        }
        assert!(refuse_datactx(Path::new("work/datactx/graph.db")).is_ok());
        assert!(refuse_datactx(Path::new("work/graph.datactx")).is_ok());
    }
}
