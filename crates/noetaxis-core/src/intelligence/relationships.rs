//! Relationship discovery: foreign-key edges inferred between profiled tables.
//!
//! A port of the TypeScript implementation's
//! `src/core/discovery/relationships.ts`, with the same candidate order, pruning,
//! floors, best-target selection and dedupe; the error rule is documented on the
//! [`intelligence`](super) module.

use std::collections::HashMap;
use std::fmt;

use super::profile::{ColumnProfile, TableProfile};
use super::signals::{
    NAME_SIMILARITY_FLOOR, OVERLAP_FLOOR, STRONG_NAME_SIMILARITY, Signals, cardinality_shape_score,
    confidence, is_id_like, is_type_compatible, kind_match_score, name_similarity,
    type_match_score,
};
use super::sql;
use crate::connector::Connection;
use crate::error::Result;
use crate::ident::TableId;
use crate::stream::QueryOptions;

/// The minimum confidence for an edge to be reported.
pub const CONFIDENCE_FLOOR: u32 = 50;

/// One end of a relationship: a column of a table.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Endpoint {
    /// The table, with its schema.
    pub table: TableId,
    /// The column name.
    pub column: String,
}

impl fmt::Display for Endpoint {
    /// `table.column`, with the bare table name.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.table.name(), self.column)
    }
}

/// The cardinality of an inferred relationship.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cardinality {
    /// Many foreign rows reference one key row.
    ManyToOne,
    /// Both columns are unique.
    OneToOne,
}

impl Cardinality {
    /// `many-to-one` or `one-to-one`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ManyToOne => "many-to-one",
            Self::OneToOne => "one-to-one",
        }
    }
}

/// An inferred foreign-key relationship, directed from the referencing column to
/// the referenced key.
#[derive(Debug, Clone, PartialEq)]
pub struct Relationship {
    /// The referencing (foreign) column.
    pub from: Endpoint,
    /// The referenced (key) column.
    pub to: Endpoint,
    /// The confidence from 0 to 100; see [`confidence`].
    pub confidence: u32,
    /// The cardinality.
    pub cardinality: Cardinality,
    /// The signals the confidence is computed from.
    pub signals: Signals,
}

impl Relationship {
    /// The stable, directional key of this relationship; see [`relationship_key`].
    pub fn key(&self) -> String {
        relationship_key(&self.from, &self.to)
    }
}

/// The stable, directional key of a relationship from `from` to `to`:
/// `from_table.from_column->to_table.to_column`, with bare table names.
pub fn relationship_key(from: &Endpoint, to: &Endpoint) -> String {
    format!("{from}->{to}")
}

/// A column is a key candidate when its table has rows, it is unique and it has
/// no NULL.
fn is_key_candidate(column: &ColumnProfile, row_count: u64) -> bool {
    is_unique(column, row_count) && column.null_count == 0
}

/// A column is unique when its table has rows and its distinct count equals the
/// row count.
fn is_unique(column: &ColumnProfile, row_count: u64) -> bool {
    row_count > 0 && column.distinct_count == row_count
}

/// A pair that survived pruning and gets a value-overlap statement.
struct Candidate<'a> {
    key_table: &'a TableProfile,
    key_column: &'a ColumnProfile,
    foreign_table: &'a TableProfile,
    foreign_column: &'a ColumnProfile,
    name_score: f64,
}

