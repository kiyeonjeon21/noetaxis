//! The SQLite graph store: revisions, the single decision path, conflicts,
//! migrations, atomic writes, WAL mode and the `.datactx` refusal.
//!
//! Every snapshot here is built by hand, so no engine is needed; every graph
//! file lives under `CARGO_TARGET_TMPDIR`.

#![cfg(feature = "graph-store")]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use noetaxis_core::graph::store::{GraphStore, MIGRATIONS};
use noetaxis_core::graph::{
    Conflict, ConflictCandidate, ConflictReason, Decision, DecisionFacts, DecisionRecord, Edge,
    EdgeKind, GRAPH_SCHEMA_VERSION, GraphView, IngestItem, Node, NodeId, NodeKind, RunSnapshot,
    Status,
};
use noetaxis_core::intelligence::{
    Cardinality, Endpoint, GlossaryEntry, GlossaryMapping, Provenance, Relationship,
    RelationshipKind, Signals, Verdict,
};
use noetaxis_core::{Error, SchemaId, SourceId};
use serde_json::json;

const SOURCE: &str = "evals/dataset-hard/acct.csv";

/// An empty scratch directory named `name`, cleared of any previous run.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("noetaxis-core-graph-store")
        .join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn at(millis: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(1_765_000_000_000 + millis)
}

fn source() -> SourceId {
    SourceId::new(SOURCE)
}

fn schema() -> SchemaId {
    SchemaId::new(source(), "main")
}

/// An inferred relationship from `from` to `to`, each `table.column`, in the
/// schema `main`.
fn inferred(from: &str, to: &str, confidence: u32) -> Relationship {
    inferred_in(&schema(), from, to, confidence)
}

fn inferred_in(schema: &SchemaId, from: &str, to: &str, confidence: u32) -> Relationship {
    let endpoint = |text: &str| {
        let (table, column) = text.split_once('.').unwrap();
        Endpoint {
            table: schema.table(table),
            column: column.into(),
        }
    };
    Relationship {
        from: endpoint(from),
        to: endpoint(to),
        confidence,
        cardinality: Cardinality::ManyToOne,
        signals: Signals {
            value_overlap: 0.9,
            name_similarity: 0.8,
            type_match: 1.0,
            cardinality_shape: 1.0,
        },
        kind: RelationshipKind::Inferred,
        provenance: Provenance::Inference,
        observed_at: at(0),
    }
}

/// A snapshot of `tables` (name and columns) and `relationships`, with a
/// source node, table and column nodes, one observation, one entity per
/// table and the edges between them.
fn snapshot(
    observed: u64,
    tables: &[(&str, &[&str])],
    relationships: &[Relationship],
    conflict_candidates: Vec<ConflictCandidate>,
) -> RunSnapshot {
    let schema = schema();
    let source_id = NodeId::source(&source());
    let mut nodes = vec![Node::new(source_id.clone(), Status::Declared)];
    let mut edges = Vec::new();
    for (table, columns) in tables {
        let table_id = schema.table(*table);
        let table_node = NodeId::table(&table_id);
        nodes.push(
            Node::new(table_node.clone(), Status::Declared)
                .with_properties(json!({"name": table, "rowCount": 10})),
        );
        edges.push(Edge::new(
            EdgeKind::Contains,
            source_id.clone(),
            table_node.clone(),
            Status::Declared,
        ));
        for column in *columns {
            let column_node = NodeId::column(&table_id.column(*column));
            nodes.push(Node::new(column_node.clone(), Status::Declared));
            edges.push(Edge::new(
                EdgeKind::HasColumn,
                table_node.clone(),
                column_node,
                Status::Declared,
            ));
        }
        let entity = NodeId::entity(&source(), table);
        nodes.push(Node::new(entity.clone(), Status::Inferred));
        edges.push(Edge::new(
            EdgeKind::DescribesTable,
            entity,
            table_node,
            Status::Inferred,
        ));
    }
    if let Some((table, _)) = tables.first() {
        let table_id = schema.table(*table);
        let observation = NodeId::observation(&table_id, None, "column-skipped");
        nodes.push(Node::new(observation.clone(), Status::Observed));
        edges.push(Edge::new(
            EdgeKind::About,
            observation,
            NodeId::table(&table_id),
            Status::Observed,
        ));
    }
    for relationship in relationships {
        let node = Node::relationship(relationship).unwrap();
        let from = NodeId::column(&relationship.from.table.column(&relationship.from.column));
        let to = NodeId::column(&relationship.to.table.column(&relationship.to.column));
        edges.push(Edge::new(
            EdgeKind::FromColumn,
            node.id.clone(),
            from,
            node.status,
        ));
        edges.push(Edge::new(
            EdgeKind::ToColumn,
            node.id.clone(),
            to,
            node.status,
        ));
        nodes.push(node);
    }
    RunSnapshot {
        source: source(),
        observed_at: at(observed),
        nodes,
        edges,
        conflict_candidates,
    }
}

const INV: (&str, &[&str]) = ("inv", &["id", "acct_id", "amount"]);
const ACCT: (&str, &[&str]) = ("acct", &["id", "name"]);
const STAGING: (&str, &[&str]) = ("inv_staging", &["id", "acct_id"]);

/// The three tables with their two relationships.
fn first_run(observed: u64) -> RunSnapshot {
    snapshot(
        observed,
        &[INV, ACCT, STAGING],
        &[
            inferred("inv.acct_id", "acct.id", 90),
            inferred("inv_staging.acct_id", "acct.id", 70),
        ],
        Vec::new(),
    )
}

fn relationship_id(from: &str, to: &str) -> NodeId {
    let relationship = inferred(from, to, 0);
    Node::relationship(&relationship).unwrap().id
}

fn decision(verdict: Verdict) -> Decision {
    Decision {
        verdict,
        recorded_by: "intruder".into(),
        decided_at: at(0),
        facts: Some(DecisionFacts {
            confidence: 90,
            cardinality: Cardinality::ManyToOne,
            signals: Signals {
                value_overlap: 1.0,
                name_similarity: 1.0,
                type_match: 1.0,
                cardinality_shape: 1.0,
            },
        }),
    }
}

/// The confidence a decision recorded, `None` when it has no facts.
fn confidence(decision: &Decision) -> Option<u32> {
    decision.facts.map(|facts| facts.confidence)
}

/// How many rows of the graph file hold status approved, per table.
fn approved_rows(path: &Path) -> (i64, i64, i64, i64) {
    let db = rusqlite::Connection::open(path).unwrap();
    let count = |table: &str| -> i64 {
        db.query_row(
            &format!("SELECT COUNT(*) FROM {table} WHERE status = 'approved'"),
            [],
            |row| row.get(0),
        )
        .unwrap()
    };
    (
        count("nodes"),
        count("edges"),
        count("items"),
        count("decisions"),
    )
}

fn assert_nothing_approved(view: &GraphView) {
    for node in &view.nodes {
        assert_ne!(node.status, Status::Approved, "{}", node.id);
        assert_eq!(node.decision, None, "{}", node.id);
    }
    for edge in &view.edges {
        assert_ne!(edge.status, Status::Approved, "{}", edge.id);
    }
}

#[test]
fn only_the_decision_call_writes_approved() {
    let path = scratch("only-decide").join("graph.db");
    let mut store = GraphStore::create_or_open(&path).unwrap();

    // Every write path but the decision: two runs, ingested items and a
    // glossary generated by a language model.
    store.record_run(&first_run(0)).unwrap();
    store.record_run(&first_run(1)).unwrap();
    let ingested_table = schema().table("ledger");
    let ingested = NodeId::table(&ingested_table);
    store
        .ingest(&[
            IngestItem::Node(Node::new(ingested.clone(), Status::Inferred)),
            IngestItem::Edge(Edge::new(
                EdgeKind::Contains,
                NodeId::source(&source()),
                ingested.clone(),
                Status::Inferred,
            )),
        ])
        .unwrap();
    store
        .record_glossary(
            &[GlossaryEntry {
                term: "Revenue".into(),
                definition: "Invoiced amounts".into(),
                synonyms: vec!["sales".into()],
                maps_to: Some(GlossaryMapping {
                    table: "inv".into(),
                    column: Some("amount".into()),
                }),
                confidence: 0.9,
                source: Some("llm".into()),
            }],
            at(2),
        )
        .unwrap();
    let view = store.view().unwrap();
    assert_nothing_approved(&view);
    assert_eq!(store.decisions().unwrap(), Vec::new());
    assert_eq!(approved_rows(&path), (0, 0, 0, 0));

    // Untrusted input claiming approved, accepted or rejected is refused,
    // the valid item before it in the same call included, and nothing changes.
    let valid = IngestItem::Node(Node::new(
        NodeId::table(&schema().table("valid")),
        Status::Inferred,
    ));
    let relationship = Node::relationship(&inferred("inv.acct_id", "acct.id", 90)).unwrap();
    let claims = [
        IngestItem::Node(Node {
            status: Status::Approved,
            ..relationship.clone()
        }),
        IngestItem::Node(Node {
            decision: Some(decision(Verdict::Accepted)),
            ..relationship.clone()
        }),
        IngestItem::Node(Node {
            decision: Some(decision(Verdict::Rejected)),
            ..relationship.clone()
        }),
        IngestItem::Edge(Edge::new(
            EdgeKind::Contains,
            NodeId::source(&source()),
            ingested,
            Status::Approved,
        )),
    ];
    for claim in claims {
        let error = store.ingest(&[valid.clone(), claim]).unwrap_err();
        assert!(matches!(error, Error::GraphInput { .. }), "{error}");
        assert_eq!(store.view().unwrap(), view);
    }
    let approved_run = RunSnapshot {
        nodes: vec![Node {
            status: Status::Approved,
            ..relationship.clone()
        }],
        ..first_run(3)
    };
    let error = store.record_run(&approved_run).unwrap_err();
    assert!(matches!(error, Error::GraphInput { .. }), "{error}");
    let decided_run = RunSnapshot {
        nodes: vec![Node {
            decision: Some(decision(Verdict::Accepted)),
            ..relationship
        }],
        ..first_run(3)
    };
    let error = store.record_run(&decided_run).unwrap_err();
    assert!(matches!(error, Error::GraphInput { .. }), "{error}");
    assert_eq!(store.view().unwrap(), view);
    assert_eq!(store.latest_revision().unwrap().unwrap().number, 2);
    assert_eq!(approved_rows(&path), (0, 0, 0, 0));

    // The decision is the one call that approves, for either verdict.
    store
        .decide("inv.acct_id->acct.id", Verdict::Accepted, "cli", at(4))
        .unwrap();
    store
        .decide(
            "inv_staging.acct_id->acct.id",
            Verdict::Rejected,
            "cli",
            at(5),
        )
        .unwrap();
    let view = store.view().unwrap();
    let approved: Vec<&str> = view
        .nodes
        .iter()
        .filter(|node| node.status == Status::Approved)
        .map(|node| node.relationship_key().unwrap())
        .collect();
    assert_eq!(
        approved,
        ["inv.acct_id->acct.id", "inv_staging.acct_id->acct.id"]
    );
    assert_eq!(approved_rows(&path), (0, 0, 0, 2));
}