/// Infers the foreign-key relationships between `profiles`, measuring value
/// overlap with one statement per candidate pair on `connection` with `options`.
///
/// The result is ordered by confidence descending, then by key ascending.
/// Every error is returned unchanged; see the [`intelligence`](super) module.
pub fn discover_relationships(
    connection: &mut (impl Connection + ?Sized),
    profiles: &[TableProfile],
    options: &QueryOptions,
) -> Result<Vec<Relationship>> {
    let candidates = candidates(profiles);

    let mut edges = Vec::new();
    for candidate in candidates {
        let overlap = measure_overlap(connection, &candidate, options)?;
        if overlap < OVERLAP_FLOOR {
            continue;
        }

        let foreign = candidate.foreign_column;
        let key = candidate.key_column;
        let foreign_unique = is_unique(foreign, candidate.foreign_table.row_count);
        let type_match = match (
            foreign.declared_type.as_deref(),
            key.declared_type.as_deref(),
        ) {
            (Some(foreign_type), Some(key_type)) => {
                type_match_score(foreign_type, key_type, foreign.kind, key.kind)
            }
            _ => kind_match_score(foreign.kind, key.kind),
        };
        let signals = Signals {
            value_overlap: overlap,
            name_similarity: candidate.name_score,
            type_match,
            cardinality_shape: cardinality_shape_score(true, foreign_unique),
        };
        let score = confidence(&signals);
        if score < CONFIDENCE_FLOOR {
            continue;
        }

        edges.push(Relationship {
            from: Endpoint {
                table: candidate.foreign_table.table.clone(),
                column: foreign.name.clone(),
            },
            to: Endpoint {
                table: candidate.key_table.table.clone(),
                column: key.name.clone(),
            },
            confidence: score,
            // The shape is 0.8, one-to-one, exactly when the foreign column is
            // unique, since the key column always is.
            cardinality: if foreign_unique {
                Cardinality::OneToOne
            } else {
                Cardinality::ManyToOne
            },
            signals,
        });
    }

    let mut relationships = dedupe_mirrored(best_per_foreign_column(edges));
    relationships.sort_by(|a, b| {
        b.confidence
            .cmp(&a.confidence)
            .then_with(|| a.key().cmp(&b.key()))
    });
    Ok(relationships)
}

/// The candidate pairs in the order of the loops key table, key column, foreign
/// table, foreign column, pruned by kind, name similarity, and the two rules on
/// surrogate keys and non-id targets.
fn candidates(profiles: &[TableProfile]) -> Vec<Candidate<'_>> {
    let mut candidates = Vec::new();
    for key_table in profiles {
        for key_column in &key_table.columns {
            if !is_key_candidate(key_column, key_table.row_count) {
                continue;
            }
            for foreign_table in profiles {
                if foreign_table.table == key_table.table {
                    continue;
                }
                for foreign_column in &foreign_table.columns {
                    if !is_type_compatible(foreign_column.kind, key_column.kind) {
                        continue;
                    }
                    let name_score = name_similarity(
                        &foreign_column.name,
                        &key_column.name,
                        key_table.table.name(),
                    );
                    if name_score < NAME_SIMILARITY_FLOOR {
                        continue;
                    }
                    // A column that is its own table's surrogate key is a foreign
                    // key only when its name explicitly references the target;
                    // overlapping id ranges otherwise produce false positives.
                    if is_key_candidate(foreign_column, foreign_table.row_count)
                        && name_score < STRONG_NAME_SIMILARITY
                    {
                        continue;
                    }
                    // A unique column that is not named like an id is a credible
                    // target only when the foreign column names it outright, as a
                    // natural key does, so a measure is not mistaken for a key.
                    if !is_id_like(&key_column.name, key_table.table.name())
                        && name_score < STRONG_NAME_SIMILARITY
                    {
                        continue;
                    }
                    candidates.push(Candidate {
                        key_table,
                        key_column,
                        foreign_table,
                        foreign_column,
                        name_score,
                    });
                }
            }
        }
    }
    candidates
}

/// The share of the foreign column's distinct non-null values that are values of
/// the key column, and 0 when the foreign column has no non-null value.
fn measure_overlap(
    connection: &mut (impl Connection + ?Sized),
    candidate: &Candidate<'_>,
    options: &QueryOptions,
) -> Result<f64> {
    let statement = sql::overlap(
        connection.dialect(),
        &candidate.foreign_table.table,
        &candidate.foreign_column.name,
        &candidate.key_table.table,
        &candidate.key_column.name,
    );
    let rows = sql::run(connection, &statement, options)?;
    let row = rows.single(&statement)?;
    let distinct = row.cell(0)?.count()?;
    let matched = row.cell(1)?.count()?;
    Ok(if distinct == 0 {
        0.0
    } else {
        matched as f64 / distinct as f64
    })
}

/// Keeps one edge per foreign column: the one with the highest confidence, then
/// the strictly highest name similarity, and the first one on a full tie.
///
/// Edges keep the position of the first edge of their foreign column.
fn best_per_foreign_column(edges: Vec<Relationship>) -> Vec<Relationship> {
    let mut best: Vec<Relationship> = Vec::new();
    let mut positions: HashMap<Endpoint, usize> = HashMap::new();
    for edge in edges {
        match positions
            .get(&edge.from)
            .and_then(|&index| best.get_mut(index))
        {
            Some(existing) => {
                let better = edge.confidence > existing.confidence
                    || (edge.confidence == existing.confidence
                        && edge.signals.name_similarity > existing.signals.name_similarity);
                if better {
                    *existing = edge;
                }
            }
            None => {
                positions.insert(edge.from.clone(), best.len());
                best.push(edge);
            }
        }
    }
    best
}