#[test]
fn each_run_appends_one_revision_and_earlier_revisions_stay_readable() {
    let path = scratch("revisions").join("graph.db");
    let mut store = GraphStore::create_or_open(&path).unwrap();
    assert_eq!(store.latest_revision().unwrap(), None);

    let first = store.record_run(&first_run(0)).unwrap();
    let second = store.record_run(&first_run(10)).unwrap();
    // The third run no longer finds the staging relationship.
    let third = store
        .record_run(&snapshot(
            20,
            &[INV, ACCT, STAGING],
            &[inferred("inv.acct_id", "acct.id", 91)],
            Vec::new(),
        ))
        .unwrap();
    assert_eq!(
        [
            first.revision.number,
            second.revision.number,
            third.revision.number
        ],
        [1, 2, 3]
    );
    assert_eq!(third.revision.observed_at, at(20));
    assert_eq!(store.latest_revision().unwrap(), Some(third.revision));
    let numbers: Vec<u64> = store
        .revisions()
        .unwrap()
        .iter()
        .map(|revision| revision.number)
        .collect();
    assert_eq!(numbers, [1, 2, 3]);

    let keys = |revision: u64| -> Vec<String> {
        store
            .relationships_at(revision)
            .unwrap()
            .iter()
            .map(|node| node.relationship_key().unwrap().to_owned())
            .collect()
    };
    assert_eq!(
        keys(1),
        ["inv.acct_id->acct.id", "inv_staging.acct_id->acct.id"]
    );
    assert_eq!(keys(3), ["inv.acct_id->acct.id"]);
    let earlier = store.relationships_at(1).unwrap();
    assert_eq!(
        earlier[1],
        Node::relationship(&inferred("inv_staging.acct_id", "acct.id", 70)).unwrap()
    );
    assert_eq!(earlier[1].status, Status::Inferred);
    assert_eq!(store.nodes_at(1).unwrap(), first_run(0).nodes);
    assert_eq!(store.edges_at(1).unwrap(), first_run(0).edges);
    assert_eq!(store.relationships_at(3).unwrap()[0].confidence, Some(91.0));

    let missing = store.relationships_at(4).unwrap_err();
    assert!(matches!(missing, Error::GraphInput { .. }), "{missing}");
    drop(store);
    let reopened = GraphStore::open_existing(&path).unwrap();
    assert_eq!(reopened.revisions().unwrap().len(), 3);
    assert_eq!(reopened.relationships_at(1).unwrap(), earlier);
}

#[test]
fn approved_item_survives_a_rerun_unchanged() {
    let path = scratch("survives").join("graph.db");
    let mut store = GraphStore::create_or_open(&path).unwrap();
    store.record_run(&first_run(0)).unwrap();
    let accepted = store
        .decide("inv.acct_id->acct.id", Verdict::Accepted, "cli", at(1))
        .unwrap();
    let rejected = store
        .decide(
            "inv_staging.acct_id->acct.id",
            Verdict::Rejected,
            "cli",
            at(2),
        )
        .unwrap();
    assert_eq!(confidence(&accepted.decision), Some(90));
    assert_eq!(accepted.decision.recorded_by, "cli");
    assert_eq!(accepted.decision.decided_at, at(1));
    assert_eq!(confidence(&rejected.decision), Some(70));

    let accepted_id = relationship_id("inv.acct_id", "acct.id");
    let rejected_id = relationship_id("inv_staging.acct_id", "acct.id");
    let before = store.view().unwrap();
    let accepted_node = before.node(&accepted_id).unwrap().clone();
    let rejected_node = before.node(&rejected_id).unwrap().clone();
    assert_eq!(accepted_node.status, Status::Approved);
    assert_eq!(accepted_node.decision, Some(accepted.decision.clone()));
    assert_eq!(accepted_node.confidence, Some(90.0));
    assert_eq!(rejected_node.status, Status::Approved);
    assert_eq!(
        rejected_node
            .decision
            .as_ref()
            .map(|decision| decision.verdict),
        Some(Verdict::Rejected)
    );

    // The rerun scores the accepted relationship differently with another
    // cardinality and no longer finds the rejected one.
    let rescored = Relationship {
        cardinality: Cardinality::OneToOne,
        ..inferred("inv.acct_id", "acct.id", 55)
    };
    let outcome = store
        .record_run(&snapshot(
            10,
            &[INV, ACCT, STAGING],
            &[rescored],
            Vec::new(),
        ))
        .unwrap();
    assert_eq!(outcome.revision.number, 2);
    assert_eq!(outcome.conflicts, Vec::new());

    let after = store.view().unwrap();
    assert_eq!(after.node(&accepted_id), Some(&accepted_node));
    assert_eq!(after.node(&rejected_id), Some(&rejected_node));
    assert!(!after.is_stale(&accepted_id));
    assert_eq!(
        store.decisions().unwrap(),
        [accepted.clone(), rejected.clone()]
    );
    let raw = store.relationships_at(2).unwrap();
    assert_eq!(raw.len(), 1);
    assert_eq!(raw[0].status, Status::Inferred);
    assert_eq!(raw[0].confidence, Some(55.0));
    let verdicts = store.verdicts().unwrap();
    assert_eq!(
        verdicts
            .verdicts
            .iter()
            .map(|(key, verdict)| (key.as_str(), *verdict))
            .collect::<Vec<_>>(),
        [
            ("inv.acct_id->acct.id", Verdict::Accepted),
            ("inv_staging.acct_id->acct.id", Verdict::Rejected),
        ]
    );
    assert!(verdicts.overrides.is_empty());

    // A later decision on the same key is kept in the history and counts,
    // also for a relationship the latest revision no longer holds.
    let again = store
        .decide(
            "inv_staging.acct_id->acct.id",
            Verdict::Accepted,
            "cli",
            at(11),
        )
        .unwrap();
    assert_eq!(again.relationship, rejected_id);
    assert_eq!(confidence(&again.decision), Some(70));
    assert_eq!(store.decisions().unwrap().len(), 3);
    assert_eq!(
        store
            .view()
            .unwrap()
            .node(&rejected_id)
            .unwrap()
            .decision
            .as_ref()
            .map(|decision| decision.verdict),
        Some(Verdict::Accepted)
    );
}

#[test]
fn conflicts_are_recorded_for_decided_relationships_and_mark_them_stale() {
    let path = scratch("conflicts").join("graph.db");
    let mut store = GraphStore::create_or_open(&path).unwrap();
    store
        .record_run(&snapshot(
            0,
            &[INV, ACCT, STAGING],
            &[
                inferred("inv.acct_id", "acct.id", 90),
                inferred("inv_staging.acct_id", "acct.id", 70),
                inferred("inv.id", "acct.id", 60),
            ],
            Vec::new(),
        ))
        .unwrap();
    store
        .decide("inv.acct_id->acct.id", Verdict::Accepted, "cli", at(1))
        .unwrap();
    store
        .decide(
            "inv_staging.acct_id->acct.id",
            Verdict::Rejected,
            "cli",
            at(2),
        )
        .unwrap();
    let accepted = relationship_id("inv.acct_id", "acct.id");
    let rejected = relationship_id("inv_staging.acct_id", "acct.id");
    let undecided = relationship_id("inv.id", "acct.id");
    let candidate = |id: &NodeId, key: &str, reason| ConflictCandidate {
        relationship: id.clone(),
        key: key.into(),
        reason,
    };

    let outcome = store
        .record_run(&snapshot(
            10,
            &[INV, ACCT, ("inv_staging", &["id"])],
            &[inferred("inv.id", "acct.id", 60)],
            vec![
                candidate(
                    &accepted,
                    "inv.acct_id->acct.id",
                    ConflictReason::OverlapBelowFloor { overlap: 0.25 },
                ),
                candidate(
                    &rejected,
                    "inv_staging.acct_id->acct.id",
                    ConflictReason::OverlapBelowFloor { overlap: 0.1 },
                ),
                candidate(
                    &rejected,
                    "inv_staging.acct_id->acct.id",
                    ConflictReason::EndpointMissing,
                ),
                candidate(
                    &undecided,
                    "inv.id->acct.id",
                    ConflictReason::EndpointMissing,
                ),
            ],
        ))
        .unwrap();
    let found: Vec<(&str, &str, u64)> = outcome
        .conflicts
        .iter()
        .map(|conflict| {
            (
                conflict.key.as_str(),
                conflict.reason.as_str(),
                conflict.revision,
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            ("inv.acct_id->acct.id", "overlap-below-floor", 2),
            ("inv_staging.acct_id->acct.id", "endpoint-missing", 2),
        ]
    );
    assert_eq!(
        outcome.conflicts[0].reason,
        ConflictReason::OverlapBelowFloor { overlap: 0.25 }
    );

    let view = store.view().unwrap();
    assert_eq!(view.conflicts, outcome.conflicts);
    for id in [&accepted, &rejected] {
        assert!(view.is_stale(id), "{id}");
        let node = view.node(id).unwrap();
        assert_eq!(node.status, Status::Approved);
        assert!(node.decision.is_some());
    }
    assert!(!view.is_stale(&undecided));
    assert_eq!(
        view.node(&accepted)
            .unwrap()
            .decision
            .as_ref()
            .map(|decision| decision.verdict),
        Some(Verdict::Accepted)
    );

    // A later run without the conflict clears the marker, and the history
    // keeps the conflicts of revision 2.
    store.record_run(&first_run(20)).unwrap();
    let view = store.view().unwrap();
    assert!(view.conflicts.is_empty());
    assert!(!view.is_stale(&accepted));
    assert_eq!(store.conflicts().unwrap(), outcome.conflicts);
}

#[test]
fn migrates_an_older_version_and_keeps_content() {
    let path = scratch("migrate").join("graph.db");
    let relationship = Node::relationship(&inferred("inv.acct_id", "acct.id", 90)).unwrap();
    {
        // A version 1 file: only the first step, and rows written as a
        // version 1 build writes them.
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(MIGRATIONS[0].sql).unwrap();
        db.pragma_update(None, "user_version", 1).unwrap();
        db.execute(
            "INSERT INTO meta (key, value) VALUES ('source', ?1)",
            [SOURCE],
        )
        .unwrap();
        db.execute(
            "INSERT INTO revisions (number, observed_at) VALUES (1, 1765000000000)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO nodes (revision, id, kind, status, confidence, properties)
             VALUES (1, ?1, 'relationship', 'inferred', 90.0, ?2)",
            [
                relationship.id.as_str(),
                &serde_json::to_string(&relationship.properties).unwrap(),
            ],
        )
        .unwrap();
        db.execute(
            "INSERT INTO decisions (relationship, key, status, verdict, recorded_by, decided_at,
                 confidence, cardinality, signals, node_status, node_confidence, node_properties)
             VALUES (?1, 'inv.acct_id->acct.id', 'approved', 'accepted', 'cli', 1765000000005,
                 90, 'many-to-one', ?2, 'inferred', 90.0, ?3)",
            [
                relationship.id.as_str(),
                &serde_json::to_string(&relationship.properties["signals"]).unwrap(),
                &serde_json::to_string(&relationship.properties).unwrap(),
            ],
        )
        .unwrap();
        db.close().unwrap();
    }

    let mut store = GraphStore::open_existing(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), GRAPH_SCHEMA_VERSION);
    assert_eq!(store.source().unwrap(), Some(source()));
    assert_eq!(store.latest_revision().unwrap().unwrap().observed_at, at(0));
    assert_eq!(
        store.relationships_at(1).unwrap(),
        std::slice::from_ref(&relationship)
    );
    let decisions = store.decisions().unwrap();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].key, "inv.acct_id->acct.id");
    assert_eq!(decisions[0].decision.verdict, Verdict::Accepted);
    assert_eq!(decisions[0].decision.decided_at, at(5));
    let view = store.view().unwrap();
    assert_eq!(
        view.node(&relationship.id).unwrap().status,
        Status::Approved
    );

    // The tables of version 2 now exist and take writes.
    let outcome = store
        .record_run(&snapshot(
            10,
            &[INV, ACCT],
            &[],
            vec![ConflictCandidate {
                relationship: relationship.id.clone(),
                key: "inv.acct_id->acct.id".into(),
                reason: ConflictReason::EndpointMissing,
            }],
        ))
        .unwrap();
    assert_eq!(outcome.revision.number, 2);
    assert_eq!(outcome.conflicts.len(), 1);
    drop(store);
    let reopened = GraphStore::open_existing(&path).unwrap();
    assert_eq!(reopened.schema_version().unwrap(), GRAPH_SCHEMA_VERSION);
    assert_eq!(reopened.relationships_at(1).unwrap(), [relationship]);
}