/// Of two edges between the same two columns in opposite directions, keeps the
/// one with the higher confidence, and the first one on equal confidence.
fn dedupe_mirrored(edges: Vec<Relationship>) -> Vec<Relationship> {
    let mut kept: Vec<Relationship> = Vec::new();
    let mut positions: HashMap<(Endpoint, Endpoint), usize> = HashMap::new();
    for edge in edges {
        let pair = if edge.from <= edge.to {
            (edge.from.clone(), edge.to.clone())
        } else {
            (edge.to.clone(), edge.from.clone())
        };
        match positions.get(&pair).and_then(|&index| kept.get_mut(index)) {
            Some(existing) => {
                if edge.confidence > existing.confidence {
                    *existing = edge;
                }
            }
            None => {
                positions.insert(pair, kept.len());
                kept.push(edge);
            }
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::super::kind::ColumnKind;
    use super::super::profile::{ColumnExactness, Exactness};
    use super::super::stub::{Failure, StubConnection, batch, int64, metadata};
    use super::*;

    /// A column profile of `kind` and `declared_type` with the given counts.
    fn column(
        name: &str,
        declared_type: &str,
        kind: ColumnKind,
        null_count: u64,
        distinct_count: u64,
    ) -> ColumnProfile {
        ColumnProfile {
            name: name.into(),
            declared_type: Some(declared_type.into()),
            kind,
            null_count,
            null_percent: 0.0,
            distinct_count,
            min: None,
            max: None,
            avg: None,
            top_values: Vec::new(),
            exactness: ColumnExactness::all(Exactness::Exact),
        }
    }

    /// A unique, non-null BIGINT column of a table with `rows` rows.
    fn key(name: &str, rows: u64) -> ColumnProfile {
        column(name, "BIGINT", ColumnKind::Numeric, 0, rows)
    }

    /// A non-unique BIGINT column.
    fn reference(name: &str) -> ColumnProfile {
        column(name, "BIGINT", ColumnKind::Numeric, 0, 2)
    }

    fn table(name: &str, row_count: u64, columns: Vec<ColumnProfile>) -> TableProfile {
        TableProfile {
            table: metadata(name, &[]).id,
            row_count,
            row_count_exactness: Exactness::Exact,
            sample_size: None,
            sampling: None,
            column_count: columns.len(),
            columns,
        }
    }

    /// A column named by its table and column names.
    type Column<'a> = (&'a str, &'a str);

    /// A foreign column, a key column and the `(distinct, matched)` counts the
    /// overlap statement of the pair returns.
    type Overlap<'a> = (Column<'a>, Column<'a>, (i64, i64));

    /// The overlap statement of `foreign` against `key`.
    fn overlap_of(profiles: &[TableProfile], foreign: Column<'_>, key: Column<'_>) -> String {
        let id = |name: &str| {
            profiles
                .iter()
                .find(|profile| profile.table.name() == name)
                .map(|profile| profile.table.clone())
                .unwrap()
        };
        sql::overlap(
            crate::SqlDialect::Generic,
            &id(foreign.0),
            foreign.1,
            &id(key.0),
            key.1,
        )
    }

    /// A connection that answers each listed overlap statement with
    /// `(distinct, matched)`.
    fn answering(profiles: &[TableProfile], overlaps: &[Overlap<'_>]) -> StubConnection {
        overlaps.iter().fold(
            StubConnection::new(Vec::new()),
            |connection, &(foreign, key, (distinct, matched))| {
                connection.answer(
                    overlap_of(profiles, foreign, key),
                    batch(vec![
                        ("distinct_fk", int64(&[distinct])),
                        ("matched_fk", int64(&[matched])),
                    ]),
                )
            },
        )
    }

    fn keys(relationships: &[Relationship]) -> Vec<String> {
        relationships.iter().map(Relationship::key).collect()
    }

    fn endpoint(table_name: &str, column: &str) -> Endpoint {
        Endpoint {
            table: metadata(table_name, &[]).id,
            column: column.into(),
        }
    }

    #[test]
    fn relationship_key_is_directional_and_stable() {
        let payments = endpoint("payments", "user_id");
        let users = endpoint("users", "id");
        let forward = relationship_key(&payments, &users);
        assert_eq!(forward, "payments.user_id->users.id");
        assert_ne!(forward, relationship_key(&users, &payments));
    }

    #[test]
    fn candidates_are_pruned_before_any_overlap_statement() {
        let profiles = vec![
            table("users", 3, vec![key("id", 3)]),
            table(
                "payments",
                4,
                vec![
                    // A surrogate key of its own table with a weak name: pruned.
                    key("id", 4),
                    reference("user_id"),
                    // A date column cannot reference a numeric key: pruned.
                    column("user_signup", "DATE", ColumnKind::Date, 0, 2),
                    // A name with nothing in common: pruned by the floor.
                    reference("amount"),
                ],
            ),
            table(
                "region",
                2,
                vec![column("region_cd", "VARCHAR", ColumnKind::Text, 0, 2)],
            ),
            table(
                "acct",
                5,
                vec![
                    // A non-id key named only weakly (0.7): pruned.
                    column("region_code", "VARCHAR", ColumnKind::Text, 0, 2),
                    // A non-id key named outright: kept.
                    column("region_cd", "VARCHAR", ColumnKind::Text, 0, 2),
                ],
            ),
        ];
        let expected = [
            overlap_of(&profiles, ("payments", "user_id"), ("users", "id")),
            overlap_of(&profiles, ("acct", "region_cd"), ("region", "region_cd")),
        ];
        let mut connection = answering(
            &profiles,
            &[
                (("payments", "user_id"), ("users", "id"), (3, 3)),
                (("acct", "region_cd"), ("region", "region_cd"), (2, 2)),
            ],
        );
        let options = QueryOptions::default().max_rows(std::num::NonZeroUsize::MIN);

        let relationships = discover_relationships(&mut connection, &profiles, &options).unwrap();

        assert_eq!(connection.executed(), expected);
        assert!(
            connection
                .options_seen()
                .iter()
                .all(|seen| *seen == options)
        );
        assert_eq!(
            keys(&relationships),
            [
                "acct.region_cd->region.region_cd",
                "payments.user_id->users.id"
            ]
        );
        for relationship in &relationships {
            assert_eq!(relationship.confidence, 100);
            assert_eq!(relationship.cardinality, Cardinality::ManyToOne);
            assert_eq!(
                relationship.signals,
                Signals {
                    value_overlap: 1.0,
                    name_similarity: 1.0,
                    type_match: 1.0,
                    cardinality_shape: 1.0,
                }
            );
        }
    }

    #[test]
    fn edges_below_the_floors_are_dropped() {
        let profiles = vec![
            table("users", 3, vec![key("id", 3)]),
            table(
                "events",
                10,
                vec![
                    reference("user_id"),
                    reference("users_ref"),
                    reference("user"),
                    column("users_ref_code", "VARCHAR", ColumnKind::Text, 1, 10),
                ],
            ),
        ];
        let mut connection = answering(
            &profiles,
            &[
                // An overlap below 0.5.
                (("events", "user_id"), ("users", "id"), (10, 4)),
                // No non-null value at all: an overlap of 0.
                (("events", "user"), ("users", "id"), (0, 0)),
                // An overlap of exactly 0.5 with a weak name, {users, ref}
                // against {users, id}: 0.275 + 0.0833 + 0.1 + 0.1 rounds to 56,
                // kept.
                (("events", "users_ref"), ("users", "id"), (10, 5)),
                // The same overlap with a weaker name (1/4), a cross-kind type
                // and a one-to-one shape: 0.275 + 0.0625 + 0.04 + 0.08 rounds to
                // 46, below the confidence floor.
                (("events", "users_ref_code"), ("users", "id"), (10, 5)),
            ],
        );
        let relationships =
            discover_relationships(&mut connection, &profiles, &QueryOptions::default()).unwrap();
        assert_eq!(keys(&relationships), ["events.users_ref->users.id"]);
        assert_eq!(relationships[0].confidence, 56);
        assert_eq!(relationships[0].signals.value_overlap, 0.5);
    }

    #[test]
    fn the_best_target_wins_per_foreign_column() {
        // `user` names users.id at 0.9 and logins.user at 1; with overlaps of 0.9
        // and 0.86 both edges have confidence 92, and the higher name similarity
        // wins although it comes second.
        let profiles = vec![
            table("users", 10, vec![key("id", 10)]),
            table("logins", 10, vec![key("user", 10)]),
            table("orders", 50, vec![reference("user")]),
        ];
        let mut connection = answering(
            &profiles,
            &[
                // logins.user names users.id at 0.9, so it is a candidate too.
                (("logins", "user"), ("users", "id"), (10, 0)),
                (("orders", "user"), ("users", "id"), (10, 9)),
                (("orders", "user"), ("logins", "user"), (50, 43)),
            ],
        );
        let relationships =
            discover_relationships(&mut connection, &profiles, &QueryOptions::default()).unwrap();
        assert_eq!(keys(&relationships), ["orders.user->logins.user"]);
        assert_eq!(relationships[0].confidence, 92);

        // A full tie keeps the first target seen, in key table order.
        let profiles = vec![
            table("users", 10, vec![key("id", 10)]),
            table("accounts", 10, vec![key("user_id", 10)]),
            table("events", 50, vec![reference("user_id")]),
        ];
        let mut connection = answering(
            &profiles,
            &[
                // accounts.user_id names users.id outright, so it is a candidate.
                (("accounts", "user_id"), ("users", "id"), (10, 0)),
                (("events", "user_id"), ("users", "id"), (5, 5)),
                (("events", "user_id"), ("accounts", "user_id"), (5, 5)),
            ],
        );
        let relationships =
            discover_relationships(&mut connection, &profiles, &QueryOptions::default()).unwrap();
        assert_eq!(keys(&relationships), ["events.user_id->users.id"]);
        assert_eq!(relationships[0].confidence, 100);
    }

    #[test]
    fn mirrored_one_to_one_edges_are_collapsed() {
        let profiles = vec![
            table("customers", 5, vec![key("customer_id", 5)]),
            table("profiles", 5, vec![key("customer_id", 5)]),
        ];
        let forward = (("profiles", "customer_id"), ("customers", "customer_id"));
        let backward = (("customers", "customer_id"), ("profiles", "customer_id"));

        // The later direction has the higher confidence: it replaces the first.
        let mut connection = answering(
            &profiles,
            &[
                (forward.0, forward.1, (5, 4)),
                (backward.0, backward.1, (5, 5)),
            ],
        );
        let relationships =
            discover_relationships(&mut connection, &profiles, &QueryOptions::default()).unwrap();
        assert_eq!(
            keys(&relationships),
            ["customers.customer_id->profiles.customer_id"]
        );
        assert_eq!(relationships[0].confidence, 98);
        assert_eq!(relationships[0].cardinality, Cardinality::OneToOne);
        assert_eq!(relationships[0].signals.cardinality_shape, 0.8);

        // Equal confidence: the first direction is kept.
        let mut connection = answering(
            &profiles,
            &[
                (forward.0, forward.1, (5, 5)),
                (backward.0, backward.1, (5, 5)),
            ],
        );
        let relationships =
            discover_relationships(&mut connection, &profiles, &QueryOptions::default()).unwrap();
        assert_eq!(
            keys(&relationships),
            ["profiles.customer_id->customers.customer_id"]
        );
    }

    #[test]
    fn relationships_are_ordered_by_confidence_then_key() {
        let profiles = vec![
            table("users", 10, vec![key("id", 10)]),
            table(
                "zeta",
                50,
                vec![
                    reference("user_id"),
                    column("users_ref", "INTEGER", ColumnKind::Numeric, 0, 2),
                ],
            ),
            table("alpha", 50, vec![reference("user_id")]),
        ];
        let mut connection = answering(
            &profiles,
            &[
                (("zeta", "user_id"), ("users", "id"), (5, 5)),
                (("zeta", "users_ref"), ("users", "id"), (5, 4)),
                (("alpha", "user_id"), ("users", "id"), (5, 5)),
            ],
        );
        let relationships =
            discover_relationships(&mut connection, &profiles, &QueryOptions::default()).unwrap();
        assert_eq!(
            keys(&relationships),
            [
                "alpha.user_id->users.id",
                "zeta.user_id->users.id",
                "zeta.users_ref->users.id"
            ]
        );
        assert_eq!(relationships[2].signals.type_match, 0.85);
    }

    #[test]
    fn a_column_without_a_declared_type_is_matched_by_kind() {
        let mut untyped = reference("user_id");
        untyped.declared_type = None;
        let profiles = vec![
            table("users", 10, vec![key("id", 10)]),
            table("events", 50, vec![untyped]),
        ];
        let mut connection = answering(
            &profiles,
            &[(("events", "user_id"), ("users", "id"), (5, 5))],
        );
        let relationships =
            discover_relationships(&mut connection, &profiles, &QueryOptions::default()).unwrap();
        assert_eq!(relationships[0].signals.type_match, 0.85);
    }

    #[test]
    fn every_failure_of_an_overlap_statement_is_returned_unchanged() {
        let profiles = vec![
            table("users", 3, vec![key("id", 3)]),
            table("payments", 4, vec![reference("user_id")]),
            table("events", 4, vec![reference("user_id")]),
        ];
        let overlaps = [
            (("payments", "user_id"), ("users", "id"), (3, 3)),
            (("events", "user_id"), ("users", "id"), (3, 3)),
        ];
        for &(foreign, target, _) in &overlaps {
            let statement = overlap_of(&profiles, foreign, target);
            for failure in Failure::ALL {
                let mut connection = answering(&profiles, &overlaps).failing(&statement, failure);
                let error =
                    discover_relationships(&mut connection, &profiles, &QueryOptions::default())
                        .err()
                        .unwrap();
                assert!(
                    failure.produced(&error),
                    "{failure:?} {statement}: {error:?}"
                );
            }
        }
    }
}