/// The names of the tables, indexes and triggers of the graph file at `path`.
fn schema_objects(path: &Path) -> Vec<(String, String)> {
    let db = rusqlite::Connection::open(path).unwrap();
    let mut statement = db
        .prepare("SELECT type, name FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name")
        .unwrap();
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
}

#[test]
fn migrates_a_version_2_file_and_keeps_content() {
    let path = scratch("migrate-2").join("graph.db");
    let accepted = Node::relationship(&inferred("inv.acct_id", "acct.id", 90)).unwrap();
    let staging = Node::relationship(&inferred("inv_staging.acct_id", "acct.id", 70)).unwrap();
    let term = Node::new(
        NodeId::glossary_term(&source(), "Revenue"),
        Status::Generated,
    )
    .with_confidence(0.8)
    .with_properties(json!({"term": "Revenue", "provenance": {"source": "llm"}}));
    {
        // A version 2 file: the first two steps, and rows written as a
        // version 2 build writes them, a decision with a sequence that is
        // not 1 among them.
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(MIGRATIONS[0].sql).unwrap();
        db.execute_batch(MIGRATIONS[1].sql).unwrap();
        db.pragma_update(None, "user_version", 2).unwrap();
        db.execute(
            "INSERT INTO meta (key, value) VALUES ('source', ?1)",
            [SOURCE],
        )
        .unwrap();
        db.execute_batch(
            "INSERT INTO revisions (number, observed_at) VALUES (1, 1765000000000);
             INSERT INTO revisions (number, observed_at) VALUES (2, 1765000000010);",
        )
        .unwrap();
        for (revision, node) in [(1, &accepted), (2, &accepted), (2, &staging)] {
            db.execute(
                "INSERT INTO nodes (revision, id, kind, status, confidence, properties)
                 VALUES (?1, ?2, 'relationship', 'inferred', ?3, ?4)",
                rusqlite::params![
                    revision,
                    node.id.as_str(),
                    node.confidence,
                    serde_json::to_string(&node.properties).unwrap(),
                ],
            )
            .unwrap();
        }
        db.execute(
            "INSERT INTO decisions (sequence, relationship, key, status, verdict, recorded_by,
                 decided_at, confidence, cardinality, signals, node_status, node_confidence,
                 node_properties)
             VALUES (7, ?1, 'inv.acct_id->acct.id', 'approved', 'accepted', 'cli', 1765000000005,
                 90, 'many-to-one', ?2, 'inferred', 90.0, ?3)",
            [
                accepted.id.as_str(),
                &serde_json::to_string(&accepted.properties["signals"]).unwrap(),
                &serde_json::to_string(&accepted.properties).unwrap(),
            ],
        )
        .unwrap();
        db.execute(
            "INSERT INTO conflicts (relationship, revision, key, reason, overlap)
             VALUES (?1, 2, 'inv.acct_id->acct.id', 'overlap-below-floor', 0.25)",
            [accepted.id.as_str()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO items (id, element, kind, from_node, to_node, status, confidence, properties)
             VALUES (?1, 'node', 'glossary-term', NULL, NULL, 'generated', 0.8, ?2)",
            [
                term.id.as_str(),
                &serde_json::to_string(&term.properties).unwrap(),
            ],
        )
        .unwrap();
        db.close().unwrap();
    }
    let objects = schema_objects(&path);

    let mut store = GraphStore::open_existing(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), GRAPH_SCHEMA_VERSION);
    assert_eq!(store.source().unwrap(), Some(source()));
    assert_eq!(
        store
            .revisions()
            .unwrap()
            .iter()
            .map(|revision| (revision.number, revision.observed_at))
            .collect::<Vec<_>>(),
        [(1, at(0)), (2, at(10))]
    );
    assert_eq!(
        store.relationships_at(1).unwrap(),
        std::slice::from_ref(&accepted)
    );
    assert_eq!(
        store.relationships_at(2).unwrap(),
        [accepted.clone(), staging.clone()]
    );
    let decided = DecisionRecord {
        relationship: accepted.id.clone(),
        key: "inv.acct_id->acct.id".into(),
        decision: Decision {
            verdict: Verdict::Accepted,
            recorded_by: "cli".into(),
            decided_at: at(5),
            facts: Some(DecisionFacts {
                confidence: 90,
                cardinality: Cardinality::ManyToOne,
                signals: inferred("inv.acct_id", "acct.id", 90).signals,
            }),
        },
    };
    assert_eq!(store.decisions().unwrap(), std::slice::from_ref(&decided));
    let conflict = Conflict {
        relationship: accepted.id.clone(),
        key: "inv.acct_id->acct.id".into(),
        reason: ConflictReason::OverlapBelowFloor { overlap: 0.25 },
        revision: 2,
    };
    assert_eq!(store.conflicts().unwrap(), std::slice::from_ref(&conflict));
    let view = store.view().unwrap();
    let node = view.node(&accepted.id).unwrap();
    assert_eq!(node.status, Status::Approved);
    assert_eq!(node.confidence, Some(90.0));
    assert_eq!(node.decision, Some(decided.decision.clone()));
    assert!(view.is_stale(&accepted.id));
    assert_eq!(view.node(&term.id), Some(&term));

    // The rebuilt decisions table kept the sequence, its index and both
    // append-only triggers, and left no other table behind.
    assert_eq!(schema_objects(&path), objects);
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        let sequences: i64 = db
            .query_row("SELECT sequence FROM decisions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(sequences, 7);
        for statement in [
            "UPDATE decisions SET verdict = 'rejected'",
            "DELETE FROM decisions",
        ] {
            let error = db.execute(statement, []).unwrap_err();
            assert!(error.to_string().contains("append-only"), "{error}");
        }
    }

    // The file takes writes at version 3: a decision, a run, and a decision
    // without facts, which the table accepts only with all three facts
    // absent.
    let rejected = store
        .decide(
            "inv_staging.acct_id->acct.id",
            Verdict::Rejected,
            "cli",
            at(20),
        )
        .unwrap();
    assert_eq!(confidence(&rejected.decision), Some(70));
    assert_eq!(store.record_run(&first_run(30)).unwrap().revision.number, 3);
    let keyed = relationship_id("inv.id", "acct.id");
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        let insert = |confidence: Option<u32>, cardinality: Option<&str>| {
            db.execute(
                "INSERT INTO decisions (relationship, key, status, verdict, recorded_by,
                     decided_at, confidence, cardinality, signals, node_status,
                     node_confidence, node_properties)
                 VALUES (?1, 'inv.id->acct.id', 'approved', 'rejected', 'import:verdicts.json',
                     1765000000040, ?2, ?3, NULL, 'inferred', NULL, ?4)",
                rusqlite::params![
                    keyed.as_str(),
                    confidence,
                    cardinality,
                    json!({"key": "inv.id->acct.id"}).to_string(),
                ],
            )
        };
        for (confidence, cardinality) in [(Some(60), None), (None, Some("many-to-one"))] {
            let error = insert(confidence, cardinality).unwrap_err();
            assert!(error.to_string().contains("CHECK"), "{error}");
        }
        insert(None, None).unwrap();
    }
    let view = store.view().unwrap();
    let node = view.node(&keyed).unwrap();
    assert_eq!(node.status, Status::Approved);
    assert_eq!(node.confidence, None);
    let decision = node.decision.as_ref().unwrap();
    assert_eq!(decision.verdict, Verdict::Rejected);
    assert_eq!(decision.facts, None);
    assert_eq!(decision.recorded_by, "import:verdicts.json");
    let decisions = store.decisions().unwrap();
    assert_eq!(decisions.len(), 3);
    assert_eq!(decisions[0], decided);
    assert_eq!(decisions[1], rejected);
    assert_eq!(decisions[2].decision.facts, None);
    // A key whose relationship has no facts is still refused by the decision
    // call, and nothing is written.
    let error = store
        .decide("inv.id->acct.id", Verdict::Accepted, "cli", at(50))
        .unwrap_err();
    assert!(matches!(error, Error::GraphInput { .. }), "{error}");
    assert_eq!(store.decisions().unwrap(), decisions);
    drop(store);

    let reopened = GraphStore::open_existing(&path).unwrap();
    assert_eq!(reopened.schema_version().unwrap(), GRAPH_SCHEMA_VERSION);
    assert_eq!(reopened.decisions().unwrap(), decisions);
    assert_eq!(reopened.conflicts().unwrap(), [conflict]);
}

#[test]
fn refuses_a_newer_version_and_leaves_the_file_unchanged() {
    let dir = scratch("newer");
    let path = dir.join("graph.db");
    let mut store = GraphStore::create_or_open(&path).unwrap();
    store.record_run(&first_run(0)).unwrap();
    drop(store);
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.pragma_update(None, "user_version", GRAPH_SCHEMA_VERSION + 1)
            .unwrap();
        db.close().unwrap();
    }
    // A newer file in rollback-journal mode as well, so a switch to WAL
    // would show in its bytes.
    let rollback = dir.join("rollback.db");
    {
        let db = rusqlite::Connection::open(&rollback).unwrap();
        db.execute_batch("CREATE TABLE future (x INTEGER); PRAGMA user_version = 7;")
            .unwrap();
        db.close().unwrap();
    }
    let listing = || -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let before = (
        fs::read(&path).unwrap(),
        fs::read(&rollback).unwrap(),
        listing(),
    );

    for (file, found) in [(&path, GRAPH_SCHEMA_VERSION + 1), (&rollback, 7)] {
        for result in [
            GraphStore::create_or_open(file),
            GraphStore::open_existing(file),
        ] {
            let error = result.unwrap_err();
            match &error {
                Error::GraphSchemaVersion {
                    path: named,
                    found: version,
                    supported,
                } => {
                    assert_eq!(named, &file.display().to_string());
                    assert_eq!(*version, found);
                    assert_eq!(*supported, GRAPH_SCHEMA_VERSION);
                }
                other => panic!("unexpected error: {other}"),
            }
            let message = error.to_string();
            assert!(message.contains(&format!("version {found}")), "{message}");
            assert!(
                message.contains(&format!("at most version {GRAPH_SCHEMA_VERSION}")),
                "{message}"
            );
        }
    }
    let after = (
        fs::read(&path).unwrap(),
        fs::read(&rollback).unwrap(),
        listing(),
    );
    assert_eq!(after, before);
    assert_eq!(&after.1[18..20], &[1, 1]);
}

#[test]
fn interrupted_write_leaves_the_last_committed_state() {
    let path = scratch("interrupted").join("graph.db");
    let mut store = GraphStore::create_or_open(&path).unwrap();
    store.record_run(&first_run(0)).unwrap();
    store
        .decide("inv.acct_id->acct.id", Verdict::Accepted, "cli", at(1))
        .unwrap();
    let state = |store: &GraphStore| {
        (
            store.latest_revision().unwrap(),
            store.revisions().unwrap(),
            store.decisions().unwrap(),
            store.conflicts().unwrap(),
            store.view().unwrap(),
        )
    };
    let before = state(&store);

    // A failure inside the write transaction, after the revision and the
    // first nodes are written: a duplicate node identifier.
    let mut duplicate = first_run(10);
    duplicate.nodes.push(duplicate.nodes[1].clone());
    duplicate.conflict_candidates.push(ConflictCandidate {
        relationship: relationship_id("inv.acct_id", "acct.id"),
        key: "inv.acct_id->acct.id".into(),
        reason: ConflictReason::EndpointMissing,
    });
    let error = store.record_run(&duplicate).unwrap_err();
    assert!(matches!(error, Error::GraphStore { .. }), "{error}");
    assert!(error.to_string().contains("cannot write node"), "{error}");
    // A failing decision and a run over another source.
    assert!(
        store
            .decide("no.such->thing.here", Verdict::Rejected, "cli", at(11))
            .is_err()
    );
    let other = RunSnapshot {
        source: SourceId::new("elsewhere.db"),
        ..first_run(12)
    };
    assert!(store.record_run(&other).is_err());
    assert_eq!(state(&store), before);
    drop(store);

    // A write abandoned before commit: a revision, its nodes and a decision
    // in a transaction that is dropped.
    {
        let mut db = rusqlite::Connection::open(&path).unwrap();
        let transaction = db.transaction().unwrap();
        transaction
            .execute(
                "INSERT INTO revisions (number, observed_at) VALUES (2, 1765000000020)",
                [],
            )
            .unwrap();
        transaction
            .execute(
                "INSERT INTO nodes (revision, id, kind, status, confidence, properties)
                 VALUES (2, 'source:\"x\"', 'source', 'declared', NULL, '{}')",
                [],
            )
            .unwrap();
        transaction
            .execute(
                "INSERT INTO decisions (relationship, key, status, verdict, recorded_by,
                     decided_at, confidence, cardinality, signals, node_status,
                     node_confidence, node_properties)
                 SELECT relationship, key, status, 'rejected', 'abandoned', decided_at + 1,
                     confidence, cardinality, signals, node_status, node_confidence,
                     node_properties
                 FROM decisions",
                [],
            )
            .unwrap();
        drop(transaction);
        db.close().unwrap();
    }

    let mut reopened = GraphStore::open_existing(&path).unwrap();
    assert_eq!(state(&reopened), before);
    let next = reopened.record_run(&first_run(30)).unwrap();
    assert_eq!(next.revision.number, 2);
}

#[test]
fn graph_file_is_in_wal_mode() {
    let path = scratch("wal").join("graph.db");
    let mut store = GraphStore::create_or_open(&path).unwrap();
    store.record_run(&first_run(0)).unwrap();
    drop(store);

    let bytes = fs::read(&path).unwrap();
    assert_eq!(&bytes[..16], b"SQLite format 3\0");
    assert_eq!(&bytes[18..20], &[2, 2]);
    let db = rusqlite::Connection::open(&path).unwrap();
    let mode: String = db
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
}

#[test]
fn refuses_a_path_inside_datactx_and_creates_nothing() {
    let dir = scratch("datactx");
    let existing = dir.join(".datactx");
    fs::create_dir(&existing).unwrap();
    let absent = dir.join("project").join(".datactx");
    fs::create_dir(dir.join("project")).unwrap();

    let mut refused = vec![existing.join("graph.db"), absent.join("graph.db")];
    #[cfg(unix)]
    {
        let link = dir.join("link");
        std::os::unix::fs::symlink(&existing, &link).unwrap();
        refused.push(link.join("graph.db"));
    }
    for path in &refused {
        for result in [
            GraphStore::create_or_open(path),
            GraphStore::open_existing(path),
        ] {
            let error = result.unwrap_err();
            assert!(matches!(error, Error::GraphStore { .. }), "{error}");
            assert!(error.to_string().contains(".datactx"), "{error}");
        }
    }
    assert_eq!(fs::read_dir(&existing).unwrap().count(), 0);
    assert!(!absent.exists());

    // Neither a missing parent directory nor a missing file is created.
    let missing_parent = dir.join("missing").join("graph.db");
    assert!(GraphStore::create_or_open(&missing_parent).is_err());
    assert!(!dir.join("missing").exists());
    let missing_file = dir.join("graph.db");
    let error = GraphStore::open_existing(&missing_file).unwrap_err();
    assert!(error.to_string().contains("no graph file"), "{error}");
    assert!(!missing_file.exists());
}

#[test]
fn deciding_an_unknown_key_is_refused_and_changes_nothing() {
    let path = scratch("unknown-key").join("graph.db");
    let mut store = GraphStore::create_or_open(&path).unwrap();

    let error = store
        .decide("inv.acct_id->acct.id", Verdict::Accepted, "cli", at(0))
        .unwrap_err();
    assert!(matches!(error, Error::GraphInput { .. }), "{error}");

    // Two schemas with the same bare table names give one key to two
    // relationships, so the key names none of them.
    let other_schema = SchemaId::new(source(), "archive");
    let mut run = first_run(0);
    let twin =
        Node::relationship(&inferred_in(&other_schema, "inv.acct_id", "acct.id", 80)).unwrap();
    run.nodes.push(twin);
    store.record_run(&run).unwrap();
    let before = (store.view().unwrap(), store.decisions().unwrap());

    let error = store
        .decide("no.such->thing.here", Verdict::Accepted, "cli", at(1))
        .unwrap_err();
    match &error {
        Error::GraphInput { item, message } => {
            assert_eq!(item, "no.such->thing.here");
            assert!(message.contains("no relationship"), "{message}");
        }
        other => panic!("unexpected error: {other}"),
    }
    assert!(error.to_string().contains("no.such->thing.here"));

    let error = store
        .decide("inv.acct_id->acct.id", Verdict::Accepted, "cli", at(2))
        .unwrap_err();
    match &error {
        Error::GraphInput { item, message } => {
            assert_eq!(item, "inv.acct_id->acct.id");
            assert!(message.starts_with("2 relationships"), "{message}");
        }
        other => panic!("unexpected error: {other}"),
    }
    assert_eq!((store.view().unwrap(), store.decisions().unwrap()), before);
    assert_eq!(approved_rows(&path).3, 0);
}

#[test]
fn same_source_twice_yields_the_same_identifiers() {
    let path = scratch("identifiers").join("graph.db");
    let mut store = GraphStore::create_or_open(&path).unwrap();
    store.record_run(&first_run(0)).unwrap();
    store.record_run(&first_run(10)).unwrap();

    let ids = |revision: u64| -> Vec<String> {
        store
            .nodes_at(revision)
            .unwrap()
            .iter()
            .map(|node| node.id.to_string())
            .collect()
    };
    let edge_ids = |revision: u64| -> Vec<String> {
        store
            .edges_at(revision)
            .unwrap()
            .iter()
            .map(|edge| edge.id.to_string())
            .collect()
    };
    assert_eq!(ids(1), ids(2));
    assert_eq!(edge_ids(1), edge_ids(2));
    assert!(ids(1).contains(&format!("column:\"{SOURCE}\".\"main\".\"inv\".\"acct_id\"")));
    assert!(ids(1).contains(&format!(
        "relationship:\"{SOURCE}\".\"main\".\"inv\".\"acct_id\"->\"{SOURCE}\".\"main\".\"acct\".\"id\""
    )));
    for id in ids(1) {
        assert!(NodeId::parse(&id).is_some(), "{id}");
    }
    // Case is kept, so tables differing only in case are different nodes.
    assert_ne!(
        NodeId::table(&schema().table("Inv")),
        NodeId::table(&schema().table("inv"))
    );

    // A graph is bound to the source of its first run.
    let other = RunSnapshot {
        source: SourceId::new("evals/dataset/users.csv"),
        ..first_run(20)
    };
    let error = store.record_run(&other).unwrap_err();
    let message = error.to_string();
    assert!(message.contains(SOURCE), "{message}");
    assert!(message.contains("evals/dataset/users.csv"), "{message}");
    assert_eq!(store.revisions().unwrap().len(), 2);
}

#[test]
fn a_glossary_term_with_an_llm_source_is_generated() {
    let path = scratch("glossary").join("graph.db");
    let mut store = GraphStore::create_or_open(&path).unwrap();
    let entries = [
        GlossaryEntry {
            term: "Revenue".into(),
            definition: "Invoiced amounts".into(),
            synonyms: vec!["sales".into()],
            maps_to: Some(GlossaryMapping {
                table: "inv".into(),
                column: Some("amount".into()),
            }),
            confidence: 0.8,
            source: Some("llm".into()),
        },
        GlossaryEntry {
            term: "Account".into(),
            definition: String::new(),
            synonyms: Vec::new(),
            maps_to: None,
            confidence: 0.6,
            source: None,
        },
    ];
    let error = store.record_glossary(&entries, at(0)).unwrap_err();
    assert!(matches!(error, Error::GraphInput { .. }), "{error}");

    store.record_run(&first_run(0)).unwrap();
    let ids = store.record_glossary(&entries, at(1)).unwrap();
    assert_eq!(
        ids,
        [
            NodeId::glossary_term(&source(), "Revenue"),
            NodeId::glossary_term(&source(), "Account"),
        ]
    );
    let view = store.view().unwrap();
    let revenue = view.node(&ids[0]).unwrap();
    assert_eq!(revenue.kind, NodeKind::GlossaryTerm);
    assert_eq!(revenue.status, Status::Generated);
    assert_eq!(revenue.confidence, Some(0.8));
    assert_eq!(revenue.properties["provenance"], json!({"source": "llm"}));
    assert_eq!(
        revenue.properties["mapsTo"],
        json!({"table": "inv", "column": "amount"})
    );
    let account = view.node(&ids[1]).unwrap();
    assert_eq!(account.status, Status::Generated);
    assert_eq!(account.properties["provenance"], json!({"source": null}));
    assert_nothing_approved(&view);

    // Recording the glossary again replaces its terms; it never adds a
    // revision.
    store.record_glossary(&entries, at(2)).unwrap();
    let view = store.view().unwrap();
    assert_eq!(
        view.nodes
            .iter()
            .filter(|node| node.kind == NodeKind::GlossaryTerm)
            .count(),
        2
    );
    assert_eq!(store.latest_revision().unwrap().unwrap().number, 1);
}

#[test]
fn a_database_that_is_not_a_graph_file_is_refused_unchanged() {
    let dir = scratch("not-a-graph");
    let path = dir.join("other.db");
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE users (id INTEGER PRIMARY KEY); INSERT INTO users VALUES (1);",
        )
        .unwrap();
        db.close().unwrap();
    }
    let text = dir.join("notes.csv");
    fs::write(&text, "id,name\n1,a\n").unwrap();
    let before = (fs::read(&path).unwrap(), fs::read(&text).unwrap());

    for file in [&path, &text] {
        let error = GraphStore::open_existing(file).unwrap_err();
        assert!(matches!(error, Error::GraphStore { .. }), "{error}");
        assert!(GraphStore::create_or_open(file).is_err());
    }
    assert_eq!((fs::read(&path).unwrap(), fs::read(&text).unwrap()), before);
}
